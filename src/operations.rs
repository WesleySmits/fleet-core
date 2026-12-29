//! The operations of this computer of which nobody knows how they ended, also those that it
//! sent to another one. It goes by what is written down here and asks nobody, so
//! `fleet reconcile` still has to find it out.

use serde::{Deserialize, Serialize};

use crate::contract::{Message, Room};
use crate::error::Error;
use crate::model::{Millis, Operation, Outcome, RunId, StepState, TargetId, Task};
use crate::store::Store;
use crate::{operate, remote};

/// The answer to `fleet operations`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operations {
    pub now_ms: Millis,
    /// The newest first, and at the end those of which nobody can tell when they began.
    pub operations: Vec<Open>,
    /// Sent to another computer by a Fleet that did not write down what it heard.
    pub older: Vec<RunId>,
    /// How many of both do not fit in this document.
    pub omitted: u32,
}

impl Message for Operations {
    const SCHEMA: &'static str = "fleet.operations";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Open {
    /// What `fleet reconcile` needs.
    pub run: RunId,
    /// The other computer that it is about. `None` for this one.
    pub target: Option<TargetId>,
    pub state: State,
    /// When it began here, or was sent from here. `None` if that cannot be read.
    pub at_ms: Option<Millis>,
    /// Empty if they cannot be read.
    pub steps: Vec<Step>,
    /// Why what is stored about it cannot be used.
    pub error: Option<Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// It was stopped halfway, or it still goes on.
    Unfinished,
    /// It ended, and nobody could tell of at least one step what it did.
    Unknown,
    /// It was sent to the other computer, and this one did not hear how it ended.
    NoAnswer,
    /// What is stored about it is damaged.
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub task: Task,
    /// `None` for another computer, because the journal is there.
    pub state: Option<StepState>,
}

/// Reads only.
pub fn operations(store: &Store, now_ms: Millis) -> Result<Operations, Error> {
    let here = operate::begun(store)?.into_iter();
    let mut operations: Vec<_> = here.filter_map(|run| here_open(store, run)).collect();
    let mut older = Vec::new();
    for run in remote::sent_operations(store)? {
        let answer = match remote::answer(store, &run) {
            Ok(Some(answer)) => answer,
            Ok(None) => {
                older.push(run);
                continue;
            }
            Err(e) => {
                let sent = remote::sent_operation(store, &run).ok().flatten();
                let target = sent.as_ref().map(|sent| sent.target.id.clone());
                let steps = sent.map_or(Vec::new(), |sent| waiting(sent.operation));
                operations.push(Open {
                    run,
                    target,
                    state: State::Unreadable,
                    at_ms: None,
                    steps,
                    error: Some(e),
                });
                continue;
            }
        };
        let state = match answer.outcome {
            None => State::NoAnswer,
            Some(Outcome::Unknown) => State::Unknown,
            Some(_) => continue,
        };
        let (state, steps, error) = match remote::sent_operation(store, &run) {
            Ok(sent) => {
                let steps = sent.map_or(Vec::new(), |sent| waiting(sent.operation));
                (state, steps, None)
            }
            Err(e) => (State::Unreadable, Vec::new(), Some(e)),
        };
        operations.push(Open {
            run,
            target: Some(answer.target),
            state,
            at_ms: answer.sent_at_ms,
            steps,
            error,
        });
    }
    operations.sort_by(|a, b| (b.at_ms, &a.run).cmp(&(a.at_ms, &b.run)));
    older.sort();
    let mut room = Room::default();
    let omitted = room.fit(&mut operations)? + room.fit(&mut older)?;
    Ok(Operations {
        now_ms,
        operations,
        older,
        omitted,
    })
}

fn waiting(operation: Operation) -> Vec<Step> {
    let steps = operation.body.steps.into_iter();
    steps.map(|task| Step { task, state: None }).collect()
}

/// `None` if it is known how it ended.
fn here_open(store: &Store, run: RunId) -> Option<Open> {
    let mut open = Open {
        run,
        target: None,
        state: State::Unreadable,
        at_ms: None,
        steps: Vec::new(),
        error: None,
    };
    match operate::report(store, &open.run) {
        Ok(report) => {
            open.state = match report.outcome {
                Outcome::Unfinished => State::Unfinished,
                Outcome::Unknown => State::Unknown,
                _ => return None,
            };
            let course = report.course?;
            open.at_ms = Some(course.started_at_ms);
            let states = course.steps.iter().map(|step| Some(step.state));
            let steps = report.operation.body.steps.into_iter().zip(states);
            open.steps = steps.map(|(task, state)| Step { task, state }).collect();
        }
        Err(e) => open.error = Some(e),
    }
    Some(open)
}
