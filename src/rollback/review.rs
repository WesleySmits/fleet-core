//! What a `fleet rollback` would do, before anybody says yes to it. It looks and changes
//! nothing. `docs/sync.md` says what a user can rely on.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::resume_unwind;
use std::path::Path;
use std::thread;

use serde::{Deserialize, Serialize};

use super::{decide, left_nothing};
use crate::apply::stored;
use crate::contract::Message;
use crate::error::{Error, ErrorCode};
use crate::inspect::{Now, inspect, unreadable};
use crate::model::{
    Decision, Digest, LinkChange, Millis, Package, PackageName, Plan, ProductId, Refusal, RunId,
    TargetId, kept_path,
};
use crate::overview::allow_many_files;
use crate::plan::{self, Ask, read_owner, settled};
use crate::remote::{self, Ended, Finished};
use crate::store::{ADVICE, Store};
use crate::sync::{self, Made, Synced, in_the_way, patiently};
use crate::syncs::plan_of;

/// The answer to `fleet rollback RUN --review`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    /// The run or the sync that somebody wants to undo.
    pub id: RunId,
    /// Later syncs that changed the same skills and have to be undone before this one.
    pub undo_first: Vec<RunId>,
    pub computers: Vec<Computer>,
    /// The list to show to the person who decides. `None` if the yes would do nothing.
    pub question: Option<String>,
    /// What `--yes` needs, only after that person said yes to exactly this question.
    pub approval_code: Option<String>,
}

impl Message for Review {
    const SCHEMA: &'static str = "fleet.rollback-review";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Computer {
    pub target: TargetId,
    /// Why some of the runs are `unknown`.
    pub error: Option<Error>,
    /// All of them, in the order in which they are undone.
    pub runs: Vec<Run>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub run: RunId,
    pub product: ProductId,
    pub skill: PackageName,
    pub outcome: Outcome,
    /// Why it is refused.
    pub reason: Option<Error>,
    /// Empty unless it is `planned`.
    pub changes: Vec<Change>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The yes undoes it.
    Planned,
    /// It never began. The yes makes sure that it never will. If it begins before that and
    /// stops halfway, the yes is also for the `reconcile` that such a run needs.
    NotStarted,
    /// Everything is as it was before this run.
    Unchanged,
    Refused,
    /// Nobody looked.
    Unknown,
}

impl Outcome {
    /// Whether the yes does something for it.
    pub fn is_for_the_yes(self) -> bool {
        matches!(self, Self::Planned | Self::NotStarted)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub path: String,
    pub now: Thing,
    /// `Nothing` if it is taken away. Anything else is put back.
    pub then: Thing,
}

/// What can have one path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Thing {
    Nothing,
    /// What Fleet placed.
    Release {
        version: String,
        tree: Digest,
    },
    /// A link that Fleet did not make, with its text.
    Link {
        to: String,
    },
    /// A folder or file that Fleet did not make.
    Kept {
        /// Where Fleet keeps it as long as it is not in its own place.
        r#in: String,
    },
}

/// What was found about one run.
enum Seen {
    NotStarted,
    Unchanged,
    Planned,
    Refused(Vec<Refusal>),
}

/// The runs that this ID stands for, and whether it is that of a sync.
pub fn asked(store: &Store, id: &RunId) -> Result<(Made, bool), Error> {
    if let Some(made) = sync::made(store, id)? {
        return Ok((made, true));
    }
    let one = match remote::sent(store, id)? {
        Some(sent) => Made::one(&sent.plan, true),
        None => Made::one(&stored(store, id, Millis::MAX)?.0, false),
    };
    Ok((one, false))
}

/// Looks at all computers at the same time. `is_sync` is what [`asked`] said.
pub fn review(root: &Path, store: &Store, id: &RunId, made: &Made, is_sync: bool) -> Review {
    allow_many_files();
    let computers: Vec<_> = thread::scope(|threads| {
        let start = |(target, runs): (TargetId, Vec<(Ask, RunId)>)| {
            threads.spawn(move || {
                let is_remote = made.is_remote(&target);
                look(store, root, target, &runs, (is_remote, is_sync))
            })
        };
        let started: Vec<_> = made.newest_first().into_iter().map(start).collect();
        let ended = started.into_iter().map(|thread| thread.join());
        ended
            .map(|one| one.unwrap_or_else(|panic| resume_unwind(panic)))
            .collect()
    });
    let runs = computers.iter().flat_map(|computer| &computer.runs);
    let reasons = runs.filter_map(|run| run.reason.as_ref());
    Review {
        id: id.clone(),
        undo_first: in_the_way(store, id, reasons),
        computers,
        question: None,
        approval_code: None,
    }
}

