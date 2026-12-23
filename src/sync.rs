//! Makes every computer as the configuration says, and undoes that again. What is
//! in the configuration is the permission, so nobody is asked. `docs/sync.md` says
//! what a user can rely on. Each skill is a run of its own, with all the checks of
//! one that somebody typed `yes` for.

use std::collections::BTreeMap;
use std::panic::resume_unwind;
use std::path::Path;
use std::thread;

use serde::{Deserialize, Serialize};

use crate::apply::carry_out;
use crate::config::PinnedPackage;
use crate::contract::{Message, decode, encode};
use crate::error::{Error, ErrorCode};
use crate::inspect::untold;
use crate::measure::clock;
use crate::model::{Desired, PackageName, ProductId, RunId, RunState, TargetId};
use crate::overview::allow_many_files;
use crate::plan::{self, Answer, Ask, is_here, propose, random};
use crate::remote::{self, Ended, Finished};
use crate::rollback;
use crate::store::{ADVICE, STORE_LOCK, Store, unfinished};

/// The answer to `fleet sync`, and to `fleet rollback` with the ID of a sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Synced {
    /// What `fleet rollback` needs to undo all of this. `None` if nothing changed.
    pub id: Option<RunId>,
    /// What was updated in the lock file first. Always empty for an undo.
    pub pinned: Vec<PinnedPackage>,
    pub computers: Vec<Computer>,
}

impl Message for Synced {
    const SCHEMA: &'static str = "fleet.sync";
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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// It was right already.
    Unchanged,
    Changed,
    /// It is not as it should be. Fleet changed nothing, or put it back.
    Refused,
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
            let skills = computer
                .skills
                .iter()
                .map(move |skill| match skill.outcome {
                    Outcome::Unchanged | Outcome::Changed => 0,
                    Outcome::Refused => 5,
                    Outcome::Unknown => unknown,
                });
            skills.chain(error)
        });
        codes.max().unwrap_or(0)
    }
}

/// What one sync changed, which is what it takes to undo it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Made {
    /// The oldest run of each computer first.
    runs: Vec<(Ask, RunId)>,
}

impl Message for Made {
    const SCHEMA: &'static str = "fleet.sync-record";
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

/// Places everything that the configuration asks for, on all targets or only on
/// this one. `sources` is the folder of the lock file.
pub fn sync(
    root: &Path,
    desired: &Desired,
    sources: &str,
    only: Option<&TargetId>,
) -> Result<Synced, Error> {
    if let Some(id) = only {
        plan::target(desired, id)?;
    }
    let store = Store::open(root)?;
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
        let skills = |product: &ProductId| {
            let ask = |skill: &PackageName| Ask {
                target: id.clone(),
                product: Some(product.clone()),
                skill: skill.clone(),
            };
            target.skills.keys().map(ask).collect::<Vec<_>>()
        };
        (
            id.clone(),
            target.products.keys().flat_map(skills).collect::<Vec<_>>(),
        )
    });
    at_once(&store, jobs.collect(), |id, asks, skills| {
        let told = |ask: &Ask, ended| skills.push(Skill::new(ask, ended));
        if plan::target(desired, id)?.route.is_some() {
            return remote::install_all(&store, desired, sources, id, asks, told);
        }
        is_here(root, desired, id)?;
        if here.len() > 1 {
            let message = format!(
                "this computer can be any of {}; run 'fleet sync --target ID' once with the one \
                 that it is",
                here.join(", ")
            );
            return Err(Error::new(ErrorCode::WrongTarget, message));
        }
        let propose = |ask: &Ask| propose(root, desired, Some(sources), ask.clone(), clock);
        each(&store, root, asks, propose, told)
    })
}

/// Undoes every run of a sync, the newest first.
pub fn undo(root: &Path, store: &Store, made: Made) -> Result<Synced, Error> {
    let mut jobs = BTreeMap::<TargetId, Vec<(Ask, RunId)>>::new();
    for (ask, run) in made.runs.into_iter().rev() {
        jobs.entry(ask.target.clone()).or_default().push((ask, run));
    }
    at_once(store, jobs.into_iter().collect(), |id, runs, skills| {
        let told = |(ask, _): &(Ask, RunId), ended| skills.push(Skill::new(ask, ended));
        let is_there =
            |(_, run): &(Ask, RunId)| Ok::<_, Error>(remote::sent(store, run)?.is_some());
        if runs.first().map(is_there).transpose()? == Some(true) {
            return remote::rollback_all(store, id, runs, told);
        }
        let propose = |(_, run): &(Ask, RunId)| rollback::propose(store, root, run, clock);
        each(store, root, runs, propose, told)
    })
}

