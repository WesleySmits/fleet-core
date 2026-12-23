//! Something that Fleet does to a computer other than installing a skill, such as
//! stopping a container. A run of a skill can be put back as a whole. The steps of
//! an operation each stand alone, and some can never be undone.

use serde::{Deserialize, Serialize};

use super::{Digest, MAX_CLOCK_SKEW_MS, Millis, RunId, Target, TargetId};
use crate::contract::{self, Message};
use crate::error::{Error, ErrorCode};

/// How long an operation can still begin after it was planned, and an approval
/// lasts.
pub const OPERATION_MS: Millis = 15 * 60_000;

/// More than anybody can judge at once, and it always fits in a document.
pub const MAX_STEPS: usize = 200;

/// What somebody asks for. The computer itself finds out what that means there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Wish {
    StopContainers {
        /// Names or whole IDs.
        containers: Vec<String>,
    },
}

/// What can be done about it afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Recovery {
    /// Fleet can put it back exactly.
    Reversible,
    /// Something else makes up for it, such as starting a container again.
    Compensable,
    /// It is gone. A person has to confirm this.
    Irreversible,
}

/// What one step does, with everything that tells it apart from something else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Task {
    StopContainer(ContainerTask),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerTask {
    /// Where Docker listens, and which Docker that was.
    pub endpoint: String,
    pub engine: String,
    /// The whole ID. A new container with the same name has another one.
    pub id: String,
    pub name: String,
    pub image: String,
    /// Docker removes it as soon as it stops, with everything in it.
    pub is_removed: bool,
    /// Docker starts it again when Docker itself starts.
    pub comes_back: bool,
    /// How long it gets to stop by itself.
    pub patience_s: u32,
}

impl Task {
    pub fn recovery(&self) -> Recovery {
        match self {
            Self::StopContainer(step) if step.is_removed => Recovery::Irreversible,
            Self::StopContainer(_) => Recovery::Compensable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationBody {
    pub made_at_ms: Millis,
    pub steps: Vec<Task>,
}

/// A plan that is kept on the computer that it is about. Only that computer makes
/// and carries it out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub run: RunId,
    /// Of the body.
    pub digest: Digest,
    pub body: OperationBody,
}

impl Message for OperationBody {
    const SCHEMA: &'static str = "fleet.operation-body";
}

impl Message for Operation {
    const SCHEMA: &'static str = "fleet.operation";
}

impl Operation {
    pub fn new(run: RunId, body: OperationBody) -> Result<Self, Error> {
        let digest = contract::digest(&body)?;
        let operation = Self { run, digest, body };
        operation.check()?;
        Ok(operation)
    }

    /// For one that was stored or came from another computer.
    pub fn check(&self) -> Result<(), Error> {
        let steps = self.body.steps.len();
        if contract::digest(&self.body)? != self.digest || !(1..=MAX_STEPS).contains(&steps) {
            let message = format!("the operation {} is not as Fleet made it", self.run);
            return Err(Error::new(ErrorCode::DamagedPlan, message));
        }
        Ok(())
    }

    /// The worst of all steps.
    pub fn recovery(&self) -> Recovery {
        let all = || self.body.steps.iter().map(Task::recovery);
        [Recovery::Irreversible, Recovery::Compensable]
            .into_iter()
            .find(|worst| all().any(|recovery| recovery == *worst))
            .unwrap_or(Recovery::Reversible)
    }
}

/// Something that was asked for and cannot be done, or not safely.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refused {
    /// As it was asked for. It can hold any character.
    pub what: String,
    pub error: Error,
}

/// The answer to a wish. Nothing was changed yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// `None` if there is nothing to do.
    pub operation: Option<Operation>,
    pub refused: Vec<Refused>,
}

impl Message for Proposal {
    const SCHEMA: &'static str = "fleet.proposal";
}

/// Permission of the owner for exactly one operation. The operation is on the
/// computer that made it, so this is worth nothing on another one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub run: RunId,
    pub operation: Digest,
    /// A person saw what cannot be undone, and typed `yes`.
    pub is_confirmed: bool,
    /// On the clock of the computer that carries it out.
    pub given_at_ms: Millis,
}

