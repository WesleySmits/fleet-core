//! Removes a worktree that can go, as a step of an [operation](crate::operate). This
//! cannot be undone. `docs/worktrees.md` says what a user can rely on.
//!
//! The plan says when each file and folder in it changed. After the last verdict, all of
//! that has to be the same still. So a change is seen too if it came while Fleet judged,
//! behind the place where it was reading.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::look::{LIMIT, at, newest_of};
use super::{FILE, Worktrees, contents, examine};
use crate::crash;
use crate::disk::clean::{self, Contents, Held, Places};
use crate::error::{Error, ErrorCode, quoted};
use crate::git::{self, Git};
use crate::look::Here;
use crate::model::worktree::{Paths, Reason, Verdict, Worktree};
use crate::model::{CheckoutId, MAX_STEPS, Refused, Source, Task, WorktreeTask};
use crate::operate::{After, Ask, Found, Tell};
use crate::projects;
use crate::status::load;
use crate::store::Store;

/// By this file Git and Fleet know the folder, so it goes last.
const SIGN: &str = ".git";

/// What somebody can do with a part of a worktree. It brings back what is gone, and never
/// writes over a file that is there.
const BRING_BACK: &str = "'git checkout-index -a -q' in the worktree brings back what is gone of \
                          the commit, and leaves all other files. Fleet stopped at";
/// The same if Git does not see a worktree in the folder any more.
const CLEAR: &str = "All files that it had are gone. Keep what is new in the folder, delete that, \
                     and let Git forget it with 'git worktree remove' in the project";

/// The same if it is in another place.
const MOVED: &str = "Somebody moved it. If it still has a file '.git' there, 'git checkout-index \
                     -a -q' in it brings back what is gone of the commit. Fleet stopped at";

fn refuse<T>(code: ErrorCode, message: impl Into<String>) -> Result<T, Error> {
    Err(Error::new(code, message.into()))
}

/// What each ID means here. It changes nothing.
pub fn find(here: &Here<'_>, ids: &[CheckoutId], tell: &mut Ask<'_>) -> Result<Found, Error> {
    clean::is_mac("fleet worktrees")?;
    if !(1..=MAX_STEPS).contains(&ids.len()) {
        let message = format!("name at least one worktree, and at most {MAX_STEPS}");
        return refuse(ErrorCode::InvalidValue, message);
    }
    let mut found = Found::default();
    for (index, id) in ids.iter().enumerate() {
        if ids[..index].contains(id) {
            continue;
        }
        // Nobody waits any more, which says nothing about the worktree.
        let mut stopped = None;
        let planned = plan(here, id, &mut |progress| {
            tell(progress).inspect_err(|e| stopped = Some(e.clone()))
        });
        if let Some(e) = stopped {
            return Err(e);
        }
        match planned {
            Ok(task) => found.steps.push(Task::RemoveWorktree(task)),
            Err(error) => found.refused.push(Refused {
                what: id.to_string(),
                error,
            }),
        }
    }
    Ok(found)
}

fn plan(here: &Here<'_>, id: &CheckoutId, tell: &mut Ask<'_>) -> Result<WorktreeTask, Error> {
    let path = path_of(here, id)?;
    if at(Path::new(&path))?.is_none() {
        let message = format!(
            "its folder is gone. If 'git worktree list' in the project still has it and you miss \
             nothing, 'git worktree remove' makes Git forget it: {}",
            quoted(&path)
        );
        return refuse(ErrorCode::MissingFile, message);
    }
    let found = examine(here, Path::new(&path), tell)?;
    if found.id != *id {
        let message = "its path leads over a link to another folder now";
        return refuse(ErrorCode::UnsafePath, message);
    }
    may_go(&found)?;
    contents::are_in(here, Path::new(&path), head(&found)?, tell)?;
    let (contents, _) = clean::hold(places(here), Path::new(&path), SIGN, tell)?;
    task(found, contents)
}

/// Where the checkout with this ID is, as far as somebody looked before. Nothing else of
/// what is stored counts.
fn path_of(here: &Here<'_>, id: &CheckoutId) -> Result<String, Error> {
    let known = match Store::open_existing(here.root)? {
        Some(store) => load::<Worktrees>(&store, FILE)?.and_then(|known| known.worktrees),
        None => None,
    };
    let list = known.as_ref().and_then(Source::data);
    let one = list.and_then(|list| list.worktrees.iter().find(|one| one.id == *id));
    if let Some(one) = one {
        return Ok(one.path.clone());
    }
    // A main checkout is not in that list, and deserves its own answer.
    let known = projects::answer(here, false, &[], &mut |_| Ok(()))?;
    let listing = known.projects.as_ref().and_then(Source::data);
    let mut all = listing.iter().flat_map(|listing| &listing.projects);
    let one = all.find_map(|one| one.checkouts.iter().find(|one| one.id == *id));
    one.map(|one| one.path.clone()).ok_or_else(|| {
        let message = "no worktree with this ID was seen; 'fleet worktrees --refresh' looks again";
        Error::new(ErrorCode::InvalidValue, message)
    })
}