/// Works on all computers at the same time, and keeps what was changed. Two of
/// these commands wait for each other at each computer, so that the second one finds
/// the work of the first instead of being in its way.
fn at_once<T: Send + Sync>(
    store: &Store,
    jobs: Vec<(TargetId, Vec<T>)>,
    work: impl Fn(&TargetId, &[T], &mut Vec<Skill>) -> Result<(), Error> + Sync,
) -> Result<Synced, Error> {
    let id = RunId::from_random(random()?);
    allow_many_files();
    let one = |(target, items): (TargetId, Vec<T>)| {
        let mut skills = Vec::new();
        let lock = store.lock(&format!("sync-{target}"));
        let result = lock.and_then(|_lock| work(&target, &items, &mut skills));
        Computer {
            target,
            error: result.err(),
            not_tried: items.len() - skills.len(),
            skills,
        }
    };
    let computers = thread::scope(|threads| {
        let start = |job| threads.spawn(|| one(job));
        let started: Vec<_> = jobs.into_iter().map(start).collect();
        let ended = started.into_iter().map(|thread| thread.join());
        ended
            .map(|one| one.unwrap_or_else(|panic| resume_unwind(panic)))
            .collect()
    });
    let mut sync = Synced {
        id: None,
        pinned: Vec::new(),
        computers,
    };
    let mut runs = Vec::new();
    for Computer { target, skills, .. } in &sync.computers {
        runs.extend(skills.iter().filter_map(|skill| {
            let ask = Ask {
                target: target.clone(),
                product: Some(skill.product.clone()),
                skill: skill.skill.clone(),
            };
            let is_there = matches!(skill.outcome, Outcome::Changed | Outcome::Unknown);
            Some((ask, skill.run.clone().filter(|_| is_there)?))
        }));
    }
    if !runs.is_empty() {
        let made = Made { runs };
        let kept = encode(&made).and_then(|bytes| store.create(&path(&id), &bytes));
        kept.map_err(|e| {
            let runs: Vec<_> = made.runs.iter().map(|(_, run)| run.as_str()).collect();
            let message = format!(
                "everything was done, but this was not written down, so 'fleet rollback' can only \
                 undo each run by itself: {e}; the runs are {}",
                runs.join(", ")
            );
            Error::new(ErrorCode::OutcomeUnknown, message)
        })?;
        sync.id = Some(id);
    }
    Ok(sync)
}

/// The same as `remote::each`, on this computer.
fn each<T>(
    store: &Store,
    root: &Path,
    items: &[T],
    propose: impl Fn(&T) -> Result<Answer, Error>,
    mut told: impl FnMut(&T, Ended),
) -> Result<(), Error> {
    for item in items {
        let answer = propose(item).or_else(|e| match e.code {
            // Another process can be in the middle of that run. Then it has this lock.
            ErrorCode::UnsettledRun => {
                drop(store.lock(STORE_LOCK)?);
                propose(item)
            }
            _ => Err(e),
        });
        let run = match &answer {
            Ok(Answer {
                outcome: plan::Outcome::Planned(plan),
                ..
            }) => Some(plan.run.clone()),
            _ => None,
        };
        let ended = answer.and_then(|answer| carry_out(store, root, answer));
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
        let (outcome, run, reason) = match result {
            Err(e) if e.code == ErrorCode::OutcomeUnknown => (Outcome::Unknown, run, Some(e)),
            Err(e) => (Outcome::Refused, None, Some(e)),
            Ok(Finished::Not(answer)) => match answer.outcome {
                plan::Outcome::Refused(refusals) => {
                    let code = refusals[0].reason.code;
                    let all = refusals.iter().map(|r| format!("{}: {}", r.path, r.reason));
                    let all = all.collect::<Vec<_>>().join("; ");
                    (Outcome::Refused, None, Some(Error::new(code, all)))
                }
                _ => (Outcome::Unchanged, None, None),
            },
            Ok(Finished::Run(done)) => {
                let (state, reason) = (done.report.state, done.report.reason);
                let run = done.report.run;
                match state {
                    Some(RunState::Committed) => (Outcome::Changed, Some(run), None),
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
        }
    }
}
