//! Makes every computer as the configuration says, and undoes that again. What is
//! in the configuration is the permission, so nobody is asked. `docs/sync.md` says
//! what a user can rely on. Each skill is a run of its own, with all the checks of
//! one that somebody typed `yes` for.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Not;
use std::panic::resume_unwind;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread;

use serde::{Deserialize, Serialize};

use crate::apply::{carry_out, reconcile, stored};
use crate::config::PinnedPackage;
use crate::contract::{Message, Version, decode, encode};
use crate::error::{Error, ErrorCode};
use crate::inspect::untold;
use crate::measure::clock;
use crate::model::{
    Desired, DesiredTarget, LinkChange, Millis, PackageName, Plan, ProductId, Refusal, RunId,
    RunState, TakeOver, TargetId, kept_folder, kept_path, reserved,
};
use crate::overview::allow_many_files;
use crate::plan::{
    self, Answer, Ask, Places, SourcePlaces, is_here, propose_beside, random, real_root, subject,
};
use crate::remote::{self, Ended, Finished};
use crate::rollback;
use crate::store::{ADVICE, STORE_LOCK, Store, unfinished};

/// The lock for all of a sync and all of an undo. The second one then finds the work
/// of the first, instead of being in its way.
pub const LOCK: &str = "sync";

/// The answer to `fleet sync`, and to `fleet rollback` with the ID of a sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Synced {
    /// What `fleet rollback` needs to undo all of this. `None` if there is nothing
    /// that it could undo.
    pub id: Option<RunId>,
    /// What was updated in the lock file first. Always empty for an undo.
    pub pinned: Vec<PinnedPackage>,
    /// Only for an undo: later syncs that changed the same skills and have to be
    /// undone before this one.
    pub undo_first: Vec<RunId>,
    pub computers: Vec<Computer>,
}

impl Message for Synced {
    const SCHEMA: &'static str = "fleet.sync";
    /// 1.1 added `planned` and `taken_over`, 1.2 `kept` in that and `still_kept`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Computer {
    pub target: TargetId,
    /// Why nothing was done here, or nothing more after `skills`.
    pub error: Option<Error>,
    pub skills: Vec<Skill>,
    /// How many skills are not in `skills`, because nothing was tried for them.
    pub not_tried: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    pub product: ProductId,
    pub skill: PackageName,
    pub outcome: Outcome,
    /// `None` if nothing was started.
    pub run: Option<RunId>,
    /// Why it was refused, or why nobody knows how it ended.
    pub reason: Option<Error>,
    /// What Fleet did not make and this replaces. An undo puts it back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub taken_over: Vec<TakenOver>,
    /// Only for a removal: the full paths of what Fleet took over there before and keeps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub still_kept: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TakenOver {
    pub path: String,
    /// What the link says. For a folder or file: the full path of where it is kept, and as
    /// long as nothing was changed only that of the folder with everything that is.
    pub to: String,
    /// Whether it is a folder or file. It is left out for a link.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub kept: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// It was right already.
    Unchanged,
    Changed,
    /// Somebody only wanted to know. This is what would change.
    Planned,
    /// It is not as it should be. Fleet changed nothing, or put everything back.
    Refused,
    /// Something of somebody else came in the way during the run. That was left
    /// alone, and a part of what the run did can still be there.
    Conflict,
    /// The run is not finished, or nobody here knows how it ended.
    Unknown,
}

impl Synced {
    /// 0 if everything is as it should be.
    pub fn exit_code(&self) -> u8 {
        let unknown = ErrorCode::OutcomeUnknown.exit_code();
        let codes = self.computers.iter().flat_map(|computer| {
            let error = computer.error.as_ref();
            let error = error.map(|e| e.code.exit_code().max(5));
            let not_tried = (computer.not_tried > 0).then_some(5);
            let skills = computer
                .skills
                .iter()
                .map(move |skill| match skill.outcome {
                    Outcome::Unchanged | Outcome::Changed | Outcome::Planned => 0,
                    Outcome::Refused | Outcome::Conflict => 5,
                    Outcome::Unknown => unknown,
                });
            skills.chain(error).chain(not_tried)
        });
        codes.max().unwrap_or(0)
    }
}