fn look(
    store: &Store,
    root: &Path,
    target: TargetId,
    runs: &[(Ask, RunId)],
    (is_remote, is_sync): (bool, bool),
) -> Computer {
    let mut found = BTreeMap::new();
    let looked = match is_remote {
        true => there(store, &target, runs, &mut found),
        false => here(store, root, runs, &mut found),
    };
    let mut steps = Vec::new();
    let runs = runs.iter().map(|(ask, run)| {
        let plan = plan_of(store, run);
        let refused = |reason| (Outcome::Refused, reason);
        let (outcome, reason) = match (found.remove(run), &plan) {
            (Some(Ok(Seen::Planned)), Some(_)) => (Outcome::Planned, None),
            (Some(Ok(Seen::Refused(all))), Some(plan))
                if all.iter().all(|one| is_solved(&steps, plan, one)) =>
            {
                (Outcome::Planned, None)
            }
            (Some(Ok(Seen::Refused(all))), _) => refused(Refusal::together(&all)),
            (Some(Ok(Seen::NotStarted)), _) if !is_sync => {
                let message = format!("run {run} was not carried out, so there is nothing to undo");
                refused(Some(Error::new(ErrorCode::NothingToRollBack, message)))
            }
            (Some(Ok(Seen::NotStarted)), _) => (Outcome::NotStarted, None),
            (Some(Ok(Seen::Unchanged)), _) => (Outcome::Unchanged, None),
            (Some(Err(e)), _) => refused(Some(e)),
            (Some(Ok(Seen::Planned)), None) => {
                let message = format!("the plan of run {run} cannot be read any more");
                refused(Some(Error::new(ErrorCode::DamagedPlan, message)))
            }
            (None, _) => (Outcome::Unknown, None),
        };
        let plan = plan.filter(|_| outcome == Outcome::Planned);
        let changes = plan.as_ref().map(changes).unwrap_or_default();
        steps.extend(plan);
        Run {
            run: run.clone(),
            product: ask
                .product
                .clone()
                .expect("each question names its product"),
            skill: ask.skill.clone(),
            outcome,
            reason,
            changes,
        }
    });
    Computer {
        runs: runs.collect(),
        error: looked.err(),
        target,
    }
}

type Found = BTreeMap<RunId, Result<Seen, Error>>;

/// An error means that the runs without an answer were not looked at.
fn here(store: &Store, root: &Path, runs: &[(Ask, RunId)], found: &mut Found) -> Result<(), Error> {
    for (_, run) in runs {
        match patiently(store, || see(store, root, run)) {
            Err(e) if e.code == ErrorCode::UnsettledRun => return Err(e),
            seen => found.insert(run.clone(), seen),
        };
    }
    Ok(())
}

fn see(store: &Store, root: &Path, run: &RunId) -> Result<Seen, Error> {
    let state = store.read_run(run)?.map(|history| history.run().state);
    let (plan, _) = stored(store, run, Millis::MAX)?;
    if state.is_none() {
        // Taking it back needs this too.
        settled(store)?;
        let (_, report) = inspect(store, run)?;
        if let Some(e) = unreadable(&report) {
            return Err(e);
        }
        for (change, link) in plan.body.changes.iter().zip(&report.links) {
            // Also if that is nothing: a run that took it away can have lost its journal.
            let is_done = matches!(link.now, Some(Now::AsAfter | Now::Modified));
            // Without a record nobody can say that another run did it.
            let record = read_owner(store, &plan.body.folder.at(&change.name))?;
            if record.map_or(is_done, |record| record.run == *run) {
                let message = format!("the journal of run {run} is gone{ADVICE}");
                return Err(Error::new(ErrorCode::DamagedJournal, message));
            }
        }
        return Ok(Seen::NotStarted);
    }
    if left_nothing(&plan, state).is_some() {
        return Ok(Seen::Unchanged);
    }
    Ok(match decide(store, root, run)?.1 {
        Decision::Unchanged(_) => Seen::Unchanged,
        Decision::Refused(refusals) => Seen::Refused(refusals),
        Decision::Change(_) => Seen::Planned,
    })
}

/// The same on another computer.
fn there(
    store: &Store,
    target: &TargetId,
    runs: &[(Ask, RunId)],
    found: &mut Found,
) -> Result<(), Error> {
    let runs: Vec<_> = runs.iter().map(|(_, run)| (run, run.clone())).collect();
    let start = None::<fn(&&RunId, &RunId) -> Result<(), Error>>;
    let mut lost = None;
    let told = |run: &&RunId, (new, ended): Ended| {
        let seen = match ended {
            Err(e) if e.code == ErrorCode::OutcomeUnknown => {
                lost = Some(e);
                return;
            }
            Err(e) => Err(e),
            Ok(_) if new.is_some() => Ok(Seen::NotStarted),
            Ok(Finished::Not(answer)) => Ok(match answer.outcome {
                plan::Outcome::Planned(_) => Seen::Planned,
                plan::Outcome::Unchanged(_) => Seen::Unchanged,
                plan::Outcome::Refused(refusals) => Seen::Refused(refusals),
            }),
            Ok(Finished::Run(_)) => return,
        };
        found.insert((*run).clone(), seen);
    };
    let looked = remote::rollback_all(store, target, &runs, &BTreeSet::new(), start, told);
    // It takes nothing back either as long as another run there is not finished.
    if matches!(&looked, Err(e) if e.code == ErrorCode::UnsettledRun) {
        found.retain(|_, seen| !matches!(seen, Ok(Seen::NotStarted)));
    }
    looked?;
    lost.map_or(Ok(()), Err)
}

