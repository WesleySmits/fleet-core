//! The Git projects on this computer with all their checkouts, and how each one
//! is. Looking takes long, so the last result is stored. `docs/projects.md`
//! explains it for people.

mod find;
pub mod prefer;
pub(crate) mod tasks;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::contract::{self, Message, Room, Version};
use crate::error::{Error, ErrorCode};
use crate::git::{self, Git, Worktree};
use crate::look::{Here, Progress, each};
use crate::model::{
    Checkout, CheckoutId, CheckoutState, Found, Listing, Millis, Problems, Project, ProjectId,
    Root, Source, Tasks, attention, remote_name,
};
use crate::operate;
use crate::status::{load, usable};
use crate::store::Store;
use tasks::Folder;

const FILE: &str = "projects/this-computer.json";

/// The most time for one checkout, and for listing those of one project.
pub const LIMIT: Duration = Duration::from_secs(10);

/// After this many checkouts of one project gave no answer in time, the rest of it
/// is not tried. Otherwise a project with hundreds would hold up all others.
pub(crate) const PATIENCE: u32 = 2;

/// The most folders to look in. As many as the configuration can have.
pub const MAX_ROOTS: usize = 20;

/// What a computer knows and tells another one. [`prefer::Shown`] is what
/// `fleet projects` prints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Projects {
    /// The clock of the computer that this is about, like all times in it.
    pub now_ms: Millis,
    /// `None` if nobody looked yet.
    pub projects: Option<Source<Listing>>,
    /// What the T3 Code app does in them. `None` if nobody looked yet.
    pub tasks: Option<Source<Tasks>>,
}

impl Message for Projects {
    const SCHEMA: &'static str = "fleet.projects";
    /// 1.2: `conflicted_files`. 1.4: `since_scan` and `changes_since_scan`. 1.1 and 1.3
    /// are only in what [`prefer::Shown`] adds to this.
    const VERSION: Version = Version { major: 1, minor: 4 };
}

