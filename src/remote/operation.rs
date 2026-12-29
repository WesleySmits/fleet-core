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
use crate::measure::clock;
use crate::model::{
    Approval, Desired, Millis, Operation, OperationReport, Outcome, Proposal, RunId, SentAnswer,
    SentOperation, Target, TargetId, Wish,
};
use crate::operate::{Answered, load, runs, untold};
use crate::store::{ADVICE, Store};

const SENT: &str = "operations/sent";

fn path(run: &RunId) -> String {
    format!("{SENT}/{run}.json")
}

fn answer_path(run: &RunId) -> String {
    format!("operations/answers/{run}.json")
}

/// All operations that this computer ever sent to another one.
pub(crate) fn sent_operations(store: &Store) -> Result<Vec<RunId>, Error> {
    runs(store, SENT)
}

/// What was heard about it. `None` if a Fleet sent it that did not write this down.
pub(crate) fn answer(store: &Store, run: &RunId) -> Result<Option<SentAnswer>, Error> {
    let answer: Option<SentAnswer> = load(store, &answer_path(run))?;
    match answer {
        Some(answer) if answer.run != *run => {
            let e = Error::new(ErrorCode::DamagedJournal, "it is about another one");
            Err(store.name_file(&answer_path(run), e))
        }
        answer => Ok(answer),
    }
}

/// Writes down that it is known how it ended. If that fails, somebody has to ask once more,
/// and gets the same answer.
fn heard(store: &Store, sent: &SentOperation, outcome: Outcome) {
    let run = &sent.operation.run;
    let before = answer(store, run).ok().flatten();
    let answer = SentAnswer {
        run: run.clone(),
        target: sent.target.id.clone(),
        sent_at_ms: before.and_then(|before| before.sent_at_ms),
        outcome: Some(outcome),
    };
    let _ = encode(&answer).and_then(|bytes| store.replace(&answer_path(run), &bytes));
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
    approve: impl FnOnce(&Proposal, &Target, &dyn Fn() -> Millis) -> Result<Option<Approval>, Error>,
    mut told: impl FnMut(Progress),
) -> Result<Answered, Error> {
    let route = route(desired, id)?;
    let store = Store::open_existing(root)?.ok_or_else(|| unknown(id))?;
    let (paired, _) = known(&store, desired, id)?;
    with(&store, route, &paired, limit, None, |talk| {
        let connection = talk.connection;
        // It gets that time again each time that it says how far it is.
        let mut progress = |progress| {
            connection.more_time();
            told(progress);
        };
        connection.more_time();
        let proposal = talk.client.propose_operation(wish, &mut progress)?;
        check(talk, wish, &proposal)?;
        let approval = approve(&proposal, &talk.there.target, &|| talk.now())?;
        let (Some(operation), Some(approval)) = (&proposal.operation, approval) else {
            return Ok(Answered::Proposal(proposal));
        };
        let sent = SentOperation {
            route: talk.route.clone(),
            target: talk.there.target.clone(),
            operation: operation.clone(),
        };
        let waiting = SentAnswer {
            run: operation.run.clone(),
            target: sent.target.id.clone(),
            sent_at_ms: Some(clock()),
            outcome: None,
        };
        // In this order there is never one that looks as if an earlier Fleet sent it.
        talk.store
            .create(&answer_path(&operation.run), &encode(&waiting)?)?;
        // From here on this computer can ask about it, whatever happens.
        talk.store.create(&path(&operation.run), &encode(&sent)?)?;
        connection.more_time();
        let report = talk.client.operate(&approval, &mut progress);
        let report = report.and_then(|report| ended(operation, report));
        match &report {
            Ok(report) => heard(talk.store, &sent, report.outcome),
            Err(e) if e.code == ErrorCode::OutcomeUnknown => {}
            // After any other error it did not begin, and nobody has that approval any more.
            Err(_) => heard(talk.store, &sent, Outcome::NotStarted),
        }
        report.map(Answered::Report)
    })
}

/// What somebody approves has to be what was asked for, and one that ends has to be
/// new here.
fn check(talk: &Talk<'_>, wish: &Wish, proposal: &Proposal) -> Result<(), Error> {
    wish.check(proposal)?;
    let Some(operation) = &proposal.operation else {
        return Ok(());
    };
    operation.check()?;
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

/// Finds out there how it ended, or takes it back if it did not begin. `UnknownRun` means
/// that nothing of it is left there, so it cannot begin any more.
pub fn settle_operation(
    store: &Store,
    sent: &SentOperation,
    limit: Duration,
) -> Result<OperationReport, Error> {
    about(store, sent, limit, |talk| {
        let run = &sent.operation.run;
        let report = talk.client.settle_operation(run).map_err(|e| {
            if e.code != ErrorCode::UnknownRun {
                return e;
            }
            let target = &sent.target.id;
            // Without this nobody may say that it did not begin.
            if !talk.client.tells_what_began() {
                let message = format!(
                    "{e}. The Fleet on {target} is too old to tell whether it began. Update it, \
                     and give this command again"
                );
                return Error::new(ErrorCode::UnknownRun, message);
            }
            heard(store, sent, Outcome::NotStarted);
            let message = format!(
                "{target} knows no operation {run} any more, so it cannot begin any more. It did \
                 not begin before either, unless somebody moved its files away there"
            );
            Error::new(ErrorCode::UnknownRun, message)
        })?;
        let report = ended(&sent.operation, report)?;
        heard(store, sent, report.outcome);
        Ok(report)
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
