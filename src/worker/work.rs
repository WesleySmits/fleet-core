//! What a paired controller can ask that changes something. All of it happens
//! while the pairing cannot be taken back, and nothing here waits for the
//! controller in the meantime.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use super::{Reply, not_paired, read_contents};
use crate::apply::{self, Applied, ready, stored};
use crate::contract;
use crate::error::{Error, ErrorCode};
use crate::hands::System;
use crate::inspect::{RunReport, inspect, report, untold};
use crate::measure::clock;
use crate::model::{
    Actor, Approval, Digest, Grant, Millis, Operation, Pairing, PairingId, Plan, Platform, RunId,
    StepState, Task, Wanted, Wish,
};
use crate::operate::{self, After, Found, Hands, Ready, Tell};
use crate::pair;
use crate::plan::{self, Ask, Outcome};
use crate::rollback;
use crate::store::Store;
use crate::version::platform;

/// The worker of one pairing.
pub(super) struct Work<'a> {
    pub root: &'a Path,
    pub pairing: &'a PairingId,
}

impl Work<'_> {
    pub fn propose(&self, ask: Ask, wanted: Wanted) -> Result<Reply, Error> {
        self.act(|_, pairing| {
            let this = Platform::ALL.into_iter().find(|p| p.name() == platform());
            let this = this.ok_or_else(|| {
                let message = format!("nothing can be installed on a {} computer", platform());
                Error::new(ErrorCode::WrongTarget, message)
            })?;
            let folders = pairing.folders(ask.product.as_ref(), &wanted.packages)?;
            let desired = wanted.accept(&ask.target, &ask.skill, ask.remove, this, folders)?;
            let answer = plan::propose(self.root, &desired, None, ask, clock)?;
            if let Outcome::Planned(plan) = &answer.outcome {
                pairing.check(&plan.body)?;
            }
            Ok(Reply::PlanAnswer(Box::new(answer)))
        })
    }

    /// The same as `fleet rollback` on this computer makes. The grant comes with a
    /// later request.
    pub fn propose_rollback(&self, run: &RunId) -> Result<Reply, Error> {
        self.act(|store, pairing| {
            allowed(store, pairing, run)?;
            let answer = rollback::propose(store, self.root, run, clock)?;
            Ok(Reply::PlanAnswer(Box::new(answer)))
        })
    }

    pub fn missing(&self, run: &RunId) -> Result<Reply, Error> {
        let missing = self.act(|store, pairing| missing(store, pairing, run))?;
        Ok(Reply::Missing(missing.into_keys().collect()))
    }

    /// Takes the contents that follow the request. Nothing says how large they are
    /// but the plan, and each one is complete in memory before it is stored.
    pub fn receive(
        &self,
        run: &RunId,
        list: Vec<Digest>,
        input: &mut impl Read,
    ) -> Result<Reply, Error> {
        let mut missing = self.act(|store, pairing| missing(store, pairing, run))?;
        let sizes = list.into_iter().map(|digest| {
            let size = missing.remove(&digest).ok_or_else(|| {
                let message = format!("run {run} does not need the object {digest} (any more)");
                Error::new(ErrorCode::NotPermitted, message)
            })?;
            Ok((digest, size))
        });
        for (digest, size) in sizes.collect::<Result<Vec<_>, Error>>()? {
            let contents = read_contents(input, size)?;
            self.act(|store, _| store.store_object(&digest, size, &contents[..]))?;
        }
        Ok(Reply::Stored)
    }

    pub fn apply(&self, run: &RunId, grant: &Grant) -> Result<Reply, Error> {
        self.act(|store, pairing| {
            let owner = allowed(store, pairing, run)?.body.owner;
            let actor = Actor::person(&owner)?;
            let applied = apply::apply(store, self.root, run, grant, &actor, clock)?;
            ended(run, applied, || report(store, run))
        })
    }

    pub fn reconcile(&self, run: &RunId) -> Result<Reply, Error> {
        self.act(|store, pairing| {
            allowed(store, pairing, run)?;
            let applied = apply::reconcile(store, self.root, run, clock)?;
            ended(run, applied, || inspect(store, run))
        })
    }

    /// Looking can take minutes too, so the pairing can be taken back in the meantime.
    pub fn propose_operation(
        &self,
        home: Option<&Path>,
        wish: &Wish,
        tell: &mut operate::Ask<'_>,
    ) -> Result<Reply, Error> {
        let may = || self.act(|_, pairing| pairing.allows(wish.change()));
        may()?;
        let store = Store::open_existing(self.root)?.ok_or_else(not_paired)?;
        let hands = System::new(home, self.root);
        let proposal = operate::propose(&store, &hands, wish, &clock, tell)?;
        may()?;
        Ok(Reply::Proposed(Box::new(proposal)))
    }

    /// An operation can take minutes, so the pairing can be taken back in the
    /// meantime. Then no other step begins.
    pub fn operate(
        &self,
        home: Option<&Path>,
        approval: &Approval,
        tell: &mut Tell<'_>,
    ) -> Result<Reply, Error> {
        self.act(|store, pairing| {
            let operation = operate::find(store, &approval.run)?;
            operation.map_or(Ok(()), |operation| allows_all(pairing, &operation))
        })?;
        let store = Store::open_existing(self.root)?.ok_or_else(not_paired)?;
        let hands = WhilePaired {
            work: self,
            hands: System::new(home, self.root),
        };
        let report = operate::carry_out(&store, &hands, approval, &clock, tell)?;
        let run = &approval.run;
        let paired = pair::find(self.root, self.pairing);
        if let Err(e) = paired.and_then(|pairing| pairing.ok_or_else(not_paired)) {
            let steps = report.course.iter().flat_map(|course| &course.steps);
            let mut states = steps.map(|step| step.state);
            let not_begun = |state| matches!(state, StepState::Waiting | StepState::Blocked);
            return Err(match states.all(not_begun) {
                true => e,
                false => operate::untold(run, &e),
            });
        }
        let reply = Reply::Operation(Box::new(report));
        contract::encode(&reply).map_err(|e| operate::untold(run, &e))?;
        Ok(reply)
    }

    pub fn settle_operation(&self, home: Option<&Path>, run: &RunId) -> Result<Reply, Error> {
        self.act(|store, pairing| {
            let known = operate::report(store, run)?;
            // That takes it back. After it began, this only looks.
            if known.course.is_none() {
                allows_all(pairing, &known.operation)?;
            }
            let report = operate::settle(store, &System::new(home, self.root), run, &clock)?;
            let reply = Reply::Operation(Box::new(report));
            contract::encode(&reply).map_err(|e| operate::untold(run, &e))?;
            Ok(reply)
        })
    }

    fn act<T>(&self, work: impl FnOnce(&Store, &Pairing) -> Result<T, Error>) -> Result<T, Error> {
        pair::act(self.root, self.pairing, work)?.ok_or_else(not_paired)
    }
}