/// The stored result, or a new one that is stored. `roots` are absolute folders;
/// if there are none it is the folder `Projects` in the home folder.
pub fn answer(
    here: &Here<'_>,
    refresh: bool,
    roots: &[String],
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Projects, Error> {
    let mut known = match refresh {
        true => self::refresh(here, roots, LIMIT, tell)?,
        false => stored(here)?,
    };
    mark(here, &mut known);
    // After the files, or what another process stored in between would seem to lie in
    // the future.
    known.now_ms = (here.clock)();
    Ok(known)
}

/// Says what Fleet did to these checkouts after the look, also if that was during it.
fn mark(here: &Here<'_>, known: &mut Projects) {
    let Some(source) = &mut known.projects else {
        return;
    };
    let read_at_ms = source.read_at_ms();
    let Some(listing) = source.data_mut() else {
        return;
    };
    // One that was not seen is from an earlier look, and nobody kept from which one.
    let seen_at = |project: Millis, one: &Checkout| one.is_seen.then_some(project);
    let moments = listing.projects.iter().flat_map(|project| {
        let checkouts = project.checkouts.iter();
        checkouts.map(|one| seen_at(project.last_seen_ms, one).unwrap_or(0))
    });
    let (first, last) = moments.fold((read_at_ms, read_at_ms), |(first, last), at| {
        (first.min(at), last.max(at))
    });
    let later = operate::since(here, (first, last));
    let mut has_marks = false;
    for project in &mut listing.projects {
        for one in &mut project.checkouts {
            one.since_scan =
                later.of_worktree(Path::new(&one.path), seen_at(project.last_seen_ms, one));
            has_marks |= one.since_scan.is_some();
        }
    }
    let is_cut = listing.left_out() != (0, 0);
    let can_be_cut = is_cut && later.has_worktree_steps(read_at_ms);
    listing.changes_since_scan = Some(later.sum(has_marks || can_be_cut));
}

fn stored(here: &Here<'_>) -> Result<Projects, Error> {
    let known = match Store::open_existing(here.root)? {
        Some(store) => load::<Projects>(&store, FILE).map_err(advise)?,
        None => None,
    };
    Ok(known.unwrap_or(Projects {
        now_ms: 0,
        projects: None,
        tasks: None,
    }))
}

fn advise(e: Error) -> Error {
    let message = format!("{e}; 'fleet projects --refresh' looks again and replaces it");
    match crate::status::is_damage(e.code) {
        true => Error::new(e.code, message),
        false => e,
    }
}

/// Looks, and stores the result. `limit` is for one checkout.
pub fn refresh(
    here: &Here<'_>,
    roots: &[String],
    limit: Duration,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Projects, Error> {
    let roots = roots_or_default(here, roots)?;
    let store = Store::open(here.root)?;
    // A file of a newer Fleet has to stay, so find that out before the work.
    let (known, _) = usable(load::<Projects>(&store, FILE))?;
    let known = known.and_then(|known| listing(known).0).unwrap_or_default();

    let read_at_ms = (here.clock)();
    let stop = Arc::new(AtomicBool::new(false));
    let git = match Git::find(stop.clone()) {
        Ok(git) => git,
        Err(e) => {
            let nothing = Projects {
                now_ms: (here.clock)(),
                projects: Some(Source::without(read_at_ms, e)),
                tasks: None,
            };
            return keep(&store, here, nothing);
        }
    };
    let home = here.home.and_then(|home| fs::metadata(home).ok());
    let look = Look {
        home: home.map(|home| home.dev()),
        git,
        stop: stop.clone(),
        limit,
        read_at_ms,
    };
    let (found, folders) = thread::scope(|scope| {
        let folders = scope.spawn(|| tasks::read(here.home, &stop));
        let found = look.at(&roots, &known.roots, tell);
        if found.is_err() {
            stop.store(true, Ordering::Relaxed);
        }
        let broken = |_| Err(Error::new(ErrorCode::Internal, "the tasks were not read"));
        (found, folders.join().unwrap_or_else(broken))
    });
    let (found, problems) = found?;
    join(&store, here, read_at_ms, found, problems, folders)
}

fn roots_or_default(here: &Here<'_>, roots: &[String]) -> Result<Vec<String>, Error> {
    let refuse = |message: &str| Err(Error::new(ErrorCode::InvalidValue, message));
    if roots.is_empty() {
        let home = here
            .home
            .and_then(|home| home.join("Projects").to_str().map(str::to_owned));
        return match home {
            Some(path) if path.starts_with('/') => Ok(vec![path]),
            _ => refuse("the home folder is not known, so say where the projects are"),
        };
    }
    if roots.len() > MAX_ROOTS || roots.iter().any(|root| !root.starts_with('/')) {
        return refuse("expected at most 20 absolute folders to look for projects in");
    }
    Ok(roots.to_vec())
}

fn listing(known: Projects) -> (Option<Listing>, Millis) {
    let at = known.projects.as_ref().map_or(0, Source::read_at_ms);
    let listing = known.projects.and_then(|source| source.data().cloned());
    (listing, at)
}

/// Adds what is known at this moment, and stores the result, unless another process
/// began to look later and was ready before.
fn join(
    store: &Store,
    here: &Here<'_>,
    read_at_ms: Millis,
    found: Found,
    mut problems: Problems,
    folders: Result<Vec<Folder>, Error>,
) -> Result<Projects, Error> {
    let _lock = store.lock("projects")?;
    let (known, lost) = usable(load::<Projects>(store, FILE))?;
    if let Some(e) = lost {
        let message = format!("what was known before is gone: {e}");
        problems.add(Error::new(e.code, message));
    }
    let (known, known_at_ms) = known.map_or((None, 0), listing);
    let is_blind = found.roots.iter().all(|root| root.real_path.is_none());
    let mut listing = found.join(known.unwrap_or_default());
    for project in &listing.projects {
        let checkouts = project
            .checkouts
            .iter()
            .map(|c| ("a checkout", &c.problems));
        let own = [("a project", &project.problems)];
        // Those from before say nothing about this time.
        let checkouts = checkouts.filter(|_| project.is_seen);
        for (what, errors) in own.into_iter().chain(checkouts) {
            for e in errors {
                let message = format!("{what} could not be read completely, and says why itself");
                problems.add(Error::new(e.code, message));
            }
        }
    }
    let mut untold = Problems::default();
    let mut tasks = folders.map(|folders| tasks::link(folders, &listing, &mut untold));
    listing.fit(
        tasks.as_mut().unwrap_or(&mut Tasks::default()),
        &mut Room::default(),
    )?;
    let (projects, checkouts) = listing.left_out();
    if projects + checkouts > 0 {
        let message = format!(
            "there are {projects} more projects and {checkouts} more checkouts, which do not \
             fit in one answer"
        );
        problems.add(Error::new(ErrorCode::MessageTooLarge, message));
    }
    let now_ms = (here.clock)();
    let is_nothing = is_blind && listing.projects.is_empty();
    let listing = (!is_nothing).then_some(listing);
    let source = Source::known(read_at_ms, listing, problems);
    let result = Projects {
        now_ms,
        projects: Some(source),
        tasks: Some(match tasks {
            Ok(tasks) => Source::new(read_at_ms, tasks, untold),
            Err(e) => Source::without(read_at_ms, e),
        }),
    };
    // A moment that is still to come means that the clock was set back.
    if known_at_ms <= read_at_ms || known_at_ms > now_ms {
        store.replace(FILE, &contract::encode(&result)?)?;
    }
    Ok(result)
}

/// Stores a result without projects, but never in the place of one that has them.
fn keep(store: &Store, here: &Here<'_>, result: Projects) -> Result<Projects, Error> {
    let _lock = store.lock("projects")?;
    let (known, _) = usable(load::<Projects>(store, FILE))?;
    if known.is_none_or(|known| listing(known).0.is_none()) {
        store.replace(FILE, &contract::encode(&result)?)?;
    }
    Ok(Projects {
        now_ms: (here.clock)(),
        ..result
    })
}

/// One time looking at everything.
struct Look {
    git: Git,
    stop: Arc<AtomicBool>,
    limit: Duration,
    read_at_ms: Millis,
    /// The device of the home folder.
    home: Option<u64>,
}

/// The places where one repository was found.
struct Repository {
    git_dir: String,
    places: Vec<String>,
}

/// A repository and what Git says about it as a whole.
struct Listed {
    project: Project,
    trees: Vec<Tree>,
    times: BTreeMap<String, Millis>,
    has_remote: bool,
    /// Whether these are all checkouts that it has.
    is_whole: bool,
}

pub(crate) struct Tree {
    pub is_main: bool,
    pub tree: Worktree,
}

impl Look {
    fn at(
        &self,
        roots: &[String],
        known: &[Root],
        tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
    ) -> Result<(Found, Problems), Error> {
        let mut places = find::find(roots, known, self.home, tell)?;
        let mut repositories: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for path in places.repositories {
            let dirs = git::dirs(Path::new(&path)).and_then(|dirs| text(&dirs.shared));
            match dirs {
                Ok(git_dir) => repositories.entry(git_dir).or_default().push(path),
                Err(e) => {
                    let message = format!("the repository of {path} is not known: {e}");
                    places.problems.add(Error::new(e.code, message));
                    places.unread.push(path);
                }
            }
        }
        let repositories = repositories.into_iter();
        let repositories: Vec<_> = repositories
            .map(|(git_dir, places)| Repository { git_dir, places })
            .collect();
        let mut done = 0;
        let mut progress = |at: Option<&str>| {
            done += u64::from(at.is_some());
            tell(Progress {
                items: done,
                bytes: 0,
                at: at.map(str::to_owned),
            })
        };
        let listed = each(
            &self.stop,
            &repositories,
            |repository| self.list(repository),
            |repository| progress(repository.map(|r| r.git_dir.as_str())),
        )?;

        // The first of each project, then the second of each, and so on. So a
        // project that is slow does not take all places at once.
        let mut work: Vec<_> = listed
            .iter()
            .enumerate()
            .filter(|(_, listed)| listed.project.is_seen)
            .flat_map(|(index, listed)| (0..listed.trees.len()).map(move |tree| (tree, index)))
            .collect();
        work.sort();
        let late: Vec<_> = listed.iter().map(|_| AtomicU32::new(0)).collect();
        let checkouts = each(
            &self.stop,
            &work,
            |&(tree, index)| {
                self.checkout(&listed[index], &listed[index].trees[tree], &late[index])
            },
            |done| {
                progress(done.map(|&(tree, index)| listed[index].trees[tree].tree.path.as_str()))
            },
        )?;
        let half = listed.iter().filter(|listed| !listed.is_whole);
        let half_listed = half.map(|listed| listed.project.id.clone()).collect();
        let mut projects: Vec<_> = listed.into_iter().map(|listed| listed.project).collect();
        for ((_, index), checkout) in work.into_iter().zip(checkouts) {
            projects[index].checkouts.push(checkout);
        }
        let found = Found {
            roots: places.roots,
            projects,
            unread: places.unread,
            half_listed,
        };
        Ok((found, places.problems))
    }

    fn list(&self, repository: &Repository) -> Listed {
        let git = self.git.within(self.limit);
        let Repository { git_dir, places } = repository;
        let mut project = Project {
            id: ProjectId::of(git_dir),
            name: String::new(),
            git_dir: git_dir.clone(),
            remote: None,
            checkouts: Vec::new(),
            checkouts_left_out: 0,
            is_seen: true,
            last_seen_ms: self.read_at_ms,
            problems: Vec::new(),
        };
        let folder = Path::new(&places[0]);
        let (mut trees, mut times, mut has_remote) = (Vec::new(), BTreeMap::new(), true);
        let (mut has_bare, mut hidden) = (false, None);
        match git.worktrees(folder) {
            Ok(git::Worktrees {
                all,
                unnamed,
                hidden: left_out,
            }) => {
                has_bare = all.iter().any(|tree| tree.is_bare);
                trees = known_paths(all, git_dir, places);
                project.problems.extend(left_out.clone());
                hidden = left_out;
                if unnamed > 0 {
                    let message = format!("{unnamed} checkouts have a path that is not UTF-8");
                    project
                        .problems
                        .push(Error::new(ErrorCode::InvalidValue, message));
                }
                let heads: BTreeSet<_> = trees
                    .iter()
                    .filter_map(|t| t.tree.head.as_deref())
                    .collect();
                match git.commit_times(folder, &heads) {
                    Ok(found) => times = found,
                    Err(e) => project.problems.push(e),
                }
                match git.settings(folder) {
                    Ok(settings) => {
                        has_remote = settings.remote().is_some();
                        project.remote = settings.remote().and_then(remote_name);
                    }
                    Err(e) => project.problems.push(e),
                }
            }
            Err(e) => {
                project.is_seen = false;
                let places = places.iter().filter(|path| !git::is_bare(Path::new(path)));
                project.checkouts = places.map(|path| unread(path, e.clone())).collect();
                project.problems.push(e);
            }
        }
        if project.is_seen {
            // Moved or copied without telling Git, which only knows the old place.
            let listed: BTreeSet<_> = trees.iter().map(|tree| tree.tree.path.as_str()).collect();
            let others = places.iter().filter(|path| !listed.contains(path.as_str()));
            // The folder around a bare repository can lead to it, so that people can use
            // Git there. It is no checkout, and Git does not know it.
            let is_around = |path: &str| {
                let dirs = git::dirs(Path::new(path));
                has_bare && dirs.is_ok_and(|dirs| dirs.own == dirs.shared)
            };
            let others = others.filter(|path| !git::is_bare(Path::new(path)) && !is_around(path));
            let moved = || {
                let message = "Git does not know this checkout, because it was moved or copied; \
                               'git worktree repair' in it can put that right";
                Error::new(ErrorCode::ContentMismatch, message)
            };
            let one = |path: &String| Checkout {
                // It can also be one of those that Git left out. Then what was known stays.
                is_seen: hidden.is_none(),
                ..unread(path, hidden.clone().unwrap_or_else(moved))
            };
            project.checkouts = others.map(one).collect();
        }
        let main = trees.iter().find(|tree| tree.is_main);
        project.name = name(main.map(|main| main.tree.path.as_str()), git_dir);
        Listed {
            project,
            trees,
            times,
            has_remote,
            is_whole: hidden.is_none(),
        }
    }

    fn checkout(&self, listed: &Listed, tree: &Tree, late: &AtomicU32) -> Checkout {
        let Tree { is_main, tree } = tree;
        let path = Path::new(&tree.path);
        let mut checkout = Checkout {
            id: CheckoutId::of(&tree.path),
            path: tree.path.clone(),
            is_main: *is_main,
            is_missing: false,
            is_seen: true,
            is_other_disk: None,
            is_locked: tree.is_locked,
            is_detached: tree.is_detached,
            branch: tree.branch.clone(),
            head: tree.head.clone(),
            last_commit_ms: None,
            state: None,
            attention: Vec::new(),
            problems: Vec::new(),
            since_scan: None,
        };
        let device = |path: &Path| fs::metadata(path).ok().map(|stat| stat.dev());
        let is_other = |at: u64| self.home.map(|home| home != at);
        checkout.is_other_disk = device(path).and_then(is_other);
        if is_missing(path) {
            // Without the folder around it nobody can tell whether it is only the
            // disk that is not there.
            match path.parent().and_then(device) {
                Some(around) => {
                    checkout.is_missing = true;
                    checkout.is_other_disk = is_other(around);
                }
                None => {
                    checkout.is_seen = false;
                    let message = "it is not there, and neither is the folder around it; is its \
                                   disk there?";
                    let error = Error::new(ErrorCode::MissingFile, message);
                    checkout.problems.push(error);
                }
            }
        } else {
            let read = match late.load(Ordering::Relaxed) >= PATIENCE {
                true => {
                    let message = "not tried, because other checkouts of this project gave no \
                                   answer in time";
                    Err(Error::new(ErrorCode::TimedOut, message))
                }
                false => self.state(path, &listed.project.git_dir),
            };
            match read {
                Ok((status, state)) => {
                    if status.conflicted_unnamed > 0 {
                        let message = format!(
                            "files with a conflict and a name that is not UTF-8, or that Git \
                             itself never gives a file: {}",
                            status.conflicted_unnamed
                        );
                        let error = Error::new(ErrorCode::InvalidValue, message);
                        checkout.problems.push(error);
                    }
                    checkout.is_detached = status.branch.is_none();
                    checkout.branch = status.branch;
                    checkout.head = status.head;
                    checkout.state = Some(state);
                }
                Err(e) => {
                    if e.code == ErrorCode::TimedOut {
                        late.fetch_add(1, Ordering::Relaxed);
                    }
                    checkout.problems.push(e);
                }
            }
        }
        let head = checkout.head.as_ref();
        checkout.last_commit_ms = head.and_then(|head| listed.times.get(head).copied());
        checkout.attention = attention(&checkout, listed.has_remote);
        checkout
    }

    fn state(&self, path: &Path, git_dir: &str) -> Result<(git::Status, CheckoutState), Error> {
        let dirs = git::dirs(path)?;
        if dirs.shared != Path::new(git_dir) {
            let message = "this folder belongs to another repository now";
            return Err(Error::new(ErrorCode::ContentMismatch, message));
        }
        let mut status = self.git.within(self.limit).status(path)?;
        let files = std::mem::take(&mut status.conflicted_files);
        let state = CheckoutState {
            upstream: status.upstream.take(),
            changed: status.changed,
            staged: status.staged,
            untracked: status.untracked,
            conflicted: status.conflicted,
            conflicted_files: (status.conflicted > 0).then_some(files),
            operation: git::operation(&dirs.own),
        };
        Ok((status, state))
    }
}

pub(crate) fn text(path: &Path) -> Result<String, Error> {
    let error = || Error::new(ErrorCode::InvalidValue, "its path is not UTF-8");
    path.to_str().map(str::to_owned).ok_or_else(error)
}

pub(crate) fn is_missing(path: &Path) -> bool {
    fs::metadata(path).is_err_and(|e| {
        matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    })
}

/// A checkout of which only the path is known.
fn unread(path: &str, why: Error) -> Checkout {
    let mut checkout = Checkout {
        id: CheckoutId::of(path),
        path: path.into(),
        is_main: Path::new(path).join(".git").is_dir(),
        is_missing: false,
        is_seen: true,
        is_other_disk: None,
        is_locked: false,
        is_detached: false,
        branch: None,
        head: None,
        last_commit_ms: None,
        state: None,
        attention: Vec::new(),
        problems: vec![why],
        since_scan: None,
    };
    checkout.attention = attention(&checkout, true);
    checkout
}

/// The checkouts with canonical paths. Git derives the path of the main one from
/// where the repository is, which is wrong if that is somewhere else. Then it is
/// where Fleet found it.
pub(crate) fn known_paths(found: Vec<Worktree>, git_dir: &str, places: &[String]) -> Vec<Tree> {
    let is_main = |path: &str| {
        let dirs = git::dirs(Path::new(path));
        dirs.is_ok_and(|dirs| dirs.own == dirs.shared && dirs.own == Path::new(git_dir))
    };
    let mut paths = BTreeSet::new();
    let mut trees = Vec::new();
    for (index, mut tree) in found.into_iter().enumerate() {
        if tree.is_bare {
            continue;
        }
        if index == 0 && !is_main(&tree.path) {
            if let Some(place) = places.iter().find(|place| is_main(place)) {
                tree.path.clone_from(place);
            }
        } else if let Ok(Some(real)) =
            fs::canonicalize(&tree.path).map(|real| real.to_str().map(str::to_owned))
        {
            tree.path = real;
        }
        if paths.insert(tree.path.clone()) {
            let is_main = index == 0;
            trees.push(Tree { is_main, tree });
        }
    }
    trees
}

/// The name of the folder that people know: that of the main checkout, or that of
/// the repository without `.git`.
pub(crate) fn name(main: Option<&str>, git_dir: &str) -> String {
    let last = |path: &Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    let path = Path::new(git_dir);
    let own = last(path).filter(|name| !name.starts_with('.'));
    let own = own.map(|name| name.strip_suffix(".git").unwrap_or(&name).to_owned());
    let around = || path.parent().and_then(last);
    let name = main.and_then(|main| last(Path::new(main)));
    name.or(own)
        .or_else(around)
        .unwrap_or_else(|| git_dir.into())
}

#[cfg(test)]
mod tests {
    use super::name;

    #[test]
    fn a_project_has_the_name_of_its_folder() {
        let folder = "/home/example/shop";
        assert_eq!(name(Some(folder), "/home/example/shop/.git"), "shop");
        assert_eq!(name(Some(folder), "/srv/other/.git"), "shop");
        assert_eq!(name(None, "/srv/shop.git"), "shop");
        assert_eq!(name(None, "/srv/shop/.bare"), "shop");
        assert_eq!(name(None, "/srv/shop/.git"), "shop");
    }
}
