//! Gathers the facts about one worktree. What cannot be read stays unknown, and the
//! worktree says why.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use super::made::{Rules, can_be_made_again, is_output};
use super::processes;
use crate::config::unreadable;
use crate::disk;
use crate::error::{Error, ErrorCode};
use crate::git::{self, Git, GitDirs, Quiet};
use crate::look::{Progress, each};
use crate::merged::{Head, Work};
use crate::model::worktree::{
    Changes, DockerUse, Facts, Halfway, Paths, Place, Processes, Size, Tasks, Verdict, Worktree,
};
use crate::model::{CheckoutId, Merge, Millis, Problems, ProjectId, Source};
use crate::projects::{PATIENCE, is_missing, known_paths, name, tasks};
use crate::store::Store;

/// The most time that Git gets for all its questions about one worktree.
pub const LIMIT: Duration = Duration::from_secs(30);

/// What Git keeps for one worktree alone is small. With more than this it is something
/// else.
const MAX_OWN: usize = 10_000;

/// What it takes to look.
pub struct Look<'a> {
    pub git: Git,
    pub store: &'a Store,
    pub home: Option<&'a Path>,
    pub rules: Rules,
    pub stop: &'a AtomicBool,
}

/// What the repository says about one of its checkouts.
pub struct Known {
    /// Canonical, if it is there.
    pub path: String,
    pub git_dir: String,
    pub project_name: String,
    pub is_main: bool,
    is_locked: bool,
    branch: Option<String>,
    head: Option<String>,
    is_list_whole: bool,
}

/// What Git says about the worktrees of one repository.
pub struct Told {
    pub known: Vec<Known>,
    /// How many have a path that is no text.
    pub unnamed: u32,
    /// Why there can be more.
    pub hidden: Option<Error>,
}

/// The folders that can be made again, by device and number. A name can be written in
/// more than one way.
pub type Made = BTreeSet<(u64, u64)>;

/// One worktree after Git was asked.
pub struct Asked {
    pub found: Worktree,
    made: Made,
}

/// What other programs do in a set of folders.
pub struct Around {
    pub tasks: Source<u32>,
    pub processes: Source<u32>,
    by_tasks: Option<BTreeMap<PathBuf, Tasks>>,
    by_processes: Option<BTreeMap<PathBuf, u32>>,
    by_docker: BTreeMap<PathBuf, DockerUse>,
    has_other_users: bool,
}