/// The runs that one sync started or was about to start. That is what it takes to
/// undo it.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Made {
    /// When this computer began with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at_ms: Option<Millis>,
    /// The oldest run of each computer first.
    runs: Vec<(Ask, RunId)>,
    /// Those that are other computers.
    remote: BTreeSet<TargetId>,
}

impl Made {
    /// `None` if an earlier Fleet made it.
    pub fn at_ms(&self) -> Option<Millis> {
        self.at_ms
    }

    /// The oldest run of each computer first.
    pub fn runs(&self) -> &[(Ask, RunId)] {
        &self.runs
    }

    /// As if a sync had made this one run.
    pub(crate) fn one(plan: &Plan, is_remote: bool) -> Self {
        let body = &plan.body;
        let ask = Ask {
            target: body.target.id.clone(),
            product: Some(body.product.clone()),
            skill: body.skill.clone(),
            take_over: false,
            same: false,
            remove: false,
        };
        let remote = is_remote.then(|| ask.target.clone());
        Self {
            at_ms: None,
            runs: vec![(ask, plan.run.clone())],
            remote: remote.into_iter().collect(),
        }
    }

    /// Only these runs.
    pub fn only(mut self, these: &BTreeSet<RunId>) -> Self {
        self.runs.retain(|(_, run)| these.contains(run));
        self
    }

    pub(crate) fn is_remote(&self, id: &TargetId) -> bool {
        self.remote.contains(id)
    }

    /// The runs of each computer in the order in which they are undone: the newest first.
    pub(crate) fn newest_first(&self) -> Vec<(TargetId, Vec<(Ask, RunId)>)> {
        let mut jobs = BTreeMap::<_, Vec<_>>::new();
        for (ask, run) in self.runs.iter().rev() {
            let job = jobs.entry(ask.target.clone()).or_default();
            job.push((ask.clone(), run.clone()));
        }
        jobs.into_iter().collect()
    }
}

impl Message for Made {
    const SCHEMA: &'static str = "fleet.sync-record";
    /// 1.1 added `take_over` and `remove` to a question, 1.2 `same`, 1.3 `at_ms`.
    const VERSION: Version = Version { major: 1, minor: 3 };
}

fn path(id: &RunId) -> String {
    format!("syncs/{id}.json")
}

/// The sync with this ID, if there is one.
pub fn made(store: &Store, id: &RunId) -> Result<Option<Made>, Error> {
    let bytes = store.read(&path(id))?;
    let made = bytes.map(|bytes| decode(&bytes)).transpose();
    made.map_err(|e| {
        let message = format!("cannot use {}: {e}{ADVICE}", store.at(&path(id)));
        Error::new(ErrorCode::DamagedPlan, message)
    })
}

/// One skill for one product of a target.
pub type Goal = (TargetId, ProductId, PackageName);

/// What somebody wants of a [`sync`].
#[derive(Clone, Copy, Debug, Default)]
pub struct Wish<'a> {
    /// `None` for all targets.
    pub only: Option<&'a TargetId>,
    /// What it may replace of what Fleet did not make.
    pub take_over: TakeOver,
    /// Only takes this skill away, for every product.
    pub remove: Option<&'a PackageName>,
    /// Places nothing else than these. `None` for everything.
    pub these: Option<&'a BTreeSet<Goal>>,
    /// The installations of Fleet on other computers that somebody said yes to. `None` for
    /// whatever is paired.
    pub paired: Option<&'a BTreeMap<TargetId, String>>,
    /// Makes the plans and carries out none.
    pub is_dry_run: bool,
}