impl Approval {
    pub fn new(operation: &Operation, is_confirmed: bool, now: Millis) -> Self {
        Self {
            run: operation.run.clone(),
            operation: operation.digest.clone(),
            is_confirmed,
            given_at_ms: now,
        }
    }

    /// An error unless this allows the operation to begin now.
    pub fn allows(&self, operation: &Operation, now: Millis) -> Result<(), Error> {
        let deny = |code, message: &str| Err(Error::new(code, message));
        if self.run != operation.run || self.operation != operation.digest {
            return deny(
                ErrorCode::NotPermitted,
                "the approval is for another operation",
            );
        }
        if operation.recovery() == Recovery::Irreversible && !self.is_confirmed {
            let message = "this cannot be undone, so a person has to confirm it";
            return deny(ErrorCode::ApprovalRequired, message);
        }
        for at in [operation.body.made_at_ms, self.given_at_ms] {
            if at > now.saturating_add(MAX_CLOCK_SKEW_MS) {
                let message = "it was planned or approved in the future; check the clocks";
                return deny(ErrorCode::NotPermitted, message);
            }
            if now.saturating_sub(at) >= OPERATION_MS {
                let message = "too much time has passed since it was planned or approved; ask \
                               for it again";
                return deny(ErrorCode::ExpiredPlan, message);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepState {
    /// Not begun. In an operation that has ended it never will.
    Waiting,
    /// Announced. If nothing follows, only the computer itself can tell whether it
    /// was done.
    Started,
    /// It was read back.
    Done,
    /// It was so already, and nothing was done.
    Already,
    /// It is not what was planned any more, so nothing was done.
    Blocked,
    /// It was tried, and is not or not completely done.
    Failed,
    /// It was tried, and nobody can tell what is there now.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepRecord {
    pub state: StepState,
    /// Of this state. `None` while it waits.
    pub at_ms: Option<Millis>,
    /// Why it is blocked, failed or unknown.
    pub error: Option<Error>,
}

impl StepRecord {
    fn waiting() -> Self {
        Self {
            state: StepState::Waiting,
            at_ms: None,
            error: None,
        }
    }

    pub fn new(state: StepState, at_ms: Millis, error: Option<Error>) -> Self {
        Self {
            state,
            at_ms: Some(at_ms),
            error,
        }
    }
}

/// What happened to an operation. It is written before and after each step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Course {
    pub run: RunId,
    pub operation: Digest,
    pub started_at_ms: Millis,
    pub ended_at_ms: Option<Millis>,
    /// In the order of the operation.
    pub steps: Vec<StepRecord>,
}

impl Message for Course {
    const SCHEMA: &'static str = "fleet.operation-course";
}

impl Course {
    pub fn new(operation: &Operation, now: Millis) -> Self {
        Self {
            run: operation.run.clone(),
            operation: operation.digest.clone(),
            started_at_ms: now,
            ended_at_ms: None,
            steps: vec![StepRecord::waiting(); operation.body.steps.len()],
        }
    }

    pub fn check(&self, operation: &Operation) -> Result<(), Error> {
        let fits = self.run == operation.run
            && self.operation == operation.digest
            && self.steps.len() == operation.body.steps.len()
            && !(self.ended_at_ms.is_some()
                && self.steps.iter().any(|s| s.state == StepState::Started));
        if fits {
            return Ok(());
        }
        let message = format!(
            "the journal of the operation {} contradicts itself",
            self.run
        );
        Err(Error::new(ErrorCode::DamagedJournal, message))
    }
}

/// What became of a step, from what the attempt said and what is there now.
/// `tried` is `None` if the process died during the attempt.
pub fn judge(
    tried: Option<Result<(), Error>>,
    is_done: Result<bool, Error>,
) -> (StepState, Option<Error>) {
    match (is_done, tried) {
        // What is there counts, and not what the attempt said about it.
        (Ok(true), _) => (StepState::Done, None),
        (Ok(false), Some(Err(e))) => (StepState::Failed, Some(e)),
        (Ok(false), Some(Ok(()))) => {
            let message = "it went without an error, but it is not done";
            let error = Error::new(ErrorCode::Internal, message);
            (StepState::Failed, Some(error))
        }
        (Ok(false), None) => {
            let message = "Fleet was stopped while it did this. It is not done, or only in part";
            let error = Error::new(ErrorCode::Interrupted, message);
            (StepState::Failed, Some(error))
        }
        (Err(e), Some(Err(first))) if first != e => {
            let message = format!("{first}; and what is there now cannot be read: {e}");
            (StepState::Unknown, Some(Error::new(e.code, message)))
        }
        (Err(e), _) => (StepState::Unknown, Some(e)),
    }
}

/// An operation in one word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    NotStarted,
    /// It is going on, or it was stopped halfway.
    Unfinished,
    /// Everything is as it was planned.
    Done,
    /// Some of it is.
    Partly,
    /// None of it is.
    NotDone,
    /// Nobody can tell what one of the steps did.
    Unknown,
}

/// Everything there is to know about an operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationReport {
    pub outcome: Outcome,
    pub operation: Operation,
    /// `None` if it was never started.
    pub course: Option<Course>,
}

impl Message for OperationReport {
    const SCHEMA: &'static str = "fleet.operation-report";
}

impl OperationReport {
    pub fn new(operation: Operation, course: Option<Course>) -> Result<Self, Error> {
        if let Some(course) = &course {
            course.check(&operation)?;
        }
        Ok(Self {
            outcome: outcome(course.as_ref()),
            operation,
            course,
        })
    }

