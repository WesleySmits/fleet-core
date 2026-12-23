//! An [operation](crate::operate) on another computer. That one looks up what is
//! asked for, makes the plan and carries it out. This one checks that the answer is
//! about what was asked, and keeps it so that it can ask later how it ended.

use std::path::Path;
use std::time::Duration;

use super::run::{Talk, with};
use super::{known, paired, route, unknown};
use crate::contract::{decode, encode};
use crate::error::{Error, ErrorCode};
use crate::look::Progress;
use crate::model::{
    Approval, Desired, Millis, Operation, OperationReport, Proposal, RunId, SentOperation,
    TargetId, Wish,
};
use crate::operate::{Answered, untold};
use crate::store::{ADVICE, Store};

fn path(run: &RunId) -> String {
    format!("operations/sent/{run}.json")
}

/// The operation with this ID, if it is about another computer.
pub fn sent_operation(store: &Store, run: &RunId) -> Result<Option<SentOperation>, Error> {
    let Some(bytes) = store.read(&path(run))? else {
        return Ok(None);
    };
    let sent = decode(&bytes).and_then(|sent: SentOperation| {
        sent.operation.check()?;
        match sent.operation.run == *run {
            true => Ok(Some(sent)),
            false => Err(Error::new(
                ErrorCode::DamagedPlan,
                "it is about another one",
            )),
        }
    });
    sent.map_err(|e| {
        let message = format!("cannot use {}: {e}{ADVICE}", store.at(&path(run)));
        Error::new(ErrorCode::DamagedPlan, message)
    })
}

/// Lets this computer plan what is wished for, and carry it out if `approve` gives an
/// approval. That gets the clock of the other computer, because that one judges how
/// long the approval lasts.
pub fn operate(
    root: &Path,
    desired: &Desired,
    id: &TargetId,
    wish: &Wish,
    limit: Duration,
    approve: impl FnOnce(&Proposal, &dyn Fn() -> Millis) -> Result<Option<Approval>, Error>,
    mut heard: impl FnMut(Progress),
) -> Result<Answered, Error> {
    let route = route(desired, id)?;
    let store = Store::open_existing(root)?.ok_or_else(|| unknown(id))?;
    let (paired, _) = known(&store, desired, id)?;
    with(&store, route, &paired, limit, None, |talk| {
        talk.connection.more_time();
        let proposal = talk.client.propose_operation(wish)?;
        check(talk, wish, &proposal)?;
        let approval = approve(&proposal, &|| talk.now())?;
        let (Some(operation), Some(approval)) = (&proposal.operation, approval) else {
            return Ok(Answered::Proposal(proposal));
        };
        let sent = SentOperation {
            route: talk.route.clone(),
            target: talk.there.target.clone(),
            operation: operation.clone(),
        };
        // From here on this computer can ask about it, whatever happens.
        talk.store.create(&path(&operation.run), &encode(&sent)?)?;
        let connection = talk.connection;
        connection.more_time();
        let report = talk.client.operate(&approval, |progress| {
            connection.more_time();
            heard(progress);
        })?;
        ended(operation, report).map(Answered::Report)
    })
}

/// What somebody approves has to be what was asked for, and one that ends has to be
/// new here.
fn check(talk: &Talk<'_>, wish: &Wish, proposal: &Proposal) -> Result<(), Error> {
    let refuse = |message: &str| Err(Error::new(ErrorCode::InvalidMessage, message));
    let Some(operation) = &proposal.operation else {
        return match proposal.refused.is_empty() {
            true => refuse("the computer there says nothing about what it was asked"),
            false => Ok(()),
        };
    };
    operation.check()?;
    if !operation.body.steps.iter().all(|task| wish.covers(task)) {
        return refuse("the computer there plans something else than it was asked");
    }
    talk.is_new(&operation.run)
}

/// The outcome, if it really is the one of this operation.
fn ended(operation: &Operation, report: OperationReport) -> Result<OperationReport, Error> {
    let checked = report.check(operation).and_then(|()| match &report.course {
        Some(course) if course.ended_at_ms.is_some() => Ok(()),
        _ => {
            let message = "the computer there says that it did this, and that it did not end";
            Err(Error::new(ErrorCode::InvalidMessage, message))
        }
    });
    checked.map_err(|e| untold(&operation.run, &e))?;
    Ok(report)
}

/// What is written down there about it.
pub fn inspect_operation(
    store: &Store,
    sent: &SentOperation,
    limit: Duration,
) -> Result<OperationReport, Error> {
    about(store, sent, limit, |talk| {
        let report = talk.client.inspect_operation(&sent.operation.run)?;
        report.check(&sent.operation)?;
        Ok(report)
    })
}

/// Finds out there how it ended, or takes it back if it did not begin.
pub fn settle_operation(
    store: &Store,
    sent: &SentOperation,
    limit: Duration,
) -> Result<OperationReport, Error> {
    about(store, sent, limit, |talk| {
        let report = talk.client.settle_operation(&sent.operation.run)?;
        ended(&sent.operation, report)
    })
}

fn about<T>(
    store: &Store,
    sent: &SentOperation,
    limit: Duration,
    work: impl FnOnce(&mut Talk) -> Result<T, Error>,
) -> Result<T, Error> {
    let run = &sent.operation.run;
    let (paired, _) = paired(store, &sent.target.id)?;
    if paired.enrolment.target != sent.target {
        let message = format!(
            "{} is another installation of Fleet now than the one that operation {run} is about",
            sent.target.id
        );
        return Err(Error::new(ErrorCode::WrongTarget, message));
    }
    with(store, &sent.route, &paired, limit, Some(run), |talk| {
        talk.connection.more_time();
        work(talk)
    })
}