/// Places everything that the configuration asks for: the skills, and after those of a
/// product its instructions. Or removes one skill that it does not ask for any more.
/// `sources` is the folder of the lock file. The caller has [`LOCK`] since before it
/// read the configuration.
pub fn sync(
    root: &Path,
    store: &Store,
    desired: &Desired,
    sources: &str,
    wish: Wish,
    tell: Tell,
) -> Result<Synced, Error> {
    let Wish {
        only, is_dry_run, ..
    } = wish;
    let instructions = [reserved(&desired.owner)?];
    if let Some(name) = wish.remove.filter(|name| instructions.contains(name)) {
        let message = format!(
            "{name} is no skill but the general instructions; 'fleet rollback' with the ID of \
             the sync that placed them takes them away"
        );
        return Err(Error::new(ErrorCode::InvalidValue, message));
    }
    if let Some(id) = only {
        plan::target(desired, id)?;
    }
    let all = desired.targets.iter();
    let all: Vec<_> = all
        .filter(|(id, _)| only.is_none_or(|only| only == *id))
        .collect();
    // Before the first run, nothing says which of several this computer is.
    let here = all
        .iter()
        .filter(|(id, _)| is_here(root, desired, id).is_ok());
    let here: Vec<_> = here.map(|(id, _)| id.as_str()).collect();
    let jobs = all.into_iter().map(|(id, target)| {
        let asks = asked(desired, (id, target), &instructions, wish);
        (id.clone(), asks)
    });
    // Nobody has to answer who gets nothing of these.
    let jobs = jobs.filter(|(_, asks)| wish.these.is_none() || !asks.is_empty());
    let jobs: Vec<_> = jobs.collect();
    if wish.remove.is_some() {
        // Nothing goes anywhere as long as it is wanted somewhere.
        let mut asks = jobs.iter().flat_map(|(_, asks)| asks);
        asks.try_for_each(|ask| plan::asked(desired, ask).map(|_| ()))?;
    }
    let looks = wish.take_over != TakeOver::Nothing;
    let places = looks.then(|| SourcePlaces::find(desired, Path::new(sources)));
    let places = places.transpose()?;
    at_once(store, jobs, tell, |id, asks, log, skills| {
        let told = |ask: &Ask, ended| {
            skills.push(Skill::new(ask, ended));
            log.is_done();
        };
        if plan::target(desired, id)?.route.is_some() {
            let start = |ask: &Ask, run: &RunId| log.add(ask, run, true);
            let start = (!is_dry_run).then_some(start);
            let paired = wish.paired.map(|all| all.get(id).map(String::as_str));
            return remote::install_all(store, desired, sources, (id, paired), asks, start, told);
        }
        is_here(root, desired, id)?;
        if here.len() > 1 {
            return Err(plan::any_of(&here));
        }
        if wish.remove.is_none() {
            apart(root, plan::target(desired, id)?)?;
        }
        let propose = |ask: &Ask| {
            let about = subject(store, desired, sources, ask)?;
            let (ask, places) = (ask.clone(), places.as_ref());
            propose_beside(root, &about.desired, about.sources, ask, places, clock)
        };
        let start = |ask: &Ask, run: &RunId| log.add(ask, run, false);
        each(
            store,
            root,
            asks,
            propose,
            (!is_dry_run).then_some(start),
            told,
        )
    })
}

/// Everything that is wanted for this target.
fn asked(
    desired: &Desired,
    (id, target): (&TargetId, &DesiredTarget),
    instructions: &[PackageName],
    wish: Wish<'_>,
) -> Vec<Ask> {
    let asks = |product: &ProductId| {
        let ask = |skill: &PackageName| Ask {
            target: id.clone(),
            product: Some(product.clone()),
            skill: skill.clone(),
            take_over: wish.take_over == TakeOver::Links,
            same: wish.take_over == TakeOver::Same,
            remove: wish.remove.is_some(),
        };
        if let Some(skill) = wish.remove {
            return vec![ask(skill)];
        }
        let selected = desired.selected(target, [product]);
        let text = target.instructions.contains_key(product);
        let text = instructions.iter().filter(|_| text);
        let is_wanted = |skill: &&PackageName| {
            let goal = || (id.clone(), product.clone(), (*skill).clone());
            wish.these.is_none_or(|these| these.contains(&goal()))
        };
        let skills = selected.keys().chain(text).filter(is_wanted);
        skills.map(ask).collect::<Vec<_>>()
    };
    target.products.keys().flat_map(asks).collect()
}

