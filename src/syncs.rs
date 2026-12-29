//! The earlier syncs of this computer as a controller, from what it wrote down before each
//! run. It asks nobody, so it says what was started and not how that ended.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::apply::stored;
use crate::contract::{Message, Room, Version};
use crate::error::{Error, ErrorCode};
use crate::model::{Millis, PackageName, Plan, PlanAction, ProductId, RunId, RunState, TargetId};
use crate::plan::{read_identity, read_plan};
use crate::remote::{self, Done};
use crate::store::Store;
use crate::sync::{Made, Outcome, made};

/// How many are told, the newest first.
const MOST: usize = 50;

/// The answer to `fleet syncs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Syncs {
    pub now_ms: Millis,
    /// The newest first.
    pub syncs: Vec<Sync>,
    /// How many older ones there are.
    pub omitted: usize,
}

impl Message for Syncs {
    const SCHEMA: &'static str = "fleet.syncs";
    /// 1.1 added `undo` to a run.
    const VERSION: Version = Version { major: 1, minor: 1 };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sync {
    /// What `fleet rollback` needs.
    pub id: RunId,
    /// When it began. `None` if nobody can tell any more.
    pub at_ms: Option<Millis>,
    /// The later one that was started to undo this. Each of the `runs` says what became
    /// of that.
    pub undone_by: Option<RunId>,
    pub runs: Vec<Started>,
    /// Why what is stored about it cannot be used or shown.
    pub error: Option<Error>,
}

/// One run that was about to start. `fleet inspect` says how it ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Started {
    pub run: RunId,
    pub target: TargetId,
    pub product: ProductId,
    pub skill: PackageName,
    /// `None` if its plan is gone.
    pub did: Option<Did>,
    /// Left out if nobody here began to undo it, or if that was undone again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<Undo>,
}

/// What became of undoing one run, as far as this computer knows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Undo {
    /// The run that did it, or tried to. If undoing that one is `Unknown` or a `Conflict`,
    /// it is the run of that.
    pub run: RunId,
    /// The undo that it was a part of. `None` if somebody undid only this run.
    pub sync: Option<RunId>,
    /// `Changed` if the run was undone.
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Did {
    Place,
    Remove,
    Undo,
}

impl Did {
    pub fn word(self) -> &'static str {
        match self {
            Self::Place => "place",
            Self::Remove => "remove",
            Self::Undo => "undo",
        }
    }
}

pub fn syncs(store: &Store, now_ms: Millis) -> Result<Syncs, Error> {
    let names = store.list("syncs")?;
    let ids = names.iter().filter_map(|name| name.strip_suffix(".json"));
    // Only the time of each, because there can be many with many runs.
    let mut all = Vec::new();
    for id in ids.filter_map(|id| id.parse::<RunId>().ok()) {
        let made = match made(store, &id) {
            // It ended just now without a change.
            Ok(None) => continue,
            Ok(Some(made)) => Ok(made),
            Err(e) => Err(e),
        };
        // An earlier Fleet did not write this down. The clock of another computer can be wrong.
        let first = |made: &Made| Some(plan_of(store, &made.runs().first()?.1)?.created_at_ms);
        let known = made.as_ref().ok();
        let at_ms = known.and_then(|made| made.at_ms().or_else(|| first(made)));
        all.push((at_ms, id, made));
    }
    all.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));

    let undos = Undos::find(store)?;
    let mut parts = BTreeMap::new();
    for (_, id, made) in &all {
        let runs = made.iter().flat_map(Made::runs);
        parts.extend(runs.map(|(_, run)| (run.clone(), id.clone())));
    }
    let count = all.len();
    let mut syncs = Vec::new();
    // Which sync undid a run, the newest first.
    let mut undone = BTreeMap::<RunId, (usize, RunId)>::new();
    let mut room = Room::default();
    for (number, (at_ms, id, made)) in all.into_iter().take(MOST).enumerate() {
        let (made, error) = match made {
            Ok(made) => (made, None),
            Err(e) => (Made::default(), Some(e)),
        };
        let mut undoes = Vec::new();
        let started = made.runs().iter().map(|(ask, run)| {
            let did = plan_of(store, run).map(|plan| match plan.body.action {
                PlanAction::Install => Did::Place,
                PlanAction::Remove => Did::Remove,
                PlanAction::Rollback { reverses } => {
                    undoes.push(reverses);
                    Did::Undo
                }
            });
            Started {
                run: run.clone(),
                target: ask.target.clone(),
                product: ask.product.clone().expect("a sync names each product"),
                skill: ask.skill.clone(),
                did,
                undo: undos.last(run).map(|(run, outcome)| Undo {
                    run: run.clone(),
                    sync: parts.get(run).cloned(),
                    outcome,
                }),
            }
        });
        let mut one = Sync {
            id: id.clone(),
            at_ms,
            undone_by: None,
            runs: started.collect(),
            error,
        };
        if room.fit(&mut vec![&one])? > 0 {
            if !syncs.is_empty() {
                break;
            }
            let message = format!("its {} runs are too many to show", one.runs.len());
            one.error = Some(Error::new(ErrorCode::MessageTooLarge, message));
            one.runs.clear();
        }
        for run in undoes {
            undone.entry(run).or_insert_with(|| (number, id.clone()));
        }
        syncs.push((one, made));
    }
    let named = |(mut one, made): (Sync, Made)| {
        // Two undos can each have done a part.
        let by = made.runs().iter().filter_map(|(_, run)| undone.get(run));
        one.undone_by = by.min().map(|(_, id)| id.clone());
        one
    };
    let syncs: Vec<_> = syncs.into_iter().map(named).collect();
    Ok(Syncs {
        now_ms,
        omitted: count - syncs.len(),
        syncs,
    })
}

