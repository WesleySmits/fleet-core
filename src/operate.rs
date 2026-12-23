//! Plans an operation and carries it out, one step after the other.
//! `docs/operations.md` says what a user can rely on. Each step is written down
//! before it is taken, and what is there afterwards decides whether it was done.

use crate::contract::{Message, decode, encode};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::look::Progress;
use crate::model::{
    Approval, Course, Millis, OPERATION_MS, Operation, OperationBody, OperationReport, Proposal,
    Refused, RunId, StepRecord, StepState, Task, Wish, judge,
};
use crate::plan::random;
use crate::store::{Lock, Store};

/// Whoever has it is the only one that carries out an operation. Not the lock of
/// the runs, because an operation can take minutes.
const LOCK: &str = "operations";
const OPEN: &str = "operations/open.json";
const PLANS: &str = "operations/plans";

fn plan_path(run: &RunId) -> String {
    format!("{PLANS}/{run}.json")
}

fn course_path(run: &RunId) -> String {
    format!("operations/courses/{run}.json")
}

/// What a wish comes down to on this computer.
#[derive(Debug, Default)]
pub struct Found {
    pub steps: Vec<Task>,
    pub refused: Vec<Refused>,
}

/// Which step of which operation it is. Together they never come twice, so a name
/// can be made of them that is known before the step begins.
#[derive(Clone, Copy, Debug)]
pub struct At<'a> {
    pub run: &'a RunId,
    /// Counts from 1.
    pub number: u32,
}

pub enum Ready {
    Yes,
    /// There is nothing to do any more.
    Already,
}

/// Hears how far a step is. It cannot stop it.
pub type Tell<'a> = dyn FnMut(Progress) + 'a;

/// What really looks at this computer and changes it.
pub trait Hands {
    /// Looks up what is asked for. It changes nothing.
    fn find(&self, wish: &Wish) -> Result<Found, Error>;

