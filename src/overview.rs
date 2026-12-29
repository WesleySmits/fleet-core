//! What is known about all computers of the owner together. Each one is asked and
//! stored by itself, so nothing that is wrong with one is in the way of another.
//! `docs/client.md` explains the document to programs that read it.

use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use serde::{Deserialize, Serialize};

use crate::contract::{self, Message};
use crate::error::{Error, ErrorCode};
use crate::model::{
    Attempt, BasisPoints, DayHistory, Desired, Millis, Observation, Reading, TargetId, Usage,
};
use crate::plan::{is_here, target};
use crate::remote;
use crate::status::{self, Refreshed};
use crate::store::Store;

/// The answer to `fleet status --all`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overview {
    /// The time on the clock after everything was read.
    pub now_ms: Millis,
    /// This computer first, and the others by name.
    pub computers: Vec<Computer>,
}

impl Message for Overview {
    const SCHEMA: &'static str = "fleet.overview";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Computer {
    /// `None` for this computer if the configuration has no name for it.
    pub target: Option<TargetId>,
    pub is_here: bool,
    /// Whether the configuration has it with transport "local". One that is not here
    /// is then another computer, or this one cannot tell.
    pub is_local: bool,
    /// Why it could not be asked, or why what is stored about it cannot be used.
    /// One that was asked and gave no answer has a failure at each value instead.
    pub error: Option<Error>,
    /// Why the values from before this measurement are gone.
    pub lost: Option<Error>,
    pub cpu: Known<BasisPoints>,
    pub memory: Known<Usage>,
    pub disk: Known<Usage>,
    /// The day until `now_ms`, which is empty if nobody measured. `None` if it
    /// cannot be used, or if nothing can be told about this computer; `error` then
    /// says why.
    pub history: Option<DayHistory>,
    /// Why the history cannot be used. If there is one, why it started again, or why
    /// it lacks this measurement or can still lose it. If nothing is wrong with it, the
    /// same about its averages. It says nothing about the values.
    pub history_error: Option<Error>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Known<T> {
    pub reading: Reading<T>,
    /// See `Reading::age_ms`.
    pub age_ms: Option<Millis>,
    /// See `Reading::is_current`.
    pub is_current: bool,
}

/// How long a message is if whole ones do not fit in one document.
const SHORT: usize = 300;

impl Overview {
    fn new(found: Vec<Found>, now_ms: Millis) -> Self {
        let computers = found.into_iter().map(|one| one.at(now_ms)).collect();
        Self { now_ms, computers }.fitting()
    }

    /// A hundred computers can each have several errors with long texts. The codes
    /// say what is wrong, so the texts make room.
    fn fitting(mut self) -> Self {
        if contract::encode(&self).is_err() {
            self.computers.iter_mut().for_each(Computer::shorten);
        }
        self
    }
}

impl Computer {
    /// Whether every value was measured by the last attempt.
    pub fn is_measured(&self) -> bool {
        fn works<T>(known: &Known<T>) -> bool {
            known.reading.last_good.is_some() && known.reading.failure.is_none()
        }
        self.error.is_none() && works(&self.cpu) && works(&self.memory) && works(&self.disk)
    }

    fn shorten(&mut self) {
        fn failure<T>(known: &mut Known<T>) -> Option<&mut Error> {
            Some(&mut known.reading.failure.as_mut()?.error)
        }
        let failures = [
            failure(&mut self.cpu),
            failure(&mut self.memory),
            failure(&mut self.disk),
        ];
        let all = failures.into_iter().chain([
            self.error.as_mut(),
            self.lost.as_mut(),
            self.history_error.as_mut(),
        ]);
        all.flatten().for_each(|e| *e = e.shortened(SHORT));
    }
}

/// One line of the list: which computer, and why it is not asked if it is not.
#[derive(Clone)]
struct Who {
    target: Option<TargetId>,
    is_here: bool,
    is_local: bool,
    refused: Option<Error>,
}

impl Who {
    /// This computer, without the name that the configuration can have for it.
    fn here() -> Self {
        Self {
            target: None,
            is_here: true,
            is_local: false,
            refused: None,
        }
    }
}

/// What was found out about one computer, without what depends on the time.
#[derive(Clone)]
struct Found {
    who: Who,
    error: Option<Error>,
    lost: Option<Error>,
    values: Observation,
    /// As it was stored last.
    history: Option<DayHistory>,
    /// What this computer told that it measured itself.
    theirs: Option<DayHistory>,
    history_error: Option<Error>,
}

impl Found {
    /// One of which nothing can be told.
    fn refused(who: Who, error: Error) -> Self {
        Self {
            who,
            error: Some(error),
            lost: None,
            values: Observation::NEVER,
            history: None,
            theirs: None,
            history_error: None,
        }
    }