/// Whether what is in the way of undoing this run is gone when it is its turn. Each run is
/// looked at as everything is now, while those in `steps` are undone before it. A skill
/// that is needed by one of those is not needed any more then, and what it needs itself
/// can be back.
fn is_solved(steps: &[Plan], run: &Plan, refusal: &Refusal) -> bool {
    if refusal.reason.code != ErrorCode::StillRequired {
        return false;
    }
    let folder = &run.body.folder;
    let steps = steps.iter().map(|step| &step.body);
    let mut changes = steps
        .filter(|body| body.folder.path == folder.path)
        .flat_map(|body| body.changes.iter().map(move |change| (body, change)));
    changes.any(|(body, change)| {
        let side = |tree: &Option<Digest>| body.package(&change.name, tree.as_ref()?);
        let (now, then) = (side(&change.after), side(&change.before));
        let requires = |package: &Package| {
            let mut paths = package.requires.iter().map(|name| folder.at(&name.link()));
            paths.any(|path| path == refusal.path)
        };
        let is_by = |package: &Package| {
            *refusal == Refusal::still_required(refusal.path.clone(), &package.name)
        };
        let comes_back = then.is_some() && folder.at(&change.name) == refusal.path;
        comes_back || now.is_some_and(is_by) && !then.is_some_and(requires)
    })
}

/// What undoing this run changes. The run alone says that: Fleet refuses anything else.
fn changes(undone: &Plan) -> Vec<Change> {
    let body = &undone.body;
    let change = |change: &LinkChange| {
        let thing = |tree: &Option<Digest>| match (tree, &change.foreign, &change.kept) {
            (Some(tree), ..) => {
                let package = body.package(&change.name, tree);
                Thing::Release {
                    version: package.map_or_else(String::new, |p| p.version.clone()),
                    tree: tree.clone(),
                }
            }
            (None, Some(to), _) => Thing::Link { to: to.clone() },
            (None, None, Some(kept)) => {
                let run = kept.run.as_ref().unwrap_or(&undone.run);
                Thing::Kept {
                    r#in: kept_path(&body.releases, run, &change.name),
                }
            }
            (None, None, None) => Thing::Nothing,
        };
        Change {
            path: body.folder.at(&change.name),
            now: thing(&change.after),
            then: thing(&change.before),
        }
    };
    body.changes.iter().rev().map(change).collect()
}

impl Review {
    /// What the yes is for. Something that Fleet leaves alone is not in it, because that
    /// can change without a new question.
    pub fn planned(&self) -> Vec<(&TargetId, &Run)> {
        let runs = self
            .computers
            .iter()
            .flat_map(|c| c.runs.iter().map(|run| (&c.target, run)));
        runs.filter(|(_, run)| run.outcome.is_for_the_yes())
            .collect()
    }

    pub fn runs(&self, wanted: impl Fn(Outcome) -> bool) -> BTreeSet<RunId> {
        let runs = self.computers.iter().flat_map(|c| &c.runs);
        let runs = runs.filter(|run| wanted(run.outcome));
        runs.map(|run| run.run.clone()).collect()
    }

    /// Adds the runs that the yes was not for, so that it does not look as if all is done.
    pub fn add_left_out(&self, synced: &mut Synced) {
        for id in &self.undo_first {
            if !synced.undo_first.contains(id) {
                synced.undo_first.push(id.clone());
            }
        }
        for computer in &self.computers {
            let known = synced.computers.iter();
            let at = known.map(|c| &c.target).position(|t| *t == computer.target);
            let at = at.unwrap_or_else(|| {
                synced.computers.push(sync::Computer {
                    target: computer.target.clone(),
                    error: None,
                    skills: Vec::new(),
                    not_tried: 0,
                });
                synced.computers.len() - 1
            });
            let known = &mut synced.computers[at];
            known.error = known.error.take().or_else(|| computer.error.clone());
            for run in &computer.runs {
                let outcome = match run.outcome {
                    Outcome::Planned | Outcome::NotStarted => continue,
                    Outcome::Unknown => {
                        known.not_tried += 1;
                        continue;
                    }
                    Outcome::Unchanged => sync::Outcome::Unchanged,
                    Outcome::Refused => sync::Outcome::Refused,
                };
                known.skills.push(sync::Skill {
                    product: run.product.clone(),
                    skill: run.skill.clone(),
                    outcome,
                    run: None,
                    reason: run.reason.clone(),
                    taken_over: Vec::new(),
                    still_kept: Vec::new(),
                });
            }
        }
        synced.computers.sort_by(|a, b| a.target.cmp(&b.target));
    }
}