/// The plan of a run here or on another computer, as it is stored here.
pub(crate) fn plan_of(store: &Store, run: &RunId) -> Option<Plan> {
    let sent = remote::sent(store, run).ok().flatten();
    let here = || match stored(store, run, Millis::MAX) {
        Ok((plan, _)) => Some(plan),
        // The plan still says what the run was for.
        Err(_) if store.read_run(run).is_err() => {
            let identity = read_identity(store).ok()??;
            read_plan(store, run, &identity, Millis::MAX).ok()?
        }
        Err(_) => None,
    };
    sent.map(|sent| sent.plan).or_else(here)
}

/// Every undo that began here, by the run that it undoes.
pub struct Undos(BTreeMap<RunId, Vec<Begun>>);

struct Begun {
    run: RunId,
    at_ms: Millis,
    outcome: Outcome,
}

impl Undos {
    /// Looks at every plan that is stored here. One that cannot be used is left out:
    /// nobody can tell what it was for.
    pub fn find(store: &Store) -> Result<Self, Error> {
        // Read only if it is needed.
        let mut announced = None;
        let mut undos = BTreeMap::<_, Vec<_>>::new();
        for (folder, is_remote) in [("sent", true), ("plans", false)] {
            for name in store.list(folder)? {
                let run = name.strip_suffix(".json").and_then(|run| run.parse().ok());
                let bytes = store.read(&format!("{folder}/{name}"));
                let (Some(run), Ok(Some(bytes))) = (run, bytes) else {
                    continue;
                };
                // There can be thousands, and checking one takes longer than reading it.
                if !String::from_utf8_lossy(&bytes).contains("\"reverses\"") {
                    continue;
                }
                let Some(plan) = plan_of(store, &run) else {
                    continue;
                };
                let PlanAction::Rollback { reverses } = &plan.body.action else {
                    continue;
                };
                let state = match is_remote {
                    true => Done::heard(store, &plan),
                    false => match store.read_run(&run) {
                        // Only a plan, such as one that somebody else looked with. If a sync
                        // was about to start it, it can have lost its journal.
                        Ok(None) => {
                            if !announced
                                .get_or_insert_with(|| all_runs(store))
                                .contains(&run)
                            {
                                continue;
                            }
                            None
                        }
                        history => history.ok().flatten().map(|history| history.run().state),
                    },
                };
                undos.entry(reverses.clone()).or_default().push(Begun {
                    run,
                    at_ms: plan.created_at_ms,
                    outcome: outcome(state),
                });
            }
        }
        for begun in undos.values_mut() {
            begun.sort_by(|a, b| (a.at_ms, &a.run).cmp(&(b.at_ms, &b.run)));
        }
        Ok(Self(undos))
    }

    /// All that began to undo this run, whatever became of them.
    pub fn of(&self, run: &RunId) -> Vec<&RunId> {
        let begun = self.0.get(run).into_iter().flatten();
        begun.map(|begun| &begun.run).collect()
    }