/// Refuses two instruction files that are one file on this disk: the text of one product
/// would replace that of the other each time.
fn apart(root: &Path, target: &DesiredTarget) -> Result<(), Error> {
    let (root, mut places) = (real_root(root)?, Places::default());
    for (product, text) in &target.instructions {
        match places.add(product, &text.file, true, &root) {
            Err(e) if e.code == ErrorCode::NameConflict => return Err(e),
            // One that cannot be used is refused with its reason later.
            _ => {}
        }
    }
    Ok(())
}

/// Undoes every run of the sync with this ID, the newest first. The caller has
/// [`LOCK`] since before it read `made`. Those in `not_started` are only kept from starting,
/// so they are refused if they were carried out after all.
pub fn undo(
    root: &Path,
    store: &Store,
    id: &RunId,
    made: Made,
    not_started: &BTreeSet<RunId>,
    tell: Tell,
) -> Result<Synced, Error> {
    let mut answer = at_once(store, made.newest_first(), tell, |id, runs, log, skills| {
        if made.is_remote(id) {
            let start = |ask: &Ask, run: &RunId| log.add(ask, run, true);
            let told = |ask: &Ask, ended| {
                skills.push(Skill::new(ask, ended));
                log.is_done();
            };
            return remote::rollback_all(store, id, runs, not_started, Some(start), told);
        }
        let propose = |(_, run): &(Ask, RunId)| {
            if store.read_run(run)?.is_none() {
                // It may not start later either.
                reconcile(store, root, run, clock)?;
            }
            let state = store.read_run(run)?.map(|history| history.run().state);
            let (plan, _) = stored(store, run, Millis::MAX)?;
            match rollback::left_nothing(&plan, state) {
                Some(answer) => Ok(answer),
                None => {
                    rollback::still_wanted(run, not_started)?;
                    rollback::propose(store, root, run, clock)
                }
            }
        };
        let start = |(ask, _): &(Ask, RunId), run: &RunId| log.add(ask, run, false);
        let told = |(ask, _): &(Ask, RunId), ended| {
            skills.push(Skill::new(ask, ended));
            log.is_done();
        };
        each(store, root, runs, propose, Some(start), told)
    })?;
    let skills = answer.computers.iter().flat_map(|c| &c.skills);
    answer.undo_first = in_the_way(store, id, skills.filter_map(|skill| skill.reason.as_ref()));
    Ok(answer)
}

/// The later syncs with a run that stands in the way of undoing this one. What the
/// other computer says about it is text, so the runs are looked for in there.
pub(crate) fn in_the_way<'a>(
    store: &Store,
    undone: &RunId,
    reasons: impl Iterator<Item = &'a Error>,
) -> Vec<RunId> {
    let reasons = reasons.filter(|reason| reason.code == ErrorCode::OutdatedPlan);
    let reasons: Vec<_> = reasons.map(Error::to_string).collect();
    if reasons.is_empty() {
        return Vec::new();
    }
    let ids = store.list("syncs").unwrap_or_default();
    let ids = ids.iter().filter_map(|name| name.strip_suffix(".json"));
    let ids = ids.filter_map(|id| id.parse().ok());
    ids.filter(|id| id != undone)
        .filter(|id| {
            let made = made(store, id).ok().flatten();
            made.is_some_and(|made| {
                let is_named = |run: &RunId| reasons.iter().any(|r| r.contains(run.as_str()));
                made.runs.iter().any(|(_, run)| is_named(run))
            })
        })
        .collect()
}