impl Look<'_> {
    /// All checkouts of the repository. `places` are those that Fleet found itself.
    pub fn list(
        &self,
        git_dir: &str,
        project_name: Option<&str>,
        places: &[String],
    ) -> Result<Told, Error> {
        let git::Worktrees {
            all,
            unnamed,
            hidden,
        } = self.git.within(LIMIT).worktrees(Path::new(git_dir))?;
        let trees = known_paths(all, git_dir, places);
        let main = trees.iter().find(|tree| tree.is_main);
        let own_name = || name(main.map(|main| main.tree.path.as_str()), git_dir);
        let project_name = project_name.map_or_else(own_name, str::to_owned);
        let known = trees.into_iter().map(|tree| Known {
            path: tree.tree.path,
            git_dir: git_dir.into(),
            project_name: project_name.clone(),
            is_main: tree.is_main,
            is_locked: tree.tree.is_locked,
            branch: tree.tree.branch,
            head: tree.tree.head,
            is_list_whole: hidden.is_none() && unnamed == 0,
        });
        Ok(Told {
            known: known.collect(),
            unnamed,
            hidden,
        })
    }

    /// All that Git knows. `late` counts how often it gave no answer in time for this
    /// repository.
    pub fn ask_git(&self, known: &Known, late: &AtomicU32) -> Asked {
        let nobody = Error::new(ErrorCode::Internal, "Git was not asked");
        let mut found = Worktree {
            id: CheckoutId::of(&known.path),
            path: known.path.clone(),
            project: ProjectId::of(&known.git_dir),
            project_name: known.project_name.clone(),
            branch: known.branch.clone(),
            head: known.head.clone(),
            verdict: Verdict::Protected {
                reasons: Vec::new(),
            },
            facts: Facts::unknown(nobody),
            size: None,
            problems: Vec::new(),
            since_scan: None,
        };
        found.facts.is_list_whole = known.is_list_whole;
        let mut made = Made::new();
        let path = Path::new(&known.path);
        if is_missing(path) {
            if path.parent().is_some_and(Path::is_dir) {
                found.facts.place = Place::Missing;
                found.facts.is_locked = Some(known.is_locked);
            } else {
                let message = "it is not there, and neither is the folder around it; is its \
                               disk there?";
                let error = Error::new(ErrorCode::MissingFile, message);
                found.problems.push(error);
            }
            return Asked { found, made };
        }
        let asked = match late.load(Ordering::Relaxed) >= PATIENCE {
            true => {
                let message = "not tried, because other worktrees of this project gave no \
                               answer in time";
                Err(Error::new(ErrorCode::TimedOut, message))
            }
            false => self.state(&mut found, &mut made, Path::new(&known.git_dir)),
        };
        if let Err(e) = asked {
            if e.code == ErrorCode::TimedOut {
                late.fetch_add(1, Ordering::Relaxed);
            }
            found.facts.merge = Merge::unknown(e.clone());
            found.problems.push(e);
        }
        Asked { found, made }
    }

    /// Fills in what Git knows. An error means that all the rest stays unknown.
    fn state(&self, found: &mut Worktree, made: &mut Made, git_dir: &Path) -> Result<(), Error> {
        let path = PathBuf::from(&found.path);
        let git = self.git.within(LIMIT);
        let dirs = git::dirs(&path)?;
        let place = place(&path, &dirs, git_dir)?;
        let facts = &mut found.facts;
        facts.place = place;
        facts.is_locked = Some(at(&dirs.own.join("locked"))?.is_some());

        let (status, ignored) = git.status_with_ignored(&path)?;
        facts.changes = Some(Changes {
            changed: status.changed,
            staged: status.staged,
            untracked: status.untracked,
            conflicted: status.conflicted,
        });
        facts.operation = Some(git::operation(&dirs.own).map_or(Halfway::No, Halfway::In));
        let mut local = Paths::default();
        for path in local_files(&path, &ignored, &self.rules, made)? {
            local.add(|| path.to_string_lossy().into_owned());
        }
        facts.local_files = Some(local);
        let (hidden, mut submodules) = quiet(&git, &path)?;
        facts.hidden_files = Some(hidden);
        // What was checked out here before can still be in the folder of the worktree.
        if place != Place::Main && at(&dirs.own.join("modules"))?.is_some() {
            submodules.add(|| ".git/modules".into());
        }
        facts.submodules = Some(submodules);

        (found.branch, found.head) = (status.branch, status.head);
        let commit = found
            .head
            .as_deref()
            .ok_or_else(|| Error::new(ErrorCode::MissingFile, "there is no commit in it yet"))?;
        let work = Work {
            git: &git,
            folder: &path,
            head: Head {
                commit,
                branch: found.branch.as_deref(),
            },
            store: self.store,
        };
        facts.merge = work.merge();
        // A reason of its own, so what is known already stays.
        match work.only_here() {
            Ok(count) => facts.only_here = Some(count),
            Err(e) => found.problems.push(e),
        }
        Ok(())
    }

    /// Reads all names in the worktree, for its size and for what Git does not tell.
    /// This comes after Git was asked: what changes in the meantime has a new time
    /// then. Gives an error only if `tell` does.
    pub fn read_contents(
        &self,
        asked: Asked,
        tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
    ) -> Result<Worktree, Error> {
        let Asked { mut found, made } = asked;
        if found.facts.place == Place::Missing || is_missing(Path::new(&found.path)) {
            return Ok(found);
        }
        let mut stopped = None;
        let read = disk::contents(&found.path, self.home, &mut |progress| {
            tell(progress).inspect_err(|e| stopped = Some(e.clone()))
        });
        if let Some(e) = stopped {
            return Err(e);
        }
        let (contents, problems) = match read {
            Ok(read) => read,
            Err(e) => {
                found.problems.push(e);
                return Ok(found);
            }
        };
        let reasons = Source::new(0, (), problems);
        let reasons = reasons
            .problems()
            .iter()
            .map(|problem| problem.error.clone());
        found.problems.extend(reasons);
        found.size = Some(Size {
            disk_bytes: contents.total.disk_bytes,
            shared_bytes: contents.total.shared_bytes,
            is_at_least: contents.total.is_at_least,
        });
        found.facts.is_whole = contents.is_whole;
        found.facts.repositories = Some(below(&found.path, &contents.repositories));
        found.facts.mount_points = Some(below(&found.path, &contents.mount_points));
        if let Some(local_files) = &mut found.facts.local_files {
            let root = Path::new(&found.path);
            for path in &contents.secrets.paths {
                let inside = Path::new(path)
                    .strip_prefix(root)
                    .unwrap_or(Path::new(path));
                if is_in_made(root, inside, &made) {
                    local_files.add(|| inside.display().to_string());
                }
            }
            // Nobody knows where these are.
            local_files.count += contents.secrets.others;
        }
        match self.last_change(&found, contents.newest_ms) {
            Ok(at) => found.facts.last_change_ms = Some(at),
            // Git can have failed for the same reason.
            Err(e) if found.problems.contains(&e) => {}
            Err(e) => found.problems.push(e),
        }
        Ok(found)
    }

    /// The last moment that Git did something here, or that a file changed.
    fn last_change(&self, found: &Worktree, newest_ms: Millis) -> Result<Millis, Error> {
        let path = Path::new(&found.path);
        let mut newest = newest_ms.max(newest_of(&git::dirs(path)?.own)?);
        if let Some(head) = found.head.as_deref() {
            let git = self.git.within(LIMIT);
            let times = git.commit_times(path, &BTreeSet::from([head]))?;
            newest = newest.max(times.values().copied().max().unwrap_or(0));
        }
        Ok(newest)
    }

    /// Asks once what happens in all these folders at this moment.
    pub fn around(
        &self,
        folders: &BTreeSet<PathBuf>,
        read_at_ms: Millis,
        tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
    ) -> Result<Around, Error> {
        enum Asked {
            Tasks(Result<Vec<tasks::Folder>, Error>),
            Processes(Result<processes::Seen, Error>),
        }
        let folders: BTreeSet<_> = folders.iter().map(|path| short(path).into()).collect();
        let folders = &folders;
        let ask = |is_tasks: &bool| match is_tasks {
            true => Asked::Tasks(tasks::read(self.home, self.stop)),
            false => Asked::Processes(processes::read(folders, self.home, self.stop)),
        };
        let asked = each(
            self.stop,
            &[true, false],
            ask,
            |_| tell(Progress::default()),
        )?;
        let nobody = || Error::new(ErrorCode::Internal, "nobody looked");
        let mut around = Around {
            tasks: Source::failed(read_at_ms, nobody()),
            processes: Source::failed(read_at_ms, nobody()),
            by_tasks: None,
            by_processes: None,
            by_docker: BTreeMap::new(),
            has_other_users: false,
        };
        for asked in asked {
            match asked {
                Asked::Tasks(Ok(all)) => {
                    let count = u32::try_from(all.len()).unwrap_or(u32::MAX);
                    let mut problems = Problems::default();
                    // What is not in a part of the list can be anywhere.
                    match all.len() > tasks::MAX_FOLDERS {
                        true => problems.add(Error::new(
                            ErrorCode::MessageTooLarge,
                            "there are too many folders with tasks to know them all",
                        )),
                        false => around.by_tasks = Some(tasks_in(folders, &all)),
                    }
                    around.tasks = Source::new(read_at_ms, count, problems);
                }
                Asked::Tasks(Err(e)) => {
                    // Without the app there are no tasks, and that is known.
                    let is_absent = e.code == ErrorCode::NotInstalled;
                    around.by_tasks = is_absent.then(BTreeMap::new);
                    around.tasks = Source::without(read_at_ms, e);
                }
                Asked::Processes(Ok(seen)) => {
                    around.has_other_users = seen.has_other_users;
                    around.by_docker = seen.docker;
                    around.by_processes = seen.is_whole.then_some(seen.inside);
                    around.processes = Source::new(read_at_ms, seen.count, seen.problems);
                }
                Asked::Processes(Err(e)) => {
                    // A Mac without this program is a problem and no choice.
                    around.processes = Source::failed(read_at_ms, e);
                }
            }
        }
        Ok(around)
    }
}