fn places<'a>(here: &Here<'a>) -> Places<'a> {
    Places {
        home: here.home,
        root: here.root,
    }
}

/// An error with all reasons if it has to stay.
fn may_go(found: &Worktree) -> Result<(), Error> {
    let Verdict::Protected { reasons } = &found.verdict else {
        return Ok(());
    };
    use Reason::{ActivityUnknown, InUse, Incomplete, MergeUnknown, RecentlyActive};
    let facts = &found.facts;
    let first = |paths: &Option<Paths>| Some(paths.as_ref()?.first.first()?.clone());
    let tell = |reason: &Reason| {
        let path = match reason {
            Reason::LocalFiles => first(&facts.local_files),
            Reason::HiddenChanges => first(&facts.hidden_files),
            Reason::Submodules => first(&facts.submodules),
            Reason::NestedRepository => first(&facts.repositories),
            Reason::OtherDisk => first(&facts.mount_points),
            _ => None,
        };
        let path = path.map(|path| format!(" ({})", quoted(&path)));
        reason.to_string() + &path.unwrap_or_default()
    };
    let told: Vec<_> = reasons.iter().map(tell).collect();
    let mut message = format!("it has to stay: {}", told.join(", "));
    let is_unknown = |reason| matches!(reason, &(ActivityUnknown | Incomplete | MergeUnknown));
    if reasons.iter().any(is_unknown) {
        let merge = facts.merge.problem.as_ref();
        if let Some(problem) = found.problems.first().or(merge) {
            message += &format!("; {problem}");
        }
    }
    let will_pass = |reason| matches!(reason, &(InUse | RecentlyActive | Reason::TaskActive));
    let code = match reasons.iter().all(will_pass) {
        true => ErrorCode::Busy,
        false => ErrorCode::NotPermitted,
    };
    refuse(code, message)
}

fn head(found: &Worktree) -> Result<&str, Error> {
    let head = found.head.as_deref();
    head.ok_or_else(|| Error::new(ErrorCode::Internal, "nobody knows its commit"))
}

fn task(found: Worktree, contents: Contents) -> Result<WorktreeTask, Error> {
    let dirs = git::dirs(Path::new(&found.path))?;
    let own = fs::symlink_metadata(&dirs.own).map_err(|e| unread(&dirs.own, &e))?;
    let unknown = || Error::new(ErrorCode::Internal, "not all of it is known");
    Ok(WorktreeTask {
        worktree: found.id,
        path: found.path,
        project_name: found.project_name,
        branch: found.branch,
        head: found.head.ok_or_else(unknown)?,
        git_dir: projects::text(&dirs.shared)?,
        own_dir: projects::text(&dirs.own)?,
        own_inode: own.ino(),
        git_changed_at_ms: newest_of(&dirs.own)?,
        volume: contents.volume,
        device: contents.device,
        inode: contents.inode,
        files: contents.files,
        folders: contents.folders,
        disk_bytes: contents.disk_bytes,
        at_least_freed_bytes: contents.at_least_freed_bytes,
        snapshots: contents.snapshots,
        last_change_ms: found.facts.last_change_ms.ok_or_else(unknown)?,
        contents: contents.contents,
        has_other_users: found.facts.processes.is_some_and(|all| all.has_other_users),
    })
}

fn unread(path: &Path, e: &std::io::Error) -> Error {
    let message = format!("{} cannot be read: {e}", path.display());
    Error::new(ErrorCode::Unreadable, message)
}

/// Looks at all of it again, directly before it is deleted, and holds on to what it
/// found. `None` if it is gone already, and Git knows that.
pub fn check(
    here: &Here<'_>,
    planned: &WorktreeTask,
    tell: &mut Tell<'_>,
) -> Result<Option<Held>, Error> {
    clean::is_mac("fleet worktrees")?;
    if is_away(planned)? {
        // Somebody who sees a folder there has to know that it is not the one that went.
        if at(Path::new(&planned.path))?.is_some() {
            let message = "it was removed or moved, and something else is there now; look at it, \
                           and plan it again";
            return refuse(ErrorCode::OutdatedPlan, message);
        }
        return match is_known(planned)? {
            false => Ok(None),
            true => refuse(ErrorCode::OutdatedPlan, forget_yourself(&planned.path)),
        };
    }
    let mut tell = |progress| {
        tell(progress);
        Ok(())
    };
    let path = Path::new(&planned.path);
    if at(path)?.is_none() {
        let message = "it was moved to another place since this was planned";
        return refuse(ErrorCode::OutdatedPlan, message);
    }
    let found = examine(here, path, &mut tell)?;
    may_go(&found)?;
    contents::are_in(here, path, head(&found)?, &mut tell)?;
    crash::point("a worktree is judged");
    let (contents, held) = clean::hold(places(here), path, SIGN, &mut tell)?;
    match planned.difference(&task(found, contents)?) {
        None => Ok(Some(held)),
        Some(what) => refuse(
            ErrorCode::OutdatedPlan,
            format!("{what} since this was planned; look at it, and plan it again"),
        ),
    }
}

