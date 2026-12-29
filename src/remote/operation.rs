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

/// Writes down how it ended. If that does not work, somebody has to ask once more, and gets
/// the same answer.
fn heard(store: &Store, sent: &SentOperation, outcome: Outcome, is_withdrawn: bool) {
    let run = &sent.operation.run;
    // Two commands can hear about the same one.
    let Ok(_lock) = store.lock("operation-answers") else {
        return;
    };
    let before = answer(store, run).ok().flatten();
    let known = before.as_ref().and_then(|before| before.outcome);
    if is_withdrawn && known.is_some_and(began) {
        return;
    }
    match (known, outcome) {
        // Nothing takes that back.
        (Some(Outcome::Done), _) => return,
        // An answer that was on its way for longer knows less.
        (Some(_), Outcome::Unknown | Outcome::NotStarted) => return,
        _ => {}
    }
    let answer = SentAnswer {
        run: run.clone(),
        target: sent.target.id.clone(),
        sent_at_ms: before.and_then(|before| before.sent_at_ms),
        outcome: Some(outcome),
    };
    let _ = encode(&answer).and_then(|bytes| store.replace(&answer_path(run), &bytes));
}

/// Whether an operation with this outcome did something, or can have done that.
fn began(outcome: Outcome) -> bool {
    match outcome {
        Outcome::Unfinished | Outcome::Unknown | Outcome::Partly | Outcome::Done => true,
        Outcome::NotStarted | Outcome::NotDone => false,
    }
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
        let outcome = match &report {
            Ok(report) => Some(report.outcome),
            Err(e) if e.code == ErrorCode::OutcomeUnknown => None,
            // After any other error it did not begin, and nobody has that approval any more.
            Err(_) => Some(Outcome::NotStarted),
        };
        if let Some(outcome) = outcome {
            heard(talk.store, &sent, outcome, false);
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

/// Finds out there how it ended, or takes it back if it did not begin.
pub fn settle_operation(
    store: &Store,
    sent: &SentOperation,
    limit: Duration,
) -> Result<OperationReport, Error> {
    about(store, sent, limit, |talk| {
        let report = talk.client.settle_operation(&sent.operation.run);
        let report = report.map_err(|e| match e.code {
            ErrorCode::UnknownRun => gone(store, sent, e),
            _ => e,
        })?;
        let report = ended(&sent.operation, report)?;
        let course = report.course.as_ref();
        let is_withdrawn = course.is_some_and(|course| course.approval.is_none());
        heard(store, sent, report.outcome, is_withdrawn);
        let known = answer(store, &sent.operation.run).ok().flatten();
        let known = known.and_then(|known| known.outcome);
        if is_withdrawn && known.is_some_and(began) {
            return Err(forgotten(sent));
        }
        Ok(report)
    })
}

/// It says there that it never began, because its journal is gone. Here it is known that it did.
fn forgotten(sent: &SentOperation) -> Error {
    let message = format!(
        "operation {} began on {}, but its journal is gone there, so nobody can tell any more \
         what it did. Look there yourself",
        sent.operation.run, sent.target.id
    );
    Error::new(ErrorCode::OutcomeUnknown, message)
}

/// Nothing of it is left there. A plan that nobody carried out is removed after a while, but
/// somebody can also have moved the files of one that did begin.
fn gone(store: &Store, sent: &SentOperation, e: Error) -> Error {
    let run = &sent.operation.run;
    let known = answer(store, run).ok().flatten();
    let known = known.and_then(|known| known.outcome);
    if known.is_some_and(|known| known != Outcome::Unknown) {
        return e;
    }
    let message = format!(
        "nothing of operation {run} is left on {}, so nobody can tell whether it began. It cannot \
         begin any more. Look there yourself. It stays in the list of 'fleet operations' until \
         you move {} away",
        sent.target.id,
        store.at(&path(run))
    );
    Error::new(ErrorCode::OutcomeUnknown, message)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ContainerTask, InstanceId, OperationBody, Route, Task};

    /// Somebody can ask how it ended while the first command still waits for its answer.
    #[test]
    fn what_is_known_is_not_forgotten_for_a_later_answer_that_knows_less() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&folder.path().join("fleet")).unwrap();
        let step = Task::StopContainer(ContainerTask {
            endpoint: "unix:///run/docker.sock".into(),
            engine: "engine".into(),
            id: "ab".repeat(32),
            name: "web".into(),
            image: "example/web:1".into(),
            is_removed: false,
            restart: "no".into(),
            patience_s: 10,
        });
        let run = RunId::from_random([1; 16]);
        let sent = SentOperation {
            route: Route {
                host: "laptop".into(),
                fleet: "/usr/local/bin/fleet".into(),
                ssh_config: None,
            },
            target: Target {
                id: "laptop".parse().unwrap(),
                instance: InstanceId::from_random([2; 16]),
            },
            operation: Operation::new(run.clone(), OperationBody::new(1, vec![step])).unwrap(),
        };
        let known = || answer(&store, &run).unwrap().unwrap().outcome;
        for (outcome, expected) in [
            (Outcome::Unknown, Outcome::Unknown),
            (Outcome::NotStarted, Outcome::Unknown),
            (Outcome::NotDone, Outcome::NotDone),
            (Outcome::Unknown, Outcome::NotDone),
            (Outcome::NotStarted, Outcome::NotDone),
            // A look afterwards can find that a step was done after all.
            (Outcome::Done, Outcome::Done),
            (Outcome::NotDone, Outcome::Done),
            (Outcome::Unknown, Outcome::Done),
        ] {
            heard(&store, &sent, outcome, false);
            assert_eq!(known(), Some(expected));
        }
        // What began was not taken back before it did.
        for (before, expected) in [
            (Outcome::Done, Outcome::Done),
            (Outcome::Partly, Outcome::Partly),
            (Outcome::Unknown, Outcome::Unknown),
            (Outcome::NotStarted, Outcome::NotDone),
        ] {
            store.remove(&answer_path(&run)).unwrap();
            heard(&store, &sent, before, false);
            heard(&store, &sent, Outcome::NotDone, true);
            assert_eq!(known(), Some(expected));
        }
    }
}