/// What somebody can hear while it goes on.
pub enum News<'a> {
    /// The ID of this sync. Its first run is about to start.
    Starts(&'a RunId),
    /// How many answers there are, and how many there will be.
    Done(usize, usize),
}

pub type Tell<'a> = &'a (dyn Fn(News<'_>) + Sync);

/// Writes down each run before it starts, so that all of them can be undone
/// whatever happens then.
struct Log<'a> {
    store: &'a Store,
    id: RunId,
    made: Mutex<Made>,
    tell: Tell<'a>,
    done: AtomicUsize,
    all: usize,
}

impl Log<'_> {
    /// After an error the run may not start.
    fn add(&self, ask: &Ask, run: &RunId, is_remote: bool) -> Result<(), Error> {
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        made.runs.push((ask.clone(), run.clone()));
        if is_remote {
            made.remote.insert(ask.target.clone());
        }
        let written = encode(&*made).and_then(|bytes| self.store.replace(&path(&self.id), &bytes));
        written.map_err(|e| {
            made.runs.pop();
            let message = format!("not started, because it could not be written down first: {e}");
            Error::new(e.code, message)
        })?;
        if made.runs.len() == 1 {
            (self.tell)(News::Starts(&self.id));
        }
        Ok(())
    }

    /// One more has its answer.
    fn is_done(&self) {
        let before = self.done.fetch_add(1, Ordering::Relaxed);
        (self.tell)(News::Done(before + 1, self.all));
    }
}

/// Works on all computers at the same time.
fn at_once<T: Send + Sync>(
    store: &Store,
    jobs: Vec<(TargetId, Vec<T>)>,
    tell: Tell,
    work: impl Fn(&TargetId, &[T], &Log, &mut Vec<Skill>) -> Result<(), Error> + Sync,
) -> Result<Synced, Error> {
    let log = Log {
        store,
        id: RunId::from_random(random()?),
        made: Mutex::new(Made {
            at_ms: Some(clock()),
            ..Made::default()
        }),
        tell,
        done: AtomicUsize::new(0),
        all: jobs.iter().map(|(_, items)| items.len()).sum(),
    };
    allow_many_files();
    let one = |(target, items): (TargetId, Vec<T>)| {
        let mut skills = Vec::new();
        let result = work(&target, &items, &log, &mut skills);
        Computer {
            target,
            error: result.err(),
            not_tried: items.len() - skills.len(),
            skills,
        }
    };
    let computers: Vec<_> = thread::scope(|threads| {
        let start = |job| threads.spawn(|| one(job));
        let started: Vec<_> = jobs.into_iter().map(start).collect();
        let ended = started.into_iter().map(|thread| thread.join());
        ended
            .map(|one| one.unwrap_or_else(|panic| resume_unwind(panic)))
            .collect()
    });
    let skills = || computers.iter().flat_map(|computer| &computer.skills);
    if skills().all(|skill| skill.run.is_none()) {
        // One that stays names only runs that never started.
        let _ = store.remove(&path(&log.id));
    }
    let can_undo = |skill: &Skill| {
        skill.run.is_some() && matches!(skill.outcome, Outcome::Changed | Outcome::Unknown)
    };
    Ok(Synced {
        id: skills().any(can_undo).then_some(log.id),
        pinned: Vec::new(),
        undo_first: Vec::new(),
        computers,
    })
}

/// Tries again once if a run is not finished. Another process can be in the middle
/// of it, and then it has this lock.
pub fn patiently<T>(store: &Store, work: impl Fn() -> Result<T, Error>) -> Result<T, Error> {
    work().or_else(|e| match e.code {
        ErrorCode::UnsettledRun | ErrorCode::Busy => {
            drop(store.lock(STORE_LOCK)?);
            work()
        }
        _ => Err(e),
    })
}