    /// The one that says how it is now. Only one can have worked, because after that there
    /// is nothing to undo until somebody undoes that one.
    fn last<'a>(&'a self, run: &'a RunId) -> Option<(&'a RunId, Outcome)> {
        self.after(run, &mut BTreeSet::new())
    }

    /// `passed` is there for damaged files: only those can say that a run undid itself.
    fn after<'a>(
        &'a self,
        run: &'a RunId,
        passed: &mut BTreeSet<&'a RunId>,
    ) -> Option<(&'a RunId, Outcome)> {
        if !passed.insert(run) {
            return None;
        }
        let mut counting = Vec::new();
        for begun in self.0.get(run)? {
            match self.after(&begun.run, passed) {
                // The run was in place before that undo and is again, so nothing earlier
                // counts either. One that worked and still counts came later, whatever a
                // clock that was set back says.
                Some((_, Outcome::Changed)) => {
                    counting.retain(|(_, outcome)| *outcome == Outcome::Changed);
                }
                // Then this is the one that somebody has to look at.
                Some(open @ (_, Outcome::Unknown | Outcome::Conflict)) => counting.push(open),
                _ => counting.push((&begun.run, begun.outcome)),
            }
        }
        counting
            .into_iter()
            .max_by_key(|(_, outcome)| match outcome {
                Outcome::Changed => 3,
                Outcome::Unknown => 2,
                Outcome::Conflict => 1,
                _ => 0,
            })
    }
}

/// Every run that a sync here was about to start.
fn all_runs(store: &Store) -> BTreeSet<RunId> {
    let names = store.list("syncs").unwrap_or_default();
    let ids = names.iter().filter_map(|name| name.strip_suffix(".json"));
    let ids = ids.filter_map(|id| id.parse().ok());
    let made = ids.filter_map(|id| made(store, &id).ok()?);
    made.flat_map(|made| {
        made.runs()
            .iter()
            .map(|(_, run)| run.clone())
            .collect::<Vec<_>>()
    })
    .collect()
}

fn outcome(state: Option<RunState>) -> Outcome {
    match state {
        Some(RunState::Committed) => Outcome::Changed,
        Some(RunState::Conflict) => Outcome::Conflict,
        Some(state) if state.is_final() => Outcome::Refused,
        _ => Outcome::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> RunId {
        name.repeat(32).parse().unwrap()
    }

    /// Each of these undid another run, in this order.
    fn undos(begun: &[(&str, &str, Outcome)]) -> Undos {
        let mut undos = BTreeMap::<_, Vec<_>>::new();
        for (at_ms, (run, undone, outcome)) in begun.iter().enumerate() {
            undos.entry(id(undone)).or_default().push(Begun {
                run: id(run),
                at_ms: at_ms as Millis,
                outcome: *outcome,
            });
        }
        Undos(undos)
    }

    #[test]
    fn the_undo_that_decides_is_named() {
        use Outcome::{Changed, Conflict, Refused, Unknown};
        for (begun, expected) in [
            (&[("b", "a", Changed)][..], Some(("b", Changed))),
            // What nobody knows is said, also next to what went wrong before or later.
            (
                &[("b", "a", Conflict), ("c", "a", Unknown)],
                Some(("c", Unknown)),
            ),
            (
                &[("b", "a", Unknown), ("c", "a", Conflict)],
                Some(("b", Unknown)),
            ),
            (
                &[("b", "a", Unknown), ("c", "a", Changed)],
                Some(("c", Changed)),
            ),
            // The undo of an undo.
            (&[("b", "a", Changed), ("c", "b", Changed)], None),
            (
                &[("b", "a", Changed), ("c", "b", Refused)],
                Some(("b", Changed)),
            ),
            (
                &[("b", "a", Changed), ("c", "b", Unknown)],
                Some(("c", Unknown)),
            ),
            (
                &[("b", "a", Changed), ("c", "b", Conflict)],
                Some(("c", Conflict)),
            ),
            // The answer about `b` was lost, but only a run that worked can be undone.
            (&[("b", "a", Unknown), ("c", "b", Changed)], None),
            // What came before an undo that worked says nothing any more.
            (
                &[
                    ("b", "a", Refused),
                    ("c", "a", Changed),
                    ("d", "c", Changed),
                ],
                None,
            ),
            (
                &[
                    ("b", "a", Changed),
                    ("c", "b", Changed),
                    ("d", "a", Refused),
                ],
                Some(("d", Refused)),
            ),
            // The clock was set back before `d`.
            (
                &[
                    ("d", "a", Changed),
                    ("b", "a", Changed),
                    ("c", "b", Changed),
                ],
                Some(("d", Changed)),
            ),
        ] {
            let undos = undos(begun);
            let run = id("a");
            let found = undos
                .last(&run)
                .map(|(run, outcome)| (run.clone(), outcome));
            let expected = expected.map(|(run, outcome)| (id(run), outcome));
            assert_eq!(found, expected, "{begun:?}");
        }
        // Only damaged files can say this. It has to end.
        undos(&[("b", "a", Changed), ("a", "b", Changed)]).last(&id("a"));
    }
}