/// Looks up the pairing again before each step.
struct WhilePaired<'a> {
    work: &'a Work<'a>,
    hands: System<'a>,
}

impl WhilePaired<'_> {
    fn is_paired(&self) -> Result<(), Error> {
        let pairing = pair::find(self.work.root, self.work.pairing)?;
        pairing.map(drop).ok_or_else(not_paired)
    }
}

impl Hands for WhilePaired<'_> {
    fn find(&self, wish: &Wish, tell: &mut operate::Ask<'_>) -> Result<Found, Error> {
        self.hands.find(wish, tell)
    }

    fn check(&self, run: &RunId, task: &Task, tell: &mut Tell<'_>) -> Result<Ready, Error> {
        self.is_paired()?;
        let ready = self.hands.check(run, task, tell)?;
        // That can take seconds if Docker is slow.
        self.is_paired()?;
        Ok(ready)
    }

    fn carry_out(
        &self,
        run: &RunId,
        task: &Task,
        tell: &mut Tell<'_>,
    ) -> Result<Option<String>, Error> {
        // Fleet wrote down that this begins, and a disk can be slow too.
        self.is_paired()?;
        self.hands.carry_out(run, task, tell)
    }

    fn is_done(&self, run: &RunId, task: &Task, ended_well: bool) -> Result<After, Error> {
        self.hands.is_done(run, task, ended_well)
    }
}

fn allows_all(pairing: &Pairing, operation: &Operation) -> Result<(), Error> {
    let mut changes = operation.body.steps.iter().map(Task::change);
    changes.try_for_each(|change| pairing.allows(change))
}

/// The plan of a run that this controller may do something about.
fn allowed(store: &Store, pairing: &Pairing, run: &RunId) -> Result<Plan, Error> {
    let (plan, _) = stored(store, run, Millis::MAX)?;
    pairing.check(&plan.body)?;
    Ok(plan)
}

/// What has to be sent before the run can be carried out, with the sizes. Nothing
/// for a run that was finished before.
fn missing(store: &Store, pairing: &Pairing, run: &RunId) -> Result<BTreeMap<Digest, u64>, Error> {
    allowed(store, pairing, run)?;
    let Some((plan, _)) = ready(store, run, clock())? else {
        return Ok(BTreeMap::new());
    };
    let mut missing = BTreeMap::new();
    for package in plan.body.arriving() {
        let digests = store.missing_for(package)?;
        let files = package.files.iter();
        let files = files.filter(|file| digests.contains(&file.sha256));
        missing.extend(files.map(|file| (file.sha256.clone(), file.size)));
    }
    Ok(missing)
}

/// From here on, an answer that cannot be given is not a run that failed.
fn ended(
    run: &RunId,
    applied: Applied,
    tell: impl FnOnce() -> Result<(Plan, RunReport), Error>,
) -> Result<Reply, Error> {
    let reply = tell().and_then(|(_, report)| {
        let report = Box::new(report);
        let reply = Reply::Ended { applied, report };
        contract::encode(&reply).map(|_| reply)
    });
    reply.map_err(|e| match applied {
        Applied::Now => untold(run, &e),
        Applied::Before => e,
    })
}
