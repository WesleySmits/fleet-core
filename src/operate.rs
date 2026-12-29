//! Plans an operation and carries it out, one step after the other.
//! `docs/operations.md` says what a user can rely on. Each step is written down
//! before it is taken, and what is there afterwards decides whether it was done.

use std::io::ErrorKind;
use std::path::Path;

use crate::contract::{Message, decode, encode};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::look::{Here, Progress};
use crate::model::{
    Approval, Course, Later, Millis, OPERATION_MS, Operation, OperationBody, OperationReport,
    Proposal, Refused, RunId, StepRecord, StepState, Task, Unsettled, Wish, judge,
};
use crate::plan::random;
use crate::store::{Lock, Store};

/// Whoever has it is the only one that carries out an operation. Not the lock of
/// the runs, because an operation can take minutes.
const LOCK: &str = "operations";
/// Holds the last operation that began.
const OPEN: &str = "operations/open.json";
const PLANS: &str = "operations/plans";
const COURSES: &str = "operations/courses";

fn plan_path(run: &RunId) -> String {
    format!("{PLANS}/{run}.json")
}

fn course_path(run: &RunId) -> String {
    format!("{COURSES}/{run}.json")
}

/// What a wish comes down to on this computer.
#[derive(Debug, Default)]
pub struct Found {
    pub steps: Vec<Task>,
    pub refused: Vec<Refused>,
}

pub enum Ready {
    Yes,
    /// There is nothing to do any more.
    Already,
}

/// Hears how far a step is. It cannot stop it.
pub type Tell<'a> = dyn FnMut(Progress) + 'a;

/// The same before anything is changed. An error means that nobody waits for the plan
/// any more, and ends it.
pub type Ask<'a> = dyn FnMut(Progress) -> Result<(), Error> + 'a;