impl Around {
    pub fn add_to(&self, found: &mut Worktree) {
        let path = short(Path::new(&found.path));
        let tasks = self.by_tasks.as_ref();
        found.facts.tasks = tasks.map(|all| all.get(path).copied().unwrap_or_default());
        let processes = self.by_processes.as_ref();
        let processes = processes.filter(|_| can_be_seen(path));
        found.facts.processes = processes.map(|all| Processes {
            count: all.get(path).copied().unwrap_or_default(),
            has_other_users: self.has_other_users,
        });
        found.facts.docker = self.by_docker.get(path).cloned();
    }
}

/// Whether the list of programs can name this folder. `lsof` writes most control characters
/// as `^A`, and a real `^` in the same way.
fn can_be_seen(path: &Path) -> bool {
    let mut bytes = path.as_os_str().as_bytes().iter();
    let is_odd = |byte: &u8| byte.is_ascii_control() && !b"\x08\t\n\x0c\r".contains(byte);
    !cfg!(target_os = "macos") || !bytes.any(is_odd)
}

/// Whether this folder is the worktree that the repository means. A copy of one, or
/// what another repository put in its place, is not.
fn place(path: &Path, dirs: &GitDirs, git_dir: &Path) -> Result<Place, Error> {
    let other = |message: &str| Err(Error::new(ErrorCode::ContentMismatch, message));
    if dirs.shared != git_dir {
        return other("this folder belongs to another repository now");
    }
    if dirs.own == dirs.shared {
        return Ok(Place::Main);
    }
    let file = dirs.own.join("gitdir");
    let back = fs::read_to_string(&file).map_err(|e| cannot_read(&file, &e))?;
    let back = dirs.own.join(back.trim_end_matches(['\r', '\n']));
    let real = back.canonicalize().map_err(|e| cannot_read(&back, &e))?;
    match real.parent() == Some(path) {
        true => Ok(Place::Linked),
        false => other("this folder is a copy; the repository means another one"),
    }
}

