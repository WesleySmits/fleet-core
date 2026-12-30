//! Removes a worktree that can go, as a step of an [operation](crate::operate). This
//! cannot be undone. `docs/worktrees.md` says what a user can rely on.
//!
//! The plan says when each file and folder in it changed. After the last verdict, all of
//! that has to be the same still. So a change is seen too if it came while Fleet judged,
//! behind the place where it was reading.
//!
//! Fleet also deletes what Git keeps for this one worktree, in the same way. No command of
//! Git does that for a folder that is gone without looking at the path again, and
//! `git worktree remove` deletes what it finds there.

use std::cell::Cell;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::look::{LIMIT, at, newest_of};
use super::{FILE, Worktrees, contents, examine, pull};
use crate::crash;
use crate::disk::clean::{self, Contents, NOT_THERE, Places, Whereabouts};
use crate::disk::is_mount;
use crate::error::{Error, ErrorCode, quoted};
use crate::git::{self, Git, PRUNE};
use crate::look::Here;
use crate::model::worktree::{Paths, Proof, PullRequest, Reason, Verdict, Worktree, judge};
use crate::model::{CheckoutId, Digest, MAX_STEPS, Refused, Source, Task, WorktreeTask};
use crate::operate::{After, Ask, Found, Tell};
use crate::projects;
use crate::status::load;
use crate::store::Store;

/// By this file Git and Fleet know the folder, so it goes last.
const SIGN: &str = ".git";
/// The same for what Git keeps for it. As long as this is there, Git says that it knows a
/// worktree that is gone, and lists the others.
const OWN_SIGN: &str = "gitdir";

/// What somebody can do with a part of a worktree. It brings back what is gone, and never
/// writes over a file that is there.
const BRING_BACK: &str = "'git checkout-index -a -q' in the worktree brings back what is gone of \
                          the commit, and leaves all other files. Fleet stopped at";
/// The same if Git does not see a worktree in the folder any more.
const CLEAR: &str = "Its file '.git' is gone, so it is no worktree any more. Keep what you need of \
                     what is still in the folder, and delete that. Then 'git worktree prune' in the \
                     project makes Git forget it. Fleet stopped at";
/// The same if it is in another place.
const MOVED: &str = "Somebody moved it. If it still has a file '.git' there, 'git checkout-index \
                     -a -q' in it brings back what is gone of the commit. Fleet stopped at";

/// If something is at the path that is not the worktree. Fleet cannot know what it is, so
/// this names no command.
const TAKEN: &str = "its folder is gone, but something is at that path again. Fleet left that \
                     alone, and Git still knows a worktree there. Look at what it is first";
/// The same if Git knows nothing any more.
const TAKEN_LATE: &str = "the worktree is gone and Git forgot it, but something is at that path \
                          again. Fleet left that alone. Look at what it is";

/// A worktree that can go and what Git keeps for it alone, both held open since then.
pub struct Held {
    folder: clean::Held,
    own: clean::Held,
    /// Of what is in `own`.
    contents: Digest,
}

fn refuse<T>(code: ErrorCode, message: impl Into<String>) -> Result<T, Error> {
    Err(Error::new(code, message.into()))
}