/// What really looks at this computer and changes it.
pub trait Hands {
    /// Looks up what is asked for. It changes nothing. If it takes long, it tells
    /// something at least every ten seconds.
    fn find(&self, wish: &Wish, tell: &mut Ask<'_>) -> Result<Found, Error>;

    /// Looks again, directly before the step. An error means that it is not what
    /// was planned any more, or that nobody can tell, and then nothing is done.
    /// This can take long too.
    fn check(&self, run: &RunId, task: &Task, tell: &mut Tell<'_>) -> Result<Ready, Error>;

    /// Takes the step. It has to protect itself against what changes at the same
    /// moment. If a step takes long, it tells something at least every ten seconds.
    /// What it gives is for [`StepRecord::said`].
    fn carry_out(
        &self,
        run: &RunId,
        task: &Task,
        tell: &mut Tell<'_>,
    ) -> Result<Option<String>, Error>;

    /// Whether the step is done, by looking. It changes nothing. `ended_well` is
    /// `false` too if nobody knows how the attempt ended.
    fn is_done(&self, run: &RunId, task: &Task, ended_well: bool) -> Result<After, Error>;
}

/// What is there after a step.
#[derive(Debug, Default)]
pub struct After {
    pub is_done: bool,
    /// See [`StepRecord::gone`].
    pub gone: Vec<String>,
    /// If it is not done: what is left, and what somebody can do about it. This is told
    /// if no error says it, or only one from when nobody could tell what is left.
    pub left: Option<String>,
    /// If it is not done: which part of it is, if there is any. If it is done and nobody saw
    /// it end well: what has to be told about that. See [`StepRecord::said`].
    pub part: Option<String>,
}

impl From<bool> for After {
    fn from(is_done: bool) -> Self {
        Self {
            is_done,
            ..Self::default()
        }
    }
}

/// Splits what can be judged from what is only told.
fn looked(after: Result<After, Error>) -> (Result<bool, Error>, Vec<String>) {
    match after {
        Ok(after) => (Ok(after.is_done), after.gone),
        Err(e) => (Err(e), Vec::new()),
    }
}

/// What came of a wish.
#[derive(Clone, Debug)]
// There is one at a time.
#[allow(clippy::large_enum_variant)]
pub enum Answered {
    /// It was not carried out.
    Proposal(Proposal),
    Report(OperationReport),
}

/// Finds out what the wish means here and stores it as a plan. It changes nothing
/// else.
pub fn propose(
    store: &Store,
    hands: &dyn Hands,
    wish: &Wish,
    clock: &dyn Fn() -> Millis,
    tell: &mut Ask<'_>,
) -> Result<Proposal, Error> {
    let Found { steps, refused } = hands.find(wish, tell)?;
    if steps.is_empty() {
        return Ok(Proposal {
            operation: None,
            refused,
        });
    }
    let body = OperationBody::new(clock(), steps);
    let operation = Operation::new(RunId::from_random(random()?), body)?;
    // It is no problem if an old one stays.
    let _ = remove_expired(store, clock());
    store.create(&plan_path(&operation.run), &encode(&operation)?)?;
    Ok(Proposal {
        operation: Some(operation),
        refused,
    })
}

/// Plans that nobody carried out and nobody can any more. One that cannot be read stays.
fn remove_expired(store: &Store, now: Millis) -> Result<(), Error> {
    let is_expired = |run: &RunId| {
        let Ok(None) = store.read(&course_path(run)) else {
            return false;
        };
        let Ok(Some(operation)) = load::<Operation>(store, &plan_path(run)) else {
            return false;
        };
        let age = now.checked_sub(operation.body.made_at_ms);
        age.is_some_and(|age| age > 2 * OPERATION_MS)
    };
    let mut expired = runs(store, PLANS)?;
    expired.retain(is_expired);
    if expired.is_empty() {
        return Ok(());
    }
    // One that was approved in time can be about to begin.
    let _lock = alone(store)?;
    for run in expired.iter().filter(|run| is_expired(run)) {
        let _ = store.remove(&plan_path(run));
    }
    Ok(())
}

/// Carries out an operation that was planned here, once. If it was carried out
/// before, this only tells how that went. `OutcomeUnknown` means that it began, now
/// or before, and that nobody can say how it ended. After any other error it did
/// not begin.
pub fn carry_out(
    store: &Store,
    hands: &dyn Hands,
    approval: &Approval,
    clock: &dyn Fn() -> Millis,
    tell: &mut Tell<'_>,
) -> Result<OperationReport, Error> {
    let run = &approval.run;
    let _lock = alone(store)?;
    if !matches!(store.read(&course_path(run)), Ok(None)) {
        return settle_one(store, hands, run, clock).map_err(|e| match e.code {
            ErrorCode::OutcomeUnknown => e,
            _ => untold(run, &e),
        });
    }
    let operation = report(store, run)?.operation;
    let unsettled = settle_open(store, hands, clock);
    approval.allows(&operation, clock())?;
    // What this is based on has to be there still after a loss of power.
    store.flush(PLANS)?;
    // And so has the end of the one before, because the name of that goes now.
    store.flush_if_there(COURSES)?;
    let mut course = Course::new(&operation, approval, clock());
    course.unsettled = unsettled;
    // In this order an operation that began is never without a name.
    store.replace(OPEN, &encode(&course)?)?;
    let begun = store.create(&course_path(run), &encode(&course)?);
    // It can be there and not be certain to last. It did nothing yet.
    begun.map_err(|e| match e.code {
        ErrorCode::NotDurable => untold(run, &e),
        _ => e,
    })?;
    let result = steps(store, hands, &operation, &mut course, clock, tell);
    let report = result.and_then(|()| OperationReport::new(operation, Some(course)));
    report.map_err(|e| untold(run, &e))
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
        tell(Progress {
            items: index as u64,
            ..Progress::default()
        });
        let record = match hands.check(&operation.run, task, tell) {
            Ok(Ready::Already) => StepRecord::new(StepState::Already, clock(), None),
            Err(e) => StepRecord::new(StepState::Blocked, clock(), Some(e)),
            Ok(Ready::Yes) => {
                course.steps[index] = StepRecord::new(StepState::Started, clock(), None);
                save(store, course)?;
                crash::point("before a step of an operation");
                let ended = hands.carry_out(&operation.run, task, tell);
                crash::point("after a step of an operation");
                tell(Progress::default());
                let mut after = hands.is_done(&operation.run, task, ended.is_ok());
                let left = after.as_mut().ok().and_then(|after| after.left.take());
                let part = after.as_mut().ok().and_then(|after| after.part.take());
                let (is_done, gone) = looked(after);
                let (said, tried) = match (ended, left) {
                    (Ok(said), None) => (said, Ok(())),
                    (Ok(said), Some(left)) => {
                        (said, Err(Error::new(ErrorCode::OutdatedPlan, left)))
                    }
                    (Err(e), _) => (None, Err(e)),
                };
                // What is there counts. But what went wrong on the way has to be told.
                let said = match (&tried, &is_done) {
                    (Err(e), Ok(true)) if task.can_remark() => Some(e.to_string()),
                    _ => part.or(said),
                };
                let goes_on = task.goes_on_after(&tried);
                let (state, error) = judge(Some(tried), is_done, goes_on);
                let record = StepRecord::new(state, clock(), error);
                record.with_said(said).with_gone(gone)
            }
        };
        course.steps[index] = record;
        save(store, course)?;
    }
    end(store, course, clock())
}

fn save(store: &Store, course: &Course) -> Result<(), Error> {
    store.replace(&course_path(&course.run), &encode(course)?)
}

fn end(store: &Store, course: &mut Course, now: Millis) -> Result<(), Error> {
    course.ended_at_ms = Some(now);
    save(store, course)
}

/// Finds out how an operation ended that was stopped halfway, or of which that could
/// not be told before. It takes no step: not again, and not one that was still to
/// come. One that never began is taken back.
pub fn settle(
    store: &Store,
    hands: &dyn Hands,
    run: &RunId,
    clock: &dyn Fn() -> Millis,
) -> Result<OperationReport, Error> {
    let _lock = alone(store)?;
    // It can be written down and not be certain to last.
    settle_one(store, hands, run, clock).map_err(|e| match e.code {
        ErrorCode::NotDurable => untold(run, &e),
        _ => e,
    })
}

fn settle_one(
    store: &Store,
    hands: &dyn Hands,
    run: &RunId,
    clock: &dyn Fn() -> Millis,
) -> Result<OperationReport, Error> {
    let OperationReport {
        operation, course, ..
    } = report(store, run)?;
    let Some(mut course) = course else {
        let course = Course::withdrawn(&operation, clock());
        store.create(&course_path(run), &encode(&course)?)?;
        return OperationReport::new(operation, Some(course)).map_err(|e| untold(run, &e));
    };
    let mut has_changed = course.ended_at_ms.is_none();
    for (index, task) in operation.body.steps.iter().enumerate() {
        let step = &course.steps[index];
        // It was tried, and can still be done later than anybody expected. Nobody looks
        // at one that was blocked: that it is so now says nothing about this operation.
        let can_be_late = step.state == StepState::Failed;
        if !can_be_late && !matches!(step.state, StepState::Started | StepState::Unknown) {
            continue;
        }
        let mut tried = step.error.clone().map(Err);
        // A remark can also be about a step that did not end well.
        let ended_well = step.said.is_some() && !task.can_remark();
        let after = hands.is_done(&operation.run, task, ended_well);
        // Nothing else goes on with a step that Fleet does itself. So the same command does
        // the rest, if the step knows nothing better.
        let is_own = task.goes_on_ms() == 0;
        let again =
            || String::from("It is not done, or only in part; the same command does the rest");
        let left = after.as_ref().ok().filter(|after| !after.is_done);
        let left = left.and_then(|after| after.left.clone().or_else(|| is_own.then(again)));
        if let Some(left) = left.filter(|_| !can_be_late) {
            let message = match &step.error {
                None => format!("Fleet was stopped while it did this. {left}"),
                // Why nobody could tell then. Now somebody can.
                Some(then) => {
                    format!("This was not finished. {left}. What was wrong before: {then}")
                }
            };
            tried = Some(Err(Error::new(ErrorCode::Interrupted, message)));
        }
        let part = after.as_ref().ok().and_then(|after| after.part.clone());
        let (is_done, gone) = looked(after);
        let now = clock();
        // Counts from its start, or else from the first time that nobody could tell.
        let passed = now.saturating_sub(step.at_ms.unwrap_or(now));
        let (state, error) = judge(tried, is_done, passed < task.goes_on_ms());
        // Its moment stays too, or it would never end. What failed is only better known
        // if it is done after all.
        if (step.state, state) == (StepState::Unknown, StepState::Unknown)
            || can_be_late && state != StepState::Done
        {
            // But more can be gone by now.
            if gone.len() > step.gone.len() {
                course.steps[index].gone = gone;
                has_changed = true;
            }
            continue;
        }
        // What it said about a part does not count any more.
        let mut said = part.or_else(|| step.said.clone().filter(|_| !task.can_remark()));
        // Done after all, but what was seen then can still be so, such as what broke.
        if let (Some(said), Some(then), StepState::Done, true) =
            (&mut said, &step.error, state, task.can_remark())
        {
            said.push_str(&format!(". What was wrong before: {then}"));
        }
        let record = StepRecord::new(state, now, error);
        course.steps[index] = record.with_said(said).with_gone(gone);
        has_changed = true;
    }
    if has_changed {
        let ended = course.ended_at_ms.unwrap_or_else(clock);
        end(store, &mut course, ended)?;
    }
    OperationReport::new(operation, Some(course)).map_err(|e| untold(run, &e))
}

/// Finds out how the last one ended, if it was stopped halfway. No step builds on
/// another one, and each looks at what is there first. So one of which this cannot be
/// told does not hold up the next, but that one has to say so.
fn settle_open(store: &Store, hands: &dyn Hands, clock: &dyn Fn() -> Millis) -> Option<Unsettled> {
    let unsettled = |run, error| Some(Unsettled { run, error });
    let run = match load::<Course>(store, OPEN) {
        Ok(Some(open)) => open.run,
        Ok(None) => return None,
        Err(e) => return unsettled(None, e),
    };
    // Without a journal it was stopped before it began. Settling would take it back.
    let settled = report(store, &run).and_then(|report| match report.course {
        Some(course) if course.ended_at_ms.is_none() => {
            settle_one(store, hands, &run, clock).map(drop)
        }
        _ => Ok(()),
    });
    settled.map_or_else(|e| unsettled(Some(run), e), |()| None)
}

/// What is written down about an operation that was planned here. This needs no
/// lock, also while it is going on.
pub fn report(store: &Store, run: &RunId) -> Result<OperationReport, Error> {
    // The plan first: without one it is not an operation of this computer.
    let operation = planned(store, run)?;
    let course = load::<Course>(store, &course_path(run))?;
    joined(store, run, operation, course)
}

fn planned(store: &Store, run: &RunId) -> Result<Operation, Error> {
    if let Some(operation) = find(store, run)? {
        return Ok(operation);
    }
    Err(match store.read(&course_path(run))? {
        None => unknown(run),
        // It began, so nobody may take it for one that never did.
        Some(_) => {
            let message = format!("the plan of the operation {run} is gone");
            Error::new(ErrorCode::DamagedPlan, message)
        }
    })
}

fn joined(
    store: &Store,
    run: &RunId,
    operation: Operation,
    course: Option<Course>,
) -> Result<OperationReport, Error> {
    OperationReport::new(operation, course).map_err(|e| store.name_file(&course_path(run), e))
}

/// All operations that began here.
pub(crate) fn begun(store: &Store) -> Result<Vec<RunId>, Error> {
    runs(store, COURSES)
}

/// What the operations here did after somebody looked at that moment, or can have done.
/// Ask this after reading what that somebody saw, or it misses one that ends in between.
///
/// If not all of it was seen at the same moment, these are the first and the last one.
pub(crate) fn since(here: &Here<'_>, (first_ms, last_ms): (Millis, Millis)) -> Later {
    let found = Store::open_existing(here.root).and_then(|store| {
        let runs = store.as_ref().map(begun).transpose()?;
        Ok(store.zip(runs))
    });
    let (store, runs) = match found {
        Ok(Some(found)) => found,
        Ok(None) => return Later::new((here.clock)()),
        Err(e) => {
            let mut later = Later::new((here.clock)());
            later.fail(e);
            return later;
        }
    };
    let courses = runs.iter().filter_map(|run| {
        let course = load::<Course>(&store, &course_path(run)).transpose()?;
        Some((run, course))
    });
    let courses: Vec<_> = courses.collect();
    let mut later = Later::new((here.clock)());
    for (run, course) in courses {
        // Most are from before. Then nobody needs their plan.
        let is_later = |course: &Course| {
            let mut steps = course.steps.iter();
            steps.any(|step| later.counts(step, first_ms, last_ms))
        };
        let report = match course {
            Ok(course) if !is_later(&course) => continue,
            Ok(course) => planned(&store, run)
                .and_then(|operation| joined(&store, run, operation, Some(course))),
            Err(e) => Err(e),
        };
        match report {
            Ok(OperationReport {
                operation, course, ..
            }) => {
                let steps = course.iter().flat_map(|course| &course.steps);
                for (task, step) in operation.body.steps.iter().zip(steps) {
                    later.add(run, task, step, is_there);
                }
            }
            Err(e) => later.fail(e),
        }
    }
    later
}

/// Whether something is at this path now. A folder of a disk that is not connected is not.
fn is_there(path: &Path) -> Option<bool> {
    match path.symlink_metadata() {
        Ok(_) => Some(true),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Some(false),
        Err(_) => None,
    }
}

/// The operations that have a file in this folder.
pub(crate) fn runs(store: &Store, folder: &str) -> Result<Vec<RunId>, Error> {
    let names = store.list(folder)?;
    let runs = names.iter().filter_map(|name| name.strip_suffix(".json"));
    Ok(runs.filter_map(|run| run.parse().ok()).collect())
}

pub(crate) fn unknown(run: &RunId) -> Error {
    let message = format!("there is no operation {run} here");
    Error::new(ErrorCode::UnknownRun, message)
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

pub(crate) fn load<T: Message>(store: &Store, path: &str) -> Result<Option<T>, Error> {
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