    /// Looks again, directly before the step. An error means that it is not what
    /// was planned any more, or that nobody can tell, and then nothing is done.
    fn check(&self, at: At<'_>, task: &Task) -> Result<Ready, Error>;

    /// Takes the step. It has to protect itself against what changes at the same
    /// moment. If a step takes long, it tells something at least every ten seconds.
    fn carry_out(&self, at: At<'_>, task: &Task, tell: &mut Tell<'_>) -> Result<(), Error>;

    /// Whether the step is done, by looking. It can come after a crash too, and
    /// changes nothing.
    fn is_done(&self, at: At<'_>, task: &Task) -> Result<bool, Error>;
}

/// Finds out what the wish means here and stores it as a plan. It changes nothing
/// else.
pub fn propose(
    store: &Store,
    hands: &dyn Hands,
    wish: &Wish,
    clock: &dyn Fn() -> Millis,
) -> Result<Proposal, Error> {
    let Found { steps, refused } = hands.find(wish)?;
    if steps.is_empty() {
        return Ok(Proposal {
            operation: None,
            refused,
        });
    }
    let body = OperationBody {
        made_at_ms: clock(),
        steps,
    };
    let operation = Operation::new(RunId::from_random(random()?), body)?;
    // It is no problem if an old one stays.
    let _ = remove_expired(store, clock());
    store.create(&plan_path(&operation.run), &encode(&operation)?)?;
    Ok(Proposal {
        operation: Some(operation),
        refused,
    })
}

/// Plans that nobody carried out and nobody can any more.
fn remove_expired(store: &Store, now: Millis) -> Result<(), Error> {
    for name in store.list(PLANS)? {
        let Some(Ok(run)) = name.strip_suffix(".json").map(str::parse) else {
            continue;
        };
        if store.read(&course_path(&run))?.is_some() {
            continue;
        }
        let Some(operation) = load::<Operation>(store, &plan_path(&run))? else {
            continue;
        };
        let age = now.checked_sub(operation.body.made_at_ms);
        // Twice, so that whoever is carrying it out now has written that down.
        if age.is_some_and(|age| age > 2 * OPERATION_MS) {
            store.remove(&plan_path(&run))?;
        }
    }
    Ok(())
}

/// Carries out an operation that was planned here, once. If it was carried out
/// before, this only tells how that went. `OutcomeUnknown` means that it began and
/// that nobody can say how it ended, and after any other error it did not begin.
pub fn carry_out(
    store: &Store,
    hands: &dyn Hands,
    approval: &Approval,
    clock: &dyn Fn() -> Millis,
    tell: &mut Tell<'_>,
) -> Result<OperationReport, Error> {
    let run = &approval.run;
    let lock = alone(store)?;
    settle_open(store, &lock, hands, clock)?;
    let report = settle_one(store, hands, run, clock)?;
    if report.course.is_some() {
        return Ok(report);
    }
    let operation = report.operation;
    approval.allows(&operation, clock())?;
    // What this is based on has to be there still after a loss of power.
    store.flush(PLANS)?;
    let mut course = Course::new(&operation, clock());
    // In this order an operation that began is never without a name.
    store.replace(OPEN, &encode(&course)?)?;
    store.create(&course_path(run), &encode(&course)?)?;
    let result = steps(store, hands, &operation, &mut course, clock, tell);
    result.map_err(|e| untold(run, &e))?;
    OperationReport::new(operation, Some(course))
}

fn steps(
    store: &Store,
    hands: &dyn Hands,
    operation: &Operation,
    course: &mut Course,
    clock: &dyn Fn() -> Millis,
    tell: &mut Tell<'_>,
) -> Result<(), Error> {
    for (index, task) in operation.body.steps.iter().enumerate() {
        let at = at(operation, index);
        let (state, error) = match hands.check(at, task) {
            Ok(Ready::Already) => (StepState::Already, None),
            Err(e) => (StepState::Blocked, Some(e)),
            Ok(Ready::Yes) => {
                course.steps[index] = StepRecord::new(StepState::Started, clock(), None);
                save(store, course)?;
                crash::point("before a step of an operation");
                let tried = hands.carry_out(at, task, tell);
                crash::point("after a step of an operation");
                judge(Some(tried), hands.is_done(at, task))
            }
        };
        course.steps[index] = StepRecord::new(state, clock(), error);
        save(store, course)?;
    }
    end(store, course, clock())
}

fn at(operation: &Operation, index: usize) -> At<'_> {
    At {
        run: &operation.run,
        number: index as u32 + 1,
    }
}

fn save(store: &Store, course: &Course) -> Result<(), Error> {
    store.replace(&course_path(&course.run), &encode(course)?)
}

fn end(store: &Store, course: &mut Course, now: Millis) -> Result<(), Error> {
    course.ended_at_ms = Some(now);
    save(store, course)?;
    // It has ended whether or not this works. The next one replaces the name.
    let _ = store.remove(OPEN);
    Ok(())
}

/// Finds out how an operation ended that was stopped halfway. It takes no step: not
/// again, and not one that was still to come.
pub fn settle(
    store: &Store,
    hands: &dyn Hands,
    run: &RunId,
    clock: &dyn Fn() -> Millis,
) -> Result<OperationReport, Error> {
    let _lock = alone(store)?;
    settle_one(store, hands, run, clock)
}

fn settle_one(
    store: &Store,
    hands: &dyn Hands,
    run: &RunId,
    clock: &dyn Fn() -> Millis,
) -> Result<OperationReport, Error> {
    let report = report(store, run)?;
    let Some(mut course) = report.course.filter(|course| course.ended_at_ms.is_none()) else {
        return self::report(store, run);
    };
    let operation = report.operation;
    for (index, task) in operation.body.steps.iter().enumerate() {
        if course.steps[index].state == StepState::Started {
            let (state, error) = judge(None, hands.is_done(at(&operation, index), task));
            course.steps[index] = StepRecord::new(state, clock(), error);
        }
    }
    end(store, &mut course, clock())?;
    OperationReport::new(operation, Some(course))
}

/// One that was stopped halfway does not hold up the next one.
fn settle_open(
    store: &Store,
    _: &Lock,
    hands: &dyn Hands,
    clock: &dyn Fn() -> Millis,
) -> Result<(), Error> {
    let Some(open) = load::<Course>(store, OPEN)? else {
        return Ok(());
    };
    // Without a journal it was stopped before it began.
    if store.read(&course_path(&open.run))?.is_some() {
        settle_one(store, hands, &open.run, clock)?;
    }
    store.remove(OPEN)
}

/// What is written down about an operation that was planned here. This needs no
/// lock, also while it is going on.
pub fn report(store: &Store, run: &RunId) -> Result<OperationReport, Error> {
    let operation = find(store, run)?.ok_or_else(|| {
        let message = format!("there is no operation {run} here");
        Error::new(ErrorCode::UnknownRun, message)
    })?;
    let course = load::<Course>(store, &course_path(run))?;
    OperationReport::new(operation, course).map_err(|e| store.name_file(&course_path(run), e))
}

/// `None` if this ID is not of an operation that was planned here.
pub fn find(store: &Store, run: &RunId) -> Result<Option<Operation>, Error> {
    let path = plan_path(run);
    let Some(operation) = load::<Operation>(store, &path)? else {
        return Ok(None);
    };
    operation.check().map_err(|e| store.name_file(&path, e))?;
    if operation.run != *run {
        let error = Error::new(ErrorCode::DamagedPlan, "it is about another operation");
        return Err(store.name_file(&path, error));
    }
    Ok(Some(operation))
}

fn alone(store: &Store) -> Result<Lock, Error> {
    store.try_lock(LOCK).map_err(|e| match e.code {
        ErrorCode::Busy => {
            let message = "Fleet is carrying out another operation here; try again when it is done";
            Error::new(ErrorCode::Busy, message)
        }
        _ => e,
    })
}

fn load<T: Message>(store: &Store, path: &str) -> Result<Option<T>, Error> {
    let bytes = store.read(path)?;
    let value = bytes.map(|bytes| decode(&bytes)).transpose();
    value.map_err(|e| {
        let code = match e.code {
            ErrorCode::UnsupportedVersion => return e,
            _ => ErrorCode::DamagedJournal,
        };
        store.name_file(path, Error::new(code, e.to_string()))
    })
}

/// For an operation that began while its outcome cannot be told.
pub fn untold(run: &RunId, e: &Error) -> Error {
    let message = format!("{e}; 'fleet reconcile {run}' finds out how operation {run} ended");
    Error::new(ErrorCode::OutcomeUnknown, message)
}