    /// For one that came from another computer.
    pub fn check(&self, operation: &Operation) -> Result<(), Error> {
        let known = Self::new(self.operation.clone(), self.course.clone())?;
        if self.operation == *operation && known == *self {
            return Ok(());
        }
        let message = "the computer there tells about another operation, or contradicts itself";
        Err(Error::new(ErrorCode::InvalidMessage, message))
    }

    /// The first thing that went wrong.
    pub fn error(&self) -> Option<&Error> {
        let mut steps = self.course.iter().flat_map(|course| &course.steps);
        steps.find_map(|step| step.error.as_ref())
    }
}

fn outcome(course: Option<&Course>) -> Outcome {
    let Some(course) = course else {
        return Outcome::NotStarted;
    };
    let count = |states: &[StepState]| {
        let steps = course.steps.iter();
        steps.filter(|step| states.contains(&step.state)).count()
    };
    let done = count(&[StepState::Done, StepState::Already]);
    match course.ended_at_ms {
        None => Outcome::Unfinished,
        Some(_) if count(&[StepState::Unknown]) > 0 => Outcome::Unknown,
        Some(_) if done == course.steps.len() => Outcome::Done,
        Some(_) if done > 0 => Outcome::Partly,
        Some(_) => Outcome::NotDone,
    }
}

/// An operation on another computer, and the way to it. Stored before it can be
/// carried out there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SentOperation {
    pub route: super::Route,
    pub target: Target,
    pub operation: Operation,
}

impl Message for SentOperation {
    const SCHEMA: &'static str = "fleet.sent-operation";
}