/// The same as `remote::each`, on this computer. Without `start` it carries out nothing.
fn each<T>(
    store: &Store,
    root: &Path,
    items: &[T],
    propose: impl Fn(&T) -> Result<Answer, Error>,
    start: Option<impl Fn(&T, &RunId) -> Result<(), Error>>,
    mut told: impl FnMut(&T, Ended),
) -> Result<(), Error> {
    for item in items {
        let answer = patiently(store, || propose(item));
        let run = match &answer {
            Ok(Answer {
                outcome: plan::Outcome::Planned(plan),
                ..
            }) => Some(plan.run.clone()),
            _ => None,
        };
        let ended = answer.and_then(|answer| {
            let Some(start) = &start else {
                return Ok(Finished::Not(answer));
            };
            run.iter().try_for_each(|run| start(item, run))?;
            carry_out(store, root, answer)
        });
        match &ended {
            Err(e) if e.code == ErrorCode::UnsettledRun => return Err(e.clone()),
            Err(e) if e.code == ErrorCode::OutcomeUnknown => {
                told(item, (run, ended));
                return Ok(());
            }
            _ => told(item, (None, ended)),
        }
    }
    Ok(())
}

impl Skill {
    fn new(ask: &Ask, (run, result): Ended) -> Self {
        let (mut taken_over, mut still_kept) = (Vec::new(), Vec::new());
        let (outcome, run, reason) = match result {
            Err(e) if e.code == ErrorCode::OutcomeUnknown => (Outcome::Unknown, run, Some(e)),
            Err(e) => (Outcome::Refused, None, Some(e)),
            Ok(Finished::Not(answer)) => match answer.outcome {
                plan::Outcome::Refused(refusals) => {
                    (Outcome::Refused, None, Refusal::together(&refusals))
                }
                plan::Outcome::Planned(plan) => {
                    taken_over = taken(&plan, false);
                    still_kept = plan.body.still_kept;
                    (Outcome::Planned, None, None)
                }
                plan::Outcome::Unchanged(_) => (Outcome::Unchanged, None, None),
            },
            Ok(Finished::Run(done)) => {
                let (state, reason) = (done.report.state, done.report.reason);
                let run = done.report.run;
                match state {
                    Some(RunState::Committed) => {
                        taken_over = taken(&done.plan, true);
                        still_kept = done.plan.body.still_kept;
                        (Outcome::Changed, Some(run), None)
                    }
                    Some(RunState::Conflict) => {
                        let (code, why) = reason.map_or_else(
                            || (ErrorCode::NotManaged, "something was in the way".to_owned()),
                            |reason| (reason.code, reason.to_string()),
                        );
                        let message = format!("{why}; 'fleet inspect {run}' says what it left");
                        let reason = Some(Error::new(code, message));
                        (Outcome::Conflict, Some(run), reason)
                    }
                    Some(state) if state.is_final() => (Outcome::Refused, Some(run), reason),
                    _ => {
                        let reason = untold(&run, &reason.unwrap_or_else(|| unfinished(&run)));
                        (Outcome::Unknown, Some(run), Some(reason))
                    }
                }
            }
        };
        Self {
            product: ask
                .product
                .clone()
                .expect("each question names its product"),
            skill: ask.skill.clone(),
            outcome,
            run,
            reason,
            taken_over,
            still_kept,
        }
    }
}

/// Another run than this one can carry out the same later, so only one `is_done` can
/// say where exactly something is.
fn taken(plan: &Plan, is_done: bool) -> Vec<TakenOver> {
    let body = &plan.body;
    let taken = |change: &LinkChange| {
        let kept = change.takes().map(|kept| match is_done {
            true => {
                let run = kept.run.as_ref().unwrap_or(&plan.run);
                kept_path(&body.releases, run, &change.name)
            }
            false => kept_folder(&body.releases),
        });
        Some(TakenOver {
            path: body.folder.at(&change.name),
            kept: kept.is_some(),
            to: kept.or_else(|| change.taken().map(Into::into))?,
        })
    };
    body.changes.iter().filter_map(taken).collect()
}