    fn at(self, now: Millis) -> Computer {
        fn known<T>(reading: Reading<T>, now: Millis) -> Known<T> {
            let (age_ms, is_current) = (reading.age_ms(now), reading.is_current(now));
            Known {
                reading,
                age_ms,
                is_current,
            }
        }
        Computer {
            target: self.who.target,
            is_here: self.who.is_here,
            is_local: self.who.is_local,
            error: self.error,
            lost: self.lost,
            cpu: known(self.values.cpu, now),
            memory: known(self.values.memory, now),
            disk: known(self.values.disk, now),
            history: self.history.map(|history| match &self.theirs {
                Some(theirs) => history.with(theirs, now),
                None => history.moved_to(now),
            }),
            history_error: self.history_error,
        }
    }
}

/// This computer, and then every other target.
fn list(root: &Path, desired: &Desired) -> Result<Vec<Who>, Error> {
    // If this folder cannot be used, that is no news about any of the computers.
    Store::open_existing(root)?;
    let mut here = Who::here();
    let mut others = Vec::new();
    for (id, target) in &desired.targets {
        let refused = match (target.route.is_some(), &here.target) {
            (true, _) => None,
            (false, None) => match is_here(root, desired, id) {
                Ok(()) => {
                    here.target = Some(id.clone());
                    here.is_local = true;
                    continue;
                }
                Err(e) => Some(e),
            },
            // Without a plan or an offer, nothing says which of them it is.
            (false, Some(first)) => Some(is_here(root, desired, id).err().unwrap_or_else(|| {
                let message = format!(
                    "{first} and {id} both have transport \"local\", and {first} counts as this \
                     computer"
                );
                Error::new(ErrorCode::WrongTarget, message)
            })),
        };
        others.push(Who {
            target: Some(id.clone()),
            is_here: false,
            is_local: target.route.is_none(),
            refused,
        });
    }
    others.insert(0, here);
    Ok(others)
}

/// What was measured before. Only reads, and makes no connection.
pub fn stored(
    root: &Path,
    desired: &Desired,
    clock: impl FnOnce() -> Millis,
) -> Result<Overview, Error> {
    let list = list(root, desired)?;
    let found = list.into_iter().map(|who| look(root, who)).collect();
    Ok(Overview::new(found, clock()))
}

/// The same about this computer alone, for which it needs no configuration.
pub(crate) fn stored_here(root: &Path, clock: impl FnOnce() -> Millis) -> Result<Overview, Error> {
    Store::open_existing(root)?;
    Ok(Overview::new(vec![look(root, Who::here())], clock()))
}

/// The same about one target. With several local ones, a name says which of them it is.
pub(crate) fn stored_one(
    root: &Path,
    desired: &Desired,
    id: &TargetId,
    clock: impl FnOnce() -> Millis,
) -> Result<Overview, Error> {
    Store::open_existing(root)?;
    let is_local = target(desired, id)?.route.is_none();
    if is_local {
        is_here(root, desired, id)?;
    }
    let who = Who {
        target: Some(id.clone()),
        is_here: is_local,
        is_local,
        refused: None,
    };
    Ok(Overview::new(vec![look(root, who)], clock()))
}

fn look(root: &Path, who: Who) -> Found {
    if let Some(e) = who.refused.clone() {
        return Found::refused(who, e);
    }
    let id = who.target.as_ref().filter(|_| !who.is_here);
    let ((values, history), theirs) = match Store::open_existing(root) {
        Ok(Some(store)) => {
            let known = || (status::known(&store, id), status::history(&store, id));
            match id {
                Some(id) => {
                    let (known, theirs) = status::beside_theirs(&store, id, known);
                    (known, status::day_of(theirs))
                }
                None => (known(), None),
            }
        }
        Ok(None) => ((Ok(Observation::NEVER), Ok(DayHistory::empty(0))), None),
        Err(e) => return Found::refused(who, e),
    };
    // Each is shown if it can be, whatever is wrong with the other.
    let (values, error) = apart(values);
    let (history, history_error) = apart(history);
    Found {
        who,
        error,
        lost: None,
        values: values.unwrap_or(Observation::NEVER),
        history,
        theirs,
        history_error,
    }
}

fn apart<T>(result: Result<T, Error>) -> (Option<T>, Option<Error>) {
    match result {
        Ok(value) => (Some(value), None),
        Err(e) => (None, Some(e)),
    }
}

/// Lets all computers measure at the same time. Each answer is stored as soon as
/// it is there, and `seen` gets it then, in the order in which they come.
/// `measure` is for this computer. `limit` is for asking all others, and is a bit
/// shorter if there are many.
pub fn refresh(
    root: &Path,
    desired: &Desired,
    limit: Duration,
    measure: impl FnOnce() -> Attempt + Send,
    clock: impl Fn() -> Millis + Sync,
    mut seen: impl FnMut(&Computer),
) -> Result<Overview, Error> {
    let list = list(root, desired)?;
    allow_many_files();
    let limit = limit.saturating_sub(time_to_store(list.len()));
    let mut found = vec![None; list.len()];
    let (mut measure, clock) = (Some(measure), &clock);
    thread::scope(|threads| {
        let (send, receive) = mpsc::channel();
        for (place, who) in list.into_iter().enumerate() {
            let send = send.clone();
            let measure = if who.is_here { measure.take() } else { None };
            threads.spawn(move || {
                let one = ask(root, desired, who, limit, measure, clock);
                // The other end stays until all have come.
                let _ = send.send((place, one));
            });
        }
        drop(send);
        for (place, one) in receive {
            seen(&one.clone().at(clock()));
            found[place] = Some(one);
        }
    });
    let found = found.into_iter().flatten().collect();
    Ok(Overview::new(found, clock()))
}

/// `measure` is there for this computer only.
fn ask(
    root: &Path,
    desired: &Desired,
    who: Who,
    limit: Duration,
    measure: Option<impl FnOnce() -> Attempt>,
    clock: impl Fn() -> Millis,
) -> Found {
    let asked: Result<Refreshed, Error> = match (&who.refused, measure, &who.target) {
        (Some(_), ..) => return look(root, who),
        (None, Some(measure), _) => {
            Store::open(root).and_then(|store| status::refresh_here(&store, measure, clock))
        }
        (None, None, Some(id)) => remote::refresh(root, desired, id, limit, clock),
        (None, None, None) => return look(root, who),
    };
    match asked {
        Ok(refreshed) => {
            let (values, lost) = refreshed.status.into_known();
            Found {
                who,
                error: None,
                lost,
                values,
                history: refreshed.history,
                theirs: refreshed.theirs,
                history_error: refreshed.history_error,
            }
        }
        // It was not asked, or the answer could not be stored. What is known from
        // before is still worth showing.
        Err(e) => Found {
            error: Some(e),
            ..look(root, who)
        },
    }
}

/// What storing takes if all give up at the same moment. Each waits for the disk
/// several times, for its values, its history, its averages and why it gave none. On a Mac that
/// is about 21 ms for each computer, although they wait at the same time. A few fit in what is left
/// anyway. What a computer measured itself is not among them, because one that is silent
/// from the start did not tell it.
fn time_to_store(computers: usize) -> Duration {
    Duration::from_millis(200) * (computers / 8) as u32
}

/// Each conversation has some open files, and a Mac allows a program only 256
/// unless it asks for more. If this fails, the computers that are too many say so.
pub(crate) fn allow_many_files() {
    const ENOUGH: u64 = 2048;
    let now = getrlimit(Resource::Nofile);
    let most = now.maximum.map_or(ENOUGH, |most| most.min(ENOUGH));
    if now.current.is_some_and(|current| current < most) {
        let current = Some(most);
        let _ = setrlimit(Resource::Nofile, Rlimit { current, ..now });
    }
}