impl SentOperation {
    pub fn id(&self) -> &TargetId {
        &self.target.id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(is_removed: bool) -> Task {
        Task::StopContainer(ContainerTask {
            endpoint: "unix:///run/docker.sock".into(),
            engine: "engine".into(),
            id: "a".repeat(64),
            name: "example-web".into(),
            image: "example/web:1".into(),
            is_removed,
            comes_back: false,
            patience_s: 10,
        })
    }

    fn operation(steps: Vec<Task>) -> Operation {
        let body = OperationBody {
            made_at_ms: 1_000_000,
            steps,
        };
        Operation::new(RunId::from_random([1; 16]), body).unwrap()
    }

    #[test]
    fn an_operation_is_as_final_as_its_worst_step() {
        let [stop, lose] = [false, true].map(container);
        assert_eq!(
            operation(vec![stop.clone()]).recovery(),
            Recovery::Compensable
        );
        let worst = operation(vec![stop.clone(), lose, stop]);
        assert_eq!(worst.recovery(), Recovery::Irreversible);
    }

    #[test]
    fn an_operation_that_was_changed_or_is_empty_is_refused() {
        let good = operation(vec![container(false)]);
        let mut changed = good.clone();
        changed.body.steps = vec![container(true)];
        assert_eq!(changed.check().unwrap_err().code, ErrorCode::DamagedPlan);
        for steps in [vec![], vec![container(false); MAX_STEPS + 1]] {
            let body = OperationBody {
                steps,
                ..good.body.clone()
            };
            assert!(Operation::new(good.run.clone(), body).is_err());
        }
    }

    #[test]
    fn only_a_fresh_approval_of_exactly_this_allows_it() {
        let made = 1_000_000;
        let (stop, lose) = (
            operation(vec![container(false)]),
            operation(vec![container(true)]),
        );
        let given = Approval::new(&stop, false, made + 10);
        let code = |approval: &Approval, operation, now| {
            let result = approval.allows(operation, now);
            result.err().map(|e| e.code)
        };
        assert_eq!(code(&given, &stop, made + 20), None);
        assert_eq!(code(&given, &stop, made + OPERATION_MS - 1), None);
        let late = Some(ErrorCode::ExpiredPlan);
        assert_eq!(code(&given, &stop, made + OPERATION_MS), late);
        assert_eq!(
            code(&given, &lose, made + 20),
            Some(ErrorCode::NotPermitted)
        );
        let mut other = given.clone();
        other.run = RunId::from_random([2; 16]);
        assert_eq!(
            code(&other, &stop, made + 20),
            Some(ErrorCode::NotPermitted)
        );
        let early = made - MAX_CLOCK_SKEW_MS - 1;
        assert_eq!(code(&given, &stop, early), Some(ErrorCode::NotPermitted));

        let asked = Approval::new(&lose, false, made);
        assert_eq!(code(&asked, &lose, made), Some(ErrorCode::ApprovalRequired));
        let typed = Approval::new(&lose, true, made);
        assert_eq!(code(&typed, &lose, made), None);
    }

    #[test]
    fn what_is_there_decides_what_became_of_a_step() {
        let error = |text: &str| Error::new(ErrorCode::Internal, text);
        let state = |tried, found| judge(tried, found).0;
        assert_eq!(state(Some(Err(error("no"))), Ok(true)), StepState::Done);
        assert_eq!(state(None, Ok(true)), StepState::Done);
        for tried in [None, Some(Ok(())), Some(Err(error("no")))] {
            assert_eq!(state(tried.clone(), Ok(false)), StepState::Failed);
            assert_eq!(state(tried, Err(error("?"))), StepState::Unknown);
        }
        let (_, why) = judge(Some(Err(error("no"))), Err(error("?")));
        assert_eq!(
            why.unwrap().to_string(),
            "no; and what is there now cannot be read: ?"
        );
    }

    #[test]
    fn an_operation_is_only_done_if_every_step_is() {
        use StepState::*;
        let stop = operation(vec![container(false); 2]);
        let outcome = |states: [StepState; 2], ended| {
            let mut course = Course::new(&stop, 1);
            course.steps = states.map(|s| StepRecord::new(s, 2, None)).to_vec();
            course.ended_at_ms = ended;
            OperationReport::new(stop.clone(), Some(course)).map(|r| r.outcome)
        };
        for (states, expected) in [
            ([Done, Already], Outcome::Done),
            ([Done, Blocked], Outcome::Partly),
            ([Failed, Waiting], Outcome::NotDone),
            ([Done, Unknown], Outcome::Unknown),
        ] {
            assert_eq!(outcome(states, Some(3)).unwrap(), expected);
            assert_eq!(outcome(states, None).unwrap(), Outcome::Unfinished);
        }
        let error = outcome([Started, Done], Some(3)).unwrap_err();
        assert_eq!(error.code, ErrorCode::DamagedJournal);
        let report = OperationReport::new(stop.clone(), None).unwrap();
        assert_eq!(report.outcome, Outcome::NotStarted);
        report.check(&stop).unwrap();
        assert!(report.check(&operation(vec![container(true)])).is_err());
    }
}
