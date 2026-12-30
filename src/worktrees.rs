//! The worktrees of all known projects, and which of them can go. This part gathers
//! the facts; [`judge`] decides. `docs/worktrees.md` explains it for people.

pub mod backup;
pub mod changes;
mod contents;
mod listed;
mod look;
mod machine;
mod made;
mod names;
mod processes;
mod pull;
pub mod remove;
pub mod restore;
pub mod save;
mod stop;
mod tree;

pub(crate) use look::short;

use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::contract::{self, Message, Room, Version};
use crate::error::{Error, ErrorCode};
use crate::git::{self, Git};
use crate::look::{Here, Progress, each};
use crate::model::worktree::{Size, Worktree, judge};
use crate::model::{ChangesSinceScan, Listing, MergeState, Millis, Problems, Project, Source};
use crate::operate;
use crate::projects;
use crate::status::{is_damage, load, usable};
use crate::store::Store;
use look::{Asked, Look, Told};
use made::Rules;

const FILE: &str = "worktrees/this-computer.json";

/// The answer to `fleet worktrees`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worktrees {
    /// The clock of the computer that this is about, like all times in it.
    pub now_ms: Millis,
    /// `None` if nobody looked yet. This and the next two are.
    pub worktrees: Option<Source<List>>,
    /// In how many folders T3 Code has tasks.
    pub tasks: Option<Source<u32>>,
    /// How many programs showed what they use.
    pub processes: Option<Source<u32>>,
}

impl Message for Worktrees {
    const SCHEMA: &'static str = "fleet.worktrees";
    /// 1.1: `since_scan` and `changes_since_scan`. 1.2: `docker`, `pull_request` and
    /// `integration`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    /// When `fleet projects` looked for them. A project that is newer is not in here.
    pub projects_read_at_ms: Millis,
    pub took_ms: Millis,
    /// How many can go, and what they take. Also those that did not fit in the list.
    pub removable: u32,
    pub removable_size: Size,
    /// First those that can go. In each group the largest comes first.
    pub worktrees: Vec<Worktree>,
    /// How many there are next to these.
    pub left_out: u32,
    /// What Fleet did after this scan. `None` in what is stored, and if an older Fleet
    /// answered, which does not look at that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_since_scan: Option<ChangesSinceScan>,
}

/// How to look again.
#[derive(Clone, Copy, Default)]
pub struct Refresh<'a> {
    /// Only used if nobody looked for projects yet, see [`projects::answer`].
    pub roots: &'a [String],
    /// Whether to ask GitHub about work that is not merged. Without it no look uses the
    /// network.
    pub pull_requests: bool,
}

/// The stored result, or a new one that is stored.
pub fn answer(
    here: &Here<'_>,
    refresh: Option<Refresh<'_>>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Worktrees, Error> {
    let mut known = match refresh {
        Some(how) => self::refresh(here, how, tell)?,
        None => stored(here)?,
    };
    mark(here, &mut known);
    known.now_ms = (here.clock)();
    Ok(known)
}

/// Says what Fleet did to these worktrees after the look, also if that was during it.
fn mark(here: &Here<'_>, known: &mut Worktrees) {
    let Some(source) = &mut known.worktrees else {
        return;
    };
    let read_at_ms = source.read_at_ms();
    let Some(list) = source.data_mut() else {
        return;
    };
    let later = operate::since(here, (read_at_ms, read_at_ms));
    for one in &mut list.worktrees {
        one.since_scan = later.of(Path::new(&one.path), read_at_ms);
    }
    let has_marks = list.worktrees.iter().any(|one| one.since_scan.is_some());
    let can_be_cut = list.left_out > 0 && later.has_steps();
    list.changes_since_scan = Some(later.sum(has_marks || can_be_cut));
}

fn stored(here: &Here<'_>) -> Result<Worktrees, Error> {
    let advise = |e: Error| match is_damage(e.code) {
        true => {
            let message = format!("{e}; 'fleet worktrees --refresh' looks again and replaces it");
            Error::new(e.code, message)
        }
        false => e,
    };
    let known = match Store::open_existing(here.root)? {
        Some(store) => load::<Worktrees>(&store, FILE).map_err(advise)?,
        None => None,
    };
    Ok(known.unwrap_or(Worktrees {
        now_ms: 0,
        worktrees: None,
        tasks: None,
        processes: None,
    }))
}

