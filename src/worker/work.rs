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
use crate::inspect::{RunReport, inspect, report, untold};
use crate::measure::clock;
use crate::model::{
    Actor, Digest, Grant, Millis, Pairing, PairingId, Plan, Platform, RunId, Wanted,
};
use crate::pair;
use crate::plan::{self, Ask, Outcome, keep};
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
            let desired = wanted.accept(&ask.target, &ask.skill, this, pairing.products.clone())?;
            let answer = plan::propose(self.root, &desired, None, ask, clock)?;
            if let Outcome::Planned(plan) = &answer.outcome {
                pairing.check(&plan.body)?;
            }
            Ok(Reply::PlanAnswer(Box::new(answer)))
        })
    }

    /// The same as `fleet rollback` asks for on this computer, but stored at once:
    /// the approval comes with a later request.
    pub fn propose_rollback(&self, run: &RunId) -> Result<Reply, Error> {
        self.act(|store, pairing| {
            allowed(store, pairing, run)?;
            let answer = rollback::propose(store, self.root, run, clock)?;
            if let Outcome::Planned(plan) = &answer.outcome {
                keep(store, plan)?;
            }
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

    fn act<T>(&self, work: impl FnOnce(&Store, &Pairing) -> Result<T, Error>) -> Result<T, Error> {
        pair::act(self.root, self.pairing, work)?.ok_or_else(not_paired)
    }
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