/// What each ID means here. It changes nothing.
/// With a `proof` it is only about work that Git here does not call merged, and of which
/// GitHub proves this.
pub fn find(
    here: &Here<'_>,
    ids: &[CheckoutId],
    proof: Option<Proof>,
    tell: &mut Ask<'_>,
) -> Result<Found, Error> {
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
        let planned = plan(here, id, proof, &mut |progress| {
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

fn plan(
    here: &Here<'_>,
    id: &CheckoutId,
    proof: Option<Proof>,
    tell: &mut Ask<'_>,
) -> Result<WorktreeTask, Error> {
    let path = path_of(here, id)?;
    if at(Path::new(&path))?.is_none() {
        let is_around = Path::new(&path).parent().is_some_and(Path::is_dir);
        let message = match is_around {
            true => format!("{}: {}", forget_yourself(), quoted(&path)),
            false => format!(
                "it is not there, and neither is the folder around it; is its disk there? {}",
                quoted(&path)
            ),
        };
        return refuse(ErrorCode::MissingFile, message);
    }
    let mut found = examine(here, Path::new(&path), tell)?;
    if found.id != *id {
        let message = "its path leads over a link to another folder now";
        return refuse(ErrorCode::UnsafePath, message);
    }
    if let Some(proof) = proof {
        // Nobody has to ask GitHub about one that stays anyway.
        let is_unknown = has_only(&found, Reason::MergeUnknown) && proof == Proof::Merged;
        if !is_unknown && !has_only(&found, Reason::NotMerged) {
            may_go(&found)?;
            let message = "Git here knows that it is merged, so it can go as any other one, \
                           without an option about its pull request";
            return refuse(ErrorCode::NotPermitted, message);
        }
        let work = pull::Work {
            folder: Path::new(&path),
            branch: found.branch.as_deref(),
            head: head(&found)?,
        };
        let proven = pull::prove(proof, work, tell)?;
        add(here, &mut found, proven);
    }
    may_go(&found)?;
    contents::are_in(here, Path::new(&path), head(&found)?, tell)?;
    hold(here, Path::new(&path), found, tell).map(|(task, _)| task)
}

fn has_only(found: &Worktree, reason: Reason) -> bool {
    let Verdict::Protected { reasons } = &found.verdict else {
        return false;
    };
    reasons[..] == [reason]
}

/// Judges again with what GitHub said just now. All other reasons stay.
fn add(here: &Here<'_>, found: &mut Worktree, proven: PullRequest) {
    found.facts.pull_request = Some(proven);
    found.verdict = judge(&found.facts, (here.clock)());
}

/// Takes hold of all that goes, and says how it is now.
fn hold(
    here: &Here<'_>,
    path: &Path,
    found: Worktree,
    tell: &mut Ask<'_>,
) -> Result<(WorktreeTask, Held), Error> {
    let own = git::dirs(path)?.own;
    let (contents, folder) = clean::hold(places(here), path, SIGN, tell)?;
    let (kept, own) = hold_own(here, &own, tell)?;
    let held = Held {
        folder,
        own,
        contents: kept,
    };
    // This says when Git did something last, so it comes after both.
    Ok((task(found, contents)?, held))
}

fn hold_own(
    here: &Here<'_>,
    own: &Path,
    tell: &mut Ask<'_>,
) -> Result<(Digest, clean::Held), Error> {
    is_alone(own)?;
    let held = clean::hold(places(here), own, OWN_SIGN, tell).map_err(|e| {
        let message = format!("Fleet cannot delete what Git keeps for it: {e}");
        Error::new(e.code, message)
    });
    held.map(|(contents, held)| (contents.contents, held))
}

/// An error if a link of the repository leads into this folder, so that more than this one
/// worktree would lose something with it. Git follows such a link.
fn is_alone(own: &Path) -> Result<(), Error> {
    let real = |path: &Path| path.canonicalize().ok();
    let mut others = Vec::new();
    for around in own.ancestors().skip(1).take(2) {
        for other in fs::read_dir(around).map_err(|e| unread(around, &e))? {
            others.push(other.map_err(|e| unread(around, &e))?.path());
        }
    }
    let own_real = real(own).ok_or_else(|| {
        let message = "what Git keeps for it cannot be found";
        Error::new(ErrorCode::Unreadable, message)
    })?;
    let is_in = |other: &&PathBuf| {
        *other != own && real(other).is_some_and(|other| other.starts_with(&own_real))
    };
    match others.iter().find(is_in) {
        None => Ok(()),
        Some(other) => {
            let message = format!(
                "something that the whole repository needs is in what Git keeps for it: {}",
                quoted(&other.to_string_lossy())
            );
            refuse(ErrorCode::UnsafePath, message)
        }
    }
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

/// An error with all reasons if it has to stay. A look never finds a closed pull request by
/// itself, or one that another one lists: that is only here after [`add`], if somebody chose
/// it.
fn may_go(found: &Worktree) -> Result<(), Error> {
    let chosen = [Reason::ClosedPullRequest, Reason::IntegratedPullRequest];
    if chosen.into_iter().any(|reason| has_only(found, reason)) {
        return Ok(());
    }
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
    if let Some(told) = facts.told_of_use() {
        message += &format!("; {told}");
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
    if dirs.own.parent() != Some(&dirs.shared.join("worktrees")) {
        let message = "Git keeps what it knows of it in another place than Fleet expects";
        return refuse(ErrorCode::UnsafePath, message);
    }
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
        pull_request: found.facts.pull_request,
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
    let whereabouts = whereabouts(planned, false)?;
    if whereabouts != Whereabouts::There {
        // Somebody who sees a folder there has to know that it is not the one that went.
        if at(Path::new(&planned.path))?.is_some() {
            let message = "it was removed or moved, and something else is there now; look at it, \
                           and plan it again";
            return refuse(ErrorCode::OutdatedPlan, message);
        }
        return match (is_known(planned)?, whereabouts) {
            (true, _) => refuse(ErrorCode::OutdatedPlan, left(planned, whereabouts)),
            (false, Whereabouts::Gone) => Ok(None),
            (false, _) => refuse(ErrorCode::OutdatedPlan, NOT_THERE),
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
    // First what GitHub says, so that the look at the files is the last one.
    let proven = match &planned.pull_request {
        Some(one) => {
            let work = pull::Work {
                folder: path,
                branch: planned.branch.as_deref(),
                head: &planned.head,
            };
            Some(pull::prove(one.proof(), work, &mut tell)?)
        }
        None => None,
    };
    let mut found = examine(here, path, &mut tell)?;
    if let Some(proven) = proven {
        add(here, &mut found, proven);
    }
    may_go(&found)?;
    contents::are_in(here, path, head(&found)?, &mut tell)?;
    crash::point("a worktree is judged");
    let (now, held) = hold(here, path, found, &mut tell)?;
    match planned.difference(&now) {
        None => Ok(Some(held)),
        Some(what) => refuse(
            ErrorCode::OutdatedPlan,
            format!("{what} since this was planned; look at it, and plan it again"),
        ),
    }
}

/// Deletes the folder that was held, and then what Git keeps for it. `is_gone` becomes
/// true once the folder is, which nobody can find out later on every system.
pub fn remove(
    here: &Here<'_>,
    held: Held,
    planned: &WorktreeTask,
    is_gone: &Cell<bool>,
    tell: &mut Tell<'_>,
) -> Result<(), Error> {
    clean::remove_all(held.folder, || next(planned).into(), tell)?;
    is_gone.set(true);
    crash::point("before Git forgets a worktree");
    // Somebody else can have done that by now, such as `git gc`.
    if has_own(planned)? {
        is_untouched(here, planned, &held.contents, tell).map_err(|e| {
            let next = left(planned, Whereabouts::Gone);
            Error::new(e.code, format!("{e}. So Fleet stopped: {next}"))
        })?;
        let next = || what_is_left(planned, Whereabouts::Gone);
        clean::remove_all(held.own, next, tell)?;
    }
    crash::point("after Git forgot a worktree");
    Ok(())
}

/// An error if anything happened since the verdict, also in what Git keeps for it: that
/// has the commits that no branch has.
fn is_untouched(
    here: &Here<'_>,
    planned: &WorktreeTask,
    before: &Digest,
    tell: &mut Tell<'_>,
) -> Result<(), Error> {
    let git = Git::find(Arc::new(AtomicBool::new(false)))?.within(LIMIT);
    if let Some(branch) = &planned.branch {
        let head = git.commit_at(Path::new(&planned.git_dir), &format!("refs/heads/{branch}"))?;
        if head.as_ref() != Some(&planned.head) {
            let head = head.as_deref().unwrap_or("no commit");
            let message = format!("its branch is at {head} now");
            return refuse(ErrorCode::OutdatedPlan, message);
        }
    }
    let mut tell = |progress| {
        tell(progress);
        Ok(())
    };
    // This has the commit of a worktree without a branch too, its lock and its path.
    let (now, _) = hold_own(here, Path::new(&planned.own_dir), &mut tell)?;
    if now != *before {
        let message = "Git did something in it in the meantime";
        return refuse(ErrorCode::OutdatedPlan, message);
    }
    // It was deleted just now, or this is not reached.
    let is_away = whereabouts(planned, true)? == Whereabouts::Gone;
    if at(Path::new(&planned.path))?.is_some() || !is_away {
        let message = "the folder was moved, or something else came in its place";
        return refuse(ErrorCode::OutdatedPlan, message);
    }
    Ok(())
}

fn whereabouts(planned: &WorktreeTask, was_deleted: bool) -> Result<Whereabouts, Error> {
    let folder = (planned.device, planned.inode, &*planned.path);
    clean::find_again(&planned.volume, folder, was_deleted)
}

/// Whether Git still keeps something for this one worktree.
fn is_known(planned: &WorktreeTask) -> Result<bool, Error> {
    if !git::is_bare(Path::new(&planned.git_dir)) {
        let message = "its project is not there now, so nobody can tell whether Git still knows it";
        return refuse(ErrorCode::Unreadable, message);
    }
    // A copy of it can have come back, and `git worktree repair` can have made a second one.
    Ok(has_own(planned)?
        // Nobody can see then what is below it.
        || is_mount(Path::new(&planned.own_dir))
        || git::is_registered(Path::new(&planned.git_dir), Path::new(&planned.path))?)
}

/// Whether the folder that Git keeps for it is still the one of the plan.
fn has_own(planned: &WorktreeTask) -> Result<bool, Error> {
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
/// `was_deleted` is what [`remove`] proved.
pub fn is_done(planned: &WorktreeTask, was_deleted: bool) -> Result<After, Error> {
    let (whereabouts, is_known) = (whereabouts(planned, was_deleted)?, is_known(planned)?);
    let is_empty = !is_known && at(Path::new(&planned.path))?.is_none();
    let left = match whereabouts {
        Whereabouts::Gone if is_empty => return Ok(true.into()),
        Whereabouts::Unknown if is_empty => return refuse(ErrorCode::Unreadable, NOT_THERE),
        Whereabouts::Gone | Whereabouts::Unknown => left(planned, whereabouts),
        Whereabouts::There => format!("{}: {}", next(planned), quoted(&planned.path)),
    };
    Ok(After {
        left: Some(left),
        ..After::default()
    })
}

/// What somebody can do if its folder is gone, and not everything is as it should be.
fn left(planned: &WorktreeTask, whereabouts: Whereabouts) -> String {
    let left = what_is_left(planned, whereabouts);
    format!("{left}: {}", quoted(&planned.path))
}

fn what_is_left(planned: &WorktreeTask, whereabouts: Whereabouts) -> String {
    match at(Path::new(&planned.path)) {
        // Git does not forget one that is locked, and then says nothing.
        Ok(None) if Path::new(&planned.own_dir).join("locked").exists() => format!(
            "its folder is gone, and Git still knows it, because somebody locked it. If you miss \
             nothing, first unlock it with 'git worktree unlock' and its path. Then {PRUNE}"
        ),
        Ok(None) if whereabouts == Whereabouts::Unknown => format!(
            "{NOT_THERE}, and Git still knows it. If somebody moved it, 'git worktree repair' in \
             it tells Git. If it was deleted and you miss nothing: {PRUNE}"
        ),
        Ok(None) => forget_yourself(),
        _ if is_known(planned).unwrap_or(true) => TAKEN.into(),
        _ => TAKEN_LATE.into(),
    }
}

/// Somebody can have made a commit in it at the last moment.
fn forget_yourself() -> String {
    format!("its folder is gone, and Git still knows it. If you miss nothing: {PRUNE}")
}