pub fn cannot_read(path: &Path, e: &std::io::Error) -> Error {
    let (code, reason) = unreadable(e);
    Error::new(code, format!("{} {reason}", path.display()))
}

/// `None` if there is nothing.
pub fn at(path: &Path) -> Result<Option<Metadata>, Error> {
    match fs::symlink_metadata(path) {
        Ok(found) => Ok(Some(found)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(cannot_read(path, &e)),
    }
}

/// The files of which Git does not say whether they changed, and the submodules.
pub fn quiet(git: &Git, folder: &Path) -> Result<(Paths, Paths), Error> {
    let (mut hidden, mut submodules) = (Paths::default(), Paths::default());
    git.quiet_files(folder, &mut |kind, inside| {
        let list = match kind {
            // A part of the files that is not checked out has nothing to hide.
            Quiet::Hidden | Quiet::Filtered if at(&folder.join(inside))?.is_none() => {
                return Ok(());
            }
            Quiet::Hidden | Quiet::Filtered => &mut hidden,
            Quiet::Submodule => &mut submodules,
        };
        list.add(|| inside.to_string_lossy().into_owned());
        Ok(())
    })?;
    Ok((hidden, submodules))
}

/// Which ignored files would be lost. A link is not, because what it leads to stays. A
/// list, a removal and a save all decide it here, each time from what is on the disk then.
/// Adds the folders that can be made again to `made`.
pub fn local_files<'a>(
    folder: &Path,
    ignored: &'a [PathBuf],
    rules: &Rules,
    made: &mut Made,
) -> Result<Vec<&'a Path>, Error> {
    let rules = rules.of(&git::dirs(folder)?.shared);
    let mut found = Vec::new();
    for path in ignored {
        // Git ends the name of a folder with a slash.
        let whole: PathBuf = folder.join(path).components().collect();
        let Some(stat) = at(&whole)?.filter(|stat| !stat.is_symlink()) else {
            continue;
        };
        let is_made =
            can_be_made_again(&whole, stat.is_dir()) || is_output(folder, &whole, ignored, &rules);
        match is_made {
            true => drop(made.insert((stat.dev(), stat.ino()))),
            false => found.push(&**path),
        }
    }
    Ok(found)
}

