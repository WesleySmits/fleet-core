//! The earlier syncs of this computer as a controller, from what it wrote down before each
//! run. It asks nobody, so it says what was started and not how that ended.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::apply::stored;
use crate::contract::{Message, Room};
use crate::error::{Error, ErrorCode};
use crate::model::{Millis, PackageName, Plan, PlanAction, ProductId, RunId, TargetId};
use crate::remote;
use crate::store::Store;
use crate::sync::{Made, made};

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
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sync {
    /// What `fleet rollback` needs.
    pub id: RunId,
    /// When it began. `None` if nobody can tell any more.
    pub at_ms: Option<Millis>,
    /// The later one that was started to undo this.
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
        let first = |made: &Made| Some(plan(store, &made.runs().first()?.1)?.created_at_ms);
        let known = made.as_ref().ok();
        let at_ms = known.and_then(|made| made.at_ms().or_else(|| first(made)));
        all.push((at_ms, id, made));
    }
    all.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));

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
            let did = plan(store, run).map(|plan| match plan.body.action {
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
fn plan(store: &Store, run: &RunId) -> Option<Plan> {
    let sent = remote::sent(store, run).ok().flatten();
    let here = || stored(store, run, Millis::MAX).ok().map(|(plan, _)| plan);
    sent.map(|sent| sent.plan).or_else(here)
}