/// Looks at one worktree at this moment, without anything that is stored. `path` can
/// lead to it over a link. Whoever is going to change it has to do this directly
/// before, and to look at the verdict of this answer, as [`remove`] and [`save`] do. It is the same
/// look as the one for the list.
///
/// An error means that Git knows no such worktree, or that nobody can tell.
pub fn examine(
    here: &Here<'_>,
    path: &Path,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Worktree, Error> {
    let now_ms = (here.clock)();
    let stop = Arc::new(AtomicBool::new(false));
    let store = Store::open(here.root)?;
    let look = Look {
        git: Git::find(stop.clone())?,
        store: &store,
        home: here.home,
        rules: Rules::read(here.home)?,
        stop: &stop,
    };
    let missing = |e| Error::new(ErrorCode::MissingFile, format!("{}: {e}", path.display()));
    let real = projects::text(&path.canonicalize().map_err(missing)?)?;
    let git_dir = projects::text(&git::dirs(Path::new(&real))?.shared)?;
    let told = look.list(&git_dir, None, std::slice::from_ref(&real))?;
    let known = told.known.into_iter().find(|known| known.path == real);
    let known = known.ok_or_else(|| {
        let message = format!("{real} is no checkout that its repository knows");
        Error::new(ErrorCode::ContentMismatch, message)
    })?;
    // Git can take a while, and somebody can stop waiting for it.
    let asked = each(
        &stop,
        &[known],
        |known| look.ask_git(known, &AtomicU32::new(0)),
        |_| tell(Progress::default()),
    )?
    .remove(0);
    let mut found = look.read_contents(asked, tell)?;
    found.problems.extend(told.hidden);
    // The last things to look at are those that can begin at any moment.
    let folders = BTreeSet::from([PathBuf::from(&found.path)]);
    let around = look.around(&folders, now_ms, tell)?;
    around.add_to(&mut found);
    found.verdict = judge(&found.facts, now_ms);
    Ok(found)
}

fn refresh(
    here: &Here<'_>,
    how: Refresh<'_>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Worktrees, Error> {
    let store = Store::open(here.root)?;
    // Two of these at once only make each other slow.
    let _lock = store.try_lock("worktrees").map_err(|e| match e.code {
        ErrorCode::Busy => Error::new(e.code, "somebody looks at the worktrees already"),
        _ => e,
    })?;
    // A file of a newer Fleet has to stay, so find that out before the work.
    usable(load::<Worktrees>(&store, FILE))?;
    let mut known = projects::answer(here, false, how.roots, tell)?;
    if known.projects.is_none() {
        known = projects::answer(here, true, how.roots, tell)?;
    }
    let (read_at_ms, began) = ((here.clock)(), Instant::now());
    let nothing = |why| Worktrees {
        now_ms: (here.clock)(),
        worktrees: Some(Source::without(read_at_ms, why)),
        tasks: None,
        processes: None,
    };
    let projects = known.projects.as_ref();
    let Some(listing) = projects.and_then(Source::data) else {
        let first = projects.and_then(|source| source.problems().first());
        let why = first.map(|problem| problem.error.clone());
        let unknown = || Error::new(ErrorCode::Internal, "the projects are not known");
        return Ok(nothing(why.unwrap_or_else(unknown)));
    };
    let stop = Arc::new(AtomicBool::new(false));
    let git = match Git::find(stop.clone()) {
        Ok(git) => git,
        Err(e) => return Ok(nothing(e)),
    };
    store.clear_scratch()?;
    let mut problems = Problems::default();
    let look = Look {
        git,
        store: &store,
        home: here.home,
        // Without them more has to stay.
        rules: problems.keep(Rules::read(here.home)).unwrap_or_default(),
        stop: &stop,
    };
    let at = (read_at_ms, how.pull_requests);
    let worktrees = look_at_all(&look, listing, at, &mut problems, tell)?;
    let (worktrees, tasks, processes) = worktrees;
    let mut list = List {
        projects_read_at_ms: projects.map_or(0, Source::read_at_ms),
        took_ms: began.elapsed().as_millis() as Millis,
        removable: 0,
        removable_size: Size {
            shared_bytes: Some(0),
            ..Size::default()
        },
        worktrees,
        left_out: 0,
        changes_since_scan: None,
    };
    list.finish(&mut problems)?;
    let mut result = Worktrees {
        now_ms: (here.clock)(),
        worktrees: Some(Source::new(read_at_ms, list, problems)),
        tasks: Some(tasks),
        processes: Some(processes),
    };
    let kept = contract::encode(&result).and_then(|bytes| store.replace(FILE, &bytes));
    if let Err(e) = kept {
        // A full disk is a likely reason to ask, and then this fails.
        let message = format!("this result could not be stored as it should: {e}");
        let source = result.worktrees.take();
        result.worktrees = source.map(|source| source.with(Error::new(e.code, message)));
    }
    Ok(result)
}

type All = (Vec<Worktree>, Source<u32>, Source<u32>);

fn look_at_all(
    look: &Look<'_>,
    listing: &Listing,
    (read_at_ms, pull_requests): (Millis, bool),
    problems: &mut Problems,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<All, Error> {
    let mut items = 0;
    let mut progress = |at: Option<String>| {
        items += u64::from(at.is_some());
        tell(Progress {
            items,
            bytes: 0,
            at,
        })
    };
    if listing.left_out() != (0, 0) {
        let message = "there are more projects or checkouts than 'fleet projects' can list";
        problems.add(Error::new(ErrorCode::MessageTooLarge, message));
    }
    let list = |project: &Project| {
        let places: Vec<_> = project.checkouts.iter().map(|c| c.path.clone()).collect();
        look.list(&project.git_dir, Some(&project.name), &places)
    };
    let lists = each(look.stop, &listing.projects, list, |project| {
        progress(project.map(|project| project.git_dir.clone()))
    })?;
    let mut work = Vec::new();
    for (index, (project, list)) in listing.projects.iter().zip(lists).enumerate() {
        match list {
            Ok(Told {
                known,
                unnamed,
                hidden,
            }) => {
                if let Some(e) = hidden {
                    let message = format!("not all worktrees of {} are known: {e}", project.name);
                    problems.add(Error::new(e.code, message));
                }
                if unnamed > 0 {
                    let message = format!("{unnamed} checkouts have a path that is not UTF-8");
                    problems.add(Error::new(ErrorCode::InvalidValue, message));
                }
                let known = known.into_iter().filter(|known| !known.is_main);
                work.extend(
                    known
                        .enumerate()
                        .map(|(number, known)| (number, index, known)),
                );
            }
            Err(e) => {
                let message = format!(
                    "the worktrees of {} are not known: {e}; 'fleet projects --refresh' looks \
                     whether it is still there",
                    project.name
                );
                problems.add(Error::new(e.code, message));
            }
        }
    }
    // What is at work at this moment. All that begins later shows as a change.
    let folders = work.iter().map(|(.., known)| PathBuf::from(&known.path));
    let around = look.around(&folders.collect(), read_at_ms, &mut |_| progress(None))?;

    // The first of each project, then the second of each, and so on. So a project that
    // is slow does not take all places at once.
    work.sort_by_key(|(number, index, _)| (*number, *index));
    let late: Vec<_> = listing.projects.iter().map(|_| AtomicU32::new(0)).collect();
    let mut asked = each(
        look.stop,
        &work,
        |(_, index, known)| look.ask_git(known, &late[*index]),
        |done| progress(done.map(|(.., known)| known.path.clone())),
    )?;
    if pull_requests {
        ask_github(look, &mut asked, problems, &mut progress)?;
    }
    let (mut items, mut bytes) = (items, 0);
    let mut found = Vec::new();
    for one in asked {
        let mut last = (0, 0);
        let mut one = look.read_contents(one, &mut |now| {
            last = (now.items, now.bytes);
            tell(Progress {
                items: items + now.items,
                bytes: bytes + now.bytes,
                at: now.at,
            })
        })?;
        (items, bytes) = (items + last.0, bytes + last.1);
        around.add_to(&mut one);
        one.verdict = judge(&one.facts, read_at_ms);
        for e in &one.problems {
            let message = "a worktree could not be read completely, and says why itself";
            problems.add(Error::new(e.code, message));
        }
        found.push(one);
    }
    Ok((found, around.tasks, around.processes))
}

/// Adds what GitHub says about the work that Git here does not call merged. That nobody could
/// tell is a problem, and changes no verdict.
fn ask_github(
    look: &Look<'_>,
    asked: &mut [Asked],
    problems: &mut Problems,
    progress: &mut dyn FnMut(Option<String>) -> Result<(), Error>,
) -> Result<(), Error> {
    let is_open = |one: &&mut Asked| {
        let state = one.found.facts.merge.state;
        // One without a commit could not be read.
        matches!(state, MergeState::NotMerged | MergeState::Unknown) && one.found.head.is_some()
    };
    let mut open: Vec<_> = asked.iter_mut().filter(is_open).collect();
    let ask = |one: &&mut Asked| {
        let work = pull::Work {
            folder: Path::new(&one.found.path),
            branch: one.found.branch.as_deref(),
            head: one.found.head.as_deref().unwrap_or_default(),
        };
        pull::all(&look.git, work, look.stop)
    };
    let answers = each(look.stop, &open, ask, |done| {
        progress(done.map(|one| one.found.path.clone()))
    })?;
    for (one, answer) in open.iter_mut().zip(answers) {
        match answer {
            Ok(known) => {
                one.found.facts.pull_request = known.pull_request;
                one.found.facts.integration = known.integration;
            }
            Err(e) => {
                let name = &one.found.project_name;
                let message = format!("the pull requests of {name} are not known: {e}");
                problems.add(Error::new(e.code, message));
            }
        }
    }
    Ok(())
}

impl List {
    /// Adds up, sorts, and leaves out what does not fit.
    fn finish(&mut self, problems: &mut Problems) -> Result<(), Error> {
        let sum = &mut self.removable_size;
        for one in self.worktrees.iter().filter(|w| w.verdict.is_removable()) {
            self.removable += 1;
            let Some(size) = one.size else {
                sum.is_at_least = true;
                continue;
            };
            sum.disk_bytes += size.disk_bytes;
            sum.shared_bytes = sum.shared_bytes.zip(size.shared_bytes).map(|(a, b)| a + b);
            sum.is_at_least |= size.is_at_least;
        }
        self.worktrees.sort_by_cached_key(|one| {
            let bytes = one.size.map(|size| size.disk_bytes);
            (
                !one.verdict.is_removable(),
                Reverse(bytes),
                one.path.clone(),
            )
        });
        self.left_out = Room::default().fit(&mut self.worktrees)?;
        if self.left_out > 0 {
            let message = format!(
                "there are {} more worktrees, which do not fit in one answer",
                self.left_out
            );
            problems.add(Error::new(ErrorCode::MessageTooLarge, message));
        }
        Ok(())
    }
}