/// Whether this file is in a folder that can be made again. If it is not, Git told about
/// it already. If nobody can tell, it counts.
pub fn is_in_made(root: &Path, inside: &Path, made: &Made) -> bool {
    let above = inside.ancestors().skip(1);
    let mut above = above.filter(|path| !path.as_os_str().is_empty());
    above.any(|folder| {
        let stat = fs::symlink_metadata(root.join(folder));
        stat.map_or(true, |stat| made.contains(&(stat.dev(), stat.ino())))
    })
}

fn below(folder: &str, listed: &disk::Listed) -> Paths {
    let mut found = Paths::default();
    for path in &listed.paths {
        let inside = Path::new(path).strip_prefix(folder);
        found.add(|| inside.map_or(path.clone(), |inside| inside.display().to_string()));
    }
    found.count += listed.others;
    found
}

/// The newest file or folder in what Git keeps for one worktree, such as its index, its
/// log and its own references.
pub fn newest_of(own: &Path) -> Result<Millis, Error> {
    // The main checkout has the whole repository there.
    let is_alone = at(&own.join("commondir"))?.is_some();
    let mut newest = at(own)?.map_or(0, |stat| disk::active_at_ms(&stat));
    let (mut folders, mut count) = (vec![own.to_owned()], 0);
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(&folder).map_err(|e| cannot_read(&folder, &e))? {
            let entry = entry.map_err(|e| cannot_read(&folder, &e))?;
            let (name, path) = (entry.file_name(), entry.path());
            count += 1;
            if is_alone && count > MAX_OWN {
                let message = format!("there is too much in {}", own.display());
                return Err(Error::new(ErrorCode::MessageTooLarge, message));
            }
            // Git sets the time of this one when it only reads it, also for Fleet.
            if name.to_string_lossy().starts_with("sharedindex.") {
                continue;
            }
            let Some(stat) = at(&path)? else { continue };
            newest = newest.max(disk::active_at_ms(&stat));
            // With submodules it has to stay anyway.
            if is_alone && stat.is_dir() && name != "modules" {
                folders.push(path);
            }
        }
    }
    Ok(newest)
}

/// A Mac shows the disk with the files of people at two places, and each program can
/// tell the other one. This is only to compare two paths.
pub fn short(path: &Path) -> &Path {
    match path.strip_prefix("/System/Volumes/Data") {
        // `/` has to come back in front of it.
        Ok(_) => {
            let bytes = &path.as_os_str().as_bytes()["/System/Volumes/Data".len()..];
            Path::new(OsStr::from_bytes(if bytes.is_empty() {
                b"/"
            } else {
                bytes
            }))
        }
        Err(_) => path,
    }
}

/// A task belongs to each of these folders that it is in.
fn tasks_in(folders: &BTreeSet<PathBuf>, all: &[tasks::Folder]) -> BTreeMap<PathBuf, Tasks> {
    let mut found: BTreeMap<PathBuf, Tasks> = BTreeMap::new();
    for one in all {
        let path = tasks::real(Path::new(&one.path));
        for folder in short(&path)
            .ancestors()
            .filter_map(|path| folders.get(path))
        {
            let sum = found.entry(folder.clone()).or_default();
            sum.tasks = sum.tasks.saturating_add(one.tasks);
            sum.running = sum.running.saturating_add(one.running);
            sum.waiting = sum.waiting.saturating_add(one.waiting);
            sum.last_active_ms = sum.last_active_ms.max(Some(one.last_active_ms));
        }
    }
    found
}