/// Deletes the folder that was held, and then lets Git forget this one worktree.
pub fn remove(held: Held, planned: &WorktreeTask, tell: &mut Tell<'_>) -> Result<(), Error> {
    clean::remove_all(held, || next(planned), tell)?;
    crash::point("before Git forgets a worktree");
    forget(planned).map_err(|e| {
        let next = forget_yourself(&planned.path);
        Error::new(e.code, format!("{e}. So Fleet stopped: {next}"))
    })?;
    crash::point("after Git forgot a worktree");
    Ok(())
}

/// Only if nothing happened since the verdict, also not in what Git keeps for it: that
/// has the commits that no branch has.
fn forget(planned: &WorktreeTask) -> Result<(), Error> {
    let path = Path::new(&planned.path);
    if at(path)?.is_some() || !is_away(planned)? {
        let message = "the folder was moved, or something else came in its place";
        return refuse(ErrorCode::OutdatedPlan, message);
    }
    let git = Git::find(Arc::new(AtomicBool::new(false)))?.within(LIMIT);
    let shared = Path::new(&planned.git_dir);
    let all = git.worktrees(shared)?.all;
    let mut same = all.iter().filter(|one| real(&one.path) == path);
    let (Some(one), None) = (same.next(), same.next()) else {
        return refuse(ErrorCode::OutdatedPlan, "Git does not know it exactly once");
    };
    let head = one.head.as_deref().unwrap_or("no commit");
    if head != planned.head || one.branch != planned.branch {
        let message = format!("somebody used it in the meantime, and it is at {head} now");
        return refuse(ErrorCode::OutdatedPlan, message);
    }
    if !is_known(planned)? || newest_of(Path::new(&planned.own_dir))? != planned.git_changed_at_ms {
        let message = "Git did something in it in the meantime";
        return refuse(ErrorCode::OutdatedPlan, message);
    }
    git.forget(shared, &one.path)
}

/// Without a link in it, also if the folder itself is gone.
fn real(path: &str) -> PathBuf {
    let path = Path::new(path);
    let above = path.parent().and_then(|above| above.canonicalize().ok());
    let real = above.and_then(|above| Some(above.join(path.file_name()?)));
    real.unwrap_or_else(|| path.into())
}

fn is_away(planned: &WorktreeTask) -> Result<bool, Error> {
    clean::is_away(&planned.volume, planned.device, planned.inode)
}

/// Whether Git still keeps something for this one worktree.
fn is_known(planned: &WorktreeTask) -> Result<bool, Error> {
    if !git::is_bare(Path::new(&planned.git_dir)) {
        let message = "its project is not there now, so nobody can tell whether Git still knows it";
        return refuse(ErrorCode::Unreadable, message);
    }
    match fs::symlink_metadata(&planned.own_dir) {
        Ok(own) => Ok(own.ino() == planned.own_inode),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(unread(Path::new(&planned.own_dir), &e)),
    }
}

/// What somebody can do if its folder is still there.
fn next(planned: &WorktreeTask) -> &'static str {
    let path = Path::new(&planned.path);
    let number = fs::symlink_metadata(path).map(|now| now.ino());
    if !number.is_ok_and(|number| number == planned.inode) {
        return MOVED;
    }
    match at(&path.join(SIGN)) {
        Ok(None) => CLEAR,
        _ => BRING_BACK,
    }
}

/// Whether it is gone and Git knows that. If not, what is left and what to do about it.
pub fn is_done(planned: &WorktreeTask) -> Result<After, Error> {
    let (is_away, is_known) = (is_away(planned)?, is_known(planned)?);
    if is_away && !is_known {
        return Ok(true.into());
    }
    let left = match is_away {
        true => forget_yourself(&planned.path),
        false => format!("{}: {}", next(planned), quoted(&planned.path)),
    };
    Ok(After {
        left: Some(left),
        ..After::default()
    })
}

fn forget_yourself(path: &str) -> String {
    format!(
        "its folder is gone, and Git still knows it. If you miss nothing, this makes Git forget \
         it: 'git worktree remove', in the project, with {}",
        quoted(path)
    )
}
