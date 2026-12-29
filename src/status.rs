//! What is known about a computer: reading it, and adding a measurement.

mod theirs;

use serde::{Deserialize, Serialize};

use crate::contract::{self, Message, Version};
use crate::error::{Error, ErrorCode};
use crate::model::{
    Attempt, Averages, BasisPoints, DayHistory, Failed, Gaps, Millis, Observation, Reading, Series,
    Sleep, Slept, TargetId, Usage,
};
use crate::store::{Lock, Store};

pub use theirs::{FromThere, OwnHistory};
use theirs::{Theirs, theirs_file};
pub(crate) use theirs::{ask_theirs, beside_theirs, day_from, day_of, keep_theirs, own};

/// Where the values of this computer are, or those of another one. That has a
/// folder of its own, because a target can have any name.
fn file(target: Option<&TargetId>) -> String {
    match target {
        None => "status/this-computer.json".into(),
        Some(id) => format!("status/targets/{id}.json"),
    }
}

/// The last day of the same computer. A file of its own, so that showing the
/// values does not have to read it.
fn history_file(target: Option<&TargetId>) -> String {
    match target {
        None => "history/this-computer.json".into(),
        Some(id) => format!("history/targets/{id}.json"),
    }
}

/// What the day does not say. A file of its own too, because an older Fleet still adds
/// to the day, and would leave it alone if there were more in it.
fn averages_file(target: Option<&TargetId>) -> String {
    match target {
        None => "averages/this-computer.json".into(),
        Some(id) => format!("averages/targets/{id}.json"),
    }
}

/// Why values are missing in the day. Apart from it for the same reason.
fn gaps_file(target: Option<&TargetId>) -> String {
    match target {
        None => "gaps/this-computer.json".into(),
        Some(id) => format!("gaps/targets/{id}.json"),
    }
}

/// Whoever changes one of these files holds this lock. Each computer has its own,
/// because writing waits for the disk, and a hundred that wait for each other as
/// well would take seconds.
fn lock(store: &Store, target: Option<&TargetId>) -> Result<Lock, Error> {
    match target {
        None => store.lock("status"),
        Some(id) => store.lock(&format!("status-{id}")),
    }
}

impl Message for Observation {
    const SCHEMA: &'static str = "fleet.observation";
}

impl Message for DayHistory {
    const SCHEMA: &'static str = "fleet.history";
}

impl Message for Averages {
    const SCHEMA: &'static str = "fleet.averages";
}

impl Message for Gaps {
    const SCHEMA: &'static str = "fleet.gaps";
}

/// The answer to `fleet status --history`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusHistory {
    /// The time on the clock when this was made.
    pub now_ms: Millis,
    /// Since when averages, moments and minutes are kept. `None` if nothing is.
    pub since_ms: Option<Millis>,
    /// 96 steps of 15 minutes.
    pub day: Series,
    /// 60 steps of a minute.
    pub hour: Series,
    /// What of this the other computer measured itself. `None` for this computer, for
    /// one that was not asked yet, and without the pairing that it was told in, unless what it
    /// told cannot be read.
    pub from_there: Option<FromThere>,
    /// Why attempts from here gave no value in the last day, from old to new.
    pub failures: Vec<Failed>,
    /// When the computer slept in the last day, from old to new, as far as it counted that
    /// itself.
    pub slept: Vec<Slept>,
}

impl Message for StatusHistory {
    const SCHEMA: &'static str = "fleet.status-history";
    /// 1.1 added `from_there`. 1.2: `failures`, also in that, and `slept`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl StatusHistory {
    pub fn new(averages: &Averages, day: &DayHistory, now_ms: Millis) -> Self {
        let (since_ms, day, hour) = averages.shown(day, now_ms);
        Self {
            now_ms,
            since_ms,
            day,
            hour,
            from_there: None,
            failures: Vec::new(),
            slept: Vec::new(),
        }
    }

    fn add(&mut self, theirs: Theirs) {
        let (mut since_ms, mut failures) = (None, Vec::new());
        if let Some(own) = &theirs.own {
            (failures, self.slept) = own.gaps_shown(self.now_ms);
            let (since, day, hour) = own.shown(self.now_ms);
            self.day.add_all(&day);
            self.hour.add_all(&hour);
            // By now all of it can be too old.
            let since = since.filter(|_| !day.is_empty());
            self.since_ms = self.since_ms.into_iter().chain(since).min();
            since_ms = since;
        }
        self.from_there = Some(FromThere {
            read_ms: theirs.read_ms,
            since_ms,
            error: theirs.error,
            failures,
        });
    }
}

/// The answer to `fleet status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    /// The time on the clock when this was made.
    pub now_ms: Millis,
    /// Why the values from before this measurement are gone.
    pub lost: Option<Error>,
    pub cpu: Shown<BasisPoints>,
    pub memory: Shown<Usage>,
    pub disk: Shown<Usage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shown<T> {
    pub reading: Reading<T>,
    /// See `Reading::age_ms`.
    pub age_ms: Option<Millis>,
}

impl Message for Status {
    const SCHEMA: &'static str = "fleet.status";
}

impl Status {
    pub fn new(known: Observation, lost: Option<Error>, now_ms: Millis) -> Self {
        fn shown<T>(reading: Reading<T>, now: Millis) -> Shown<T> {
            let age_ms = reading.age_ms(now);
            Shown { reading, age_ms }
        }
        Self {
            now_ms,
            lost,
            cpu: shown(known.cpu, now_ms),
            memory: shown(known.memory, now_ms),
            disk: shown(known.disk, now_ms),
        }
    }

    /// What is known, without what depends on the time, and why older values are
    /// gone.
    pub(crate) fn into_known(self) -> (Observation, Option<Error>) {
        let known = Observation {
            cpu: self.cpu.reading,
            memory: self.memory.reading,
            disk: self.disk.reading,
        };
        (known, self.lost)
    }

    pub fn is_empty(&self) -> bool {
        self.cpu.reading == Reading::NEVER
            && self.memory.reading == Reading::NEVER
            && self.disk.reading == Reading::NEVER
    }

    /// Whether the newest attempt failed for at least one of the values.
    pub fn has_failure(&self) -> bool {
        self.cpu.reading.failure.is_some()
            || self.memory.reading.failure.is_some()
            || self.disk.reading.failure.is_some()
    }
}

/// What was measured before, of this computer or of another one. Only reads.
pub fn stored(
    store: &Store,
    target: Option<&TargetId>,
    clock: impl FnOnce() -> Millis,
) -> Result<Status, Error> {
    let known = known(store, target)?;
    // The clock comes after the file, or a value that another process stored in
    // between would seem to lie in the future.
    Ok(Status::new(known, None, clock()))
}

/// The same without the time.
pub(crate) fn known(store: &Store, target: Option<&TargetId>) -> Result<Observation, Error> {
    let known = load(store, &file(target)).map_err(|e| advise(target, e))?;
    Ok(known.unwrap_or(Observation::NEVER))
}

/// The history of the same computer as it was stored last, so its end can be long
/// ago. If nobody ever measured, it is empty. An error says nothing about the values.
pub fn history(store: &Store, target: Option<&TargetId>) -> Result<DayHistory, Error> {
    let known = load(store, &history_file(target)).map_err(|e| advise(target, e))?;
    Ok(known.unwrap_or_else(|| DayHistory::empty(0)))
}

/// The same with averages, moments and the last hour. Only reads.
pub fn detailed(
    store: &Store,
    target: Option<&TargetId>,
    clock: impl FnOnce() -> Millis,
) -> Result<StatusHistory, Error> {
    let (known, theirs) = match target {
        Some(id) => beside_theirs(store, id, || all_of(store, target)),
        None => (all_of(store, target), Ok(None)),
    };
    let (averages, day, gaps) = known?;
    let now_ms = clock();
    let averages = averages.unwrap_or_else(|| Averages::empty(now_ms));
    let mut history = StatusHistory::new(&averages, &day, now_ms);
    (history.failures, history.slept) = gaps.of(&day).shown(now_ms, now_ms);
    match theirs {
        Ok(Some(theirs)) => history.add(theirs),
        Err(e) => {
            history.from_there = Some(FromThere {
                read_ms: None,
                since_ms: None,
                error: Some(e),
                failures: Vec::new(),
            });
        }
        Ok(None) => {}
    }
    Ok(history)
}

/// The averages, the day and the reasons for its gaps, as they are stored.
fn all_of(
    store: &Store,
    target: Option<&TargetId>,
) -> Result<(Option<Averages>, DayHistory, Gaps), Error> {
    // In the other order a refresh in between could make the day seem to lack
    // something, because it stores the day first.
    let gaps: Option<Gaps> = load(store, &gaps_file(target)).map_err(|e| advise(target, e))?;
    let averages = load(store, &averages_file(target)).map_err(|e| advise(target, e))?;
    let day = history(store, target)?;
    // Last, because somebody can pair again meanwhile. A day of the new pairing is then never put
    // together with reasons of the one before.
    let pairing = target.map_or(Ok(None), |id| crate::remote::pairing(store, id));
    let gaps = gaps.filter(|gaps| pairing.is_ok_and(|pairing| gaps.is_over(pairing.as_ref())));
    Ok((averages, day, gaps.unwrap_or_default()))
}

/// Says how to get rid of a damaged file.
fn advise(target: Option<&TargetId>, e: Error) -> Error {
    if !is_damage(e.code) {
        return e;
    }
    let which = target.map_or(String::new(), |id| format!(" --target {id}"));
    let message = format!("{e}; 'fleet status{which} --refresh' measures again and replaces it");
    Error::new(e.code, message)
}

/// Measures and stores nothing.
pub fn measured(measure: impl FnOnce() -> Attempt, clock: impl FnOnce() -> Millis) -> Status {
    let (attempt, now) = (measure(), clock());
    let mut known = Observation::NEVER;
    known.record(attempt, now);
    Status::new(known, None, now)
}

/// Something measured this computer so shortly before that another measurement adds
/// nothing. Less than the time between two of `fleet monitor`.
const RECENT_MS: Millis = 40_000;

/// The last attempt, whether it worked or not.
pub(crate) fn last_attempt(known: &Observation) -> Option<Millis> {
    fn last<T>(reading: &Reading<T>) -> Option<Millis> {
        // A failure that is still there came after the value.
        let failed = reading.failure.as_ref().map(|failure| failure.failed_at_ms);
        failed.or(reading.last_good.as_ref().map(|good| good.measured_at_ms))
    }
    last(&known.cpu)
        .max(last(&known.memory))
        .max(last(&known.disk))
}

/// Whether something measured this computer shortly before.
pub(crate) fn is_recent(known: &Observation, now: Millis) -> bool {
    // One from the future comes from before the clock was set back, and is no reason.
    let age = last_attempt(known).and_then(|last| now.checked_sub(last));
    age.is_some_and(|age| age < RECENT_MS)
}

/// Waits until nothing else measures this computer. Also tells whether this had to wait
/// for one that then stored everything. Whoever stores everything, or leaves its own
/// measurement out because of that one, has to say so with [`Lock::set_done`].
pub(crate) fn turn(store: &Store) -> Result<(Lock, bool), Error> {
    const NAME: &str = "measure";
    let (lock, had_to_wait) = match store.try_lock(NAME) {
        Err(e) if e.code == ErrorCode::Busy => (store.lock(NAME)?, true),
        lock => (lock?, false),
    };
    let is_done = lock.is_done()?;
    lock.set_done(false)?;
    Ok((lock, had_to_wait && is_done))
}

/// Measures this computer, or uses what something else just did while this waited for it.
pub fn refresh_here(
    store: &Store,
    measure: impl FnOnce() -> Attempt,
    clock: impl Fn() -> Millis,
) -> Result<Refreshed, Error> {
    let (turn, is_done) = turn(store)?;
    let refreshed = match is_done.then(|| shared(store, clock())).flatten() {
        Some(shared) => shared,
        None => refresh(store, None, measure, clock)?,
    };
    turn.set_done(refreshed.is_done)?;
    Ok(refreshed)
}

/// Nothing if the computer slept since, or if a file cannot be used.
fn shared(store: &Store, now: Millis) -> Option<Refreshed> {
    let known = known(store, None).ok()?;
    let history = history(store, None).ok()?;
    is_recent(&known, now).then(|| Refreshed {
        status: Status::new(known, None, now),
        history: Some(history),
        theirs: None,
        history_error: None,
        is_done: true,
    })
}

/// What a refresh stored.
#[derive(Debug)]
pub struct Refreshed {
    pub status: Status,
    /// The history as it is stored now. `None` if it cannot be used.
    pub history: Option<DayHistory>,
    /// What another computer measured itself, as it told last.
    pub(crate) theirs: Option<DayHistory>,
    /// Why there is no history, why it lacks this attempt or can still lose it, or
    /// why it started again. If nothing is wrong with it, the same about its averages.
    /// The values are stored and right all the same.
    pub history_error: Option<Error>,
    /// Whether this attempt is in everything that is stored. It is not if the clock was set
    /// back before it could be stored.
    pub(crate) is_done: bool,
}

/// Measures, and adds the result to what is stored at that moment. The lock is
/// not held while measuring, so nobody has to wait for that.
pub fn refresh(
    store: &Store,
    target: Option<&TargetId>,
    measure: impl FnOnce() -> Attempt,
    clock: impl FnOnce() -> Millis,
) -> Result<Refreshed, Error> {
    refresh_if(store, target, measure, || Ok(()), clock)
}

/// The same, but stores nothing if `still_right` gives an error after the
/// measurement. It is asked under the lock that [`forget`] takes.
pub(crate) fn refresh_if(
    store: &Store,
    target: Option<&TargetId>,
    measure: impl FnOnce() -> Attempt,
    still_right: impl FnOnce() -> Result<(), Error>,
    clock: impl FnOnce() -> Millis,
) -> Result<Refreshed, Error> {
    // Only of this computer. What another one counted comes with its own history.
    let (attempt, sleep) = match target {
        None => crate::measure::with_sleep(measure),
        Some(_) => (measure(), None),
    };
    let _lock = lock(store, target)?;
    still_right()?;
    let now = clock();
    let file = file(target);
    let (known, lost) = usable(load(store, &file))?;
    let mut known = known.unwrap_or(Observation::NEVER);
    known.record(attempt.clone(), now);
    store.replace(&file, &contract::encode(&known)?)?;
    // After the values, because whatever is wrong with the history may not keep
    // those from being stored.
    let (history, mut history_error) = add(
        store,
        &history_file(target),
        "the history of the last day",
        |known| known,
        || DayHistory::empty(now),
        |history| history.record(&attempt, now),
    );
    // What is not in the day may not be in the averages either.
    let is_kept = history_error.as_ref().is_none_or(|e| is_damage(e.code));
    if let Some(day) = history.as_ref().filter(|_| is_kept) {
        let (_, error) = add(
            store,
            &averages_file(target),
            "the file with averages of the last day",
            |known: Option<Averages>| known.filter(|known| known.belongs_to(day, now)),
            || Averages::empty(now),
            |averages| averages.record(&attempt, now),
        );
        history_error =
            history_error
                .or(error)
                .or(explain(store, target, &attempt, sleep, (day, now)));
    }
    // The values can hold an attempt from the future, but the history leaves it out.
    let is_last = last_attempt(&known) == Some(attempt.at_ms) && is_recent(&known, now);
    let is_done = history_error.is_none() && is_last;
    Ok(Refreshed {
        is_done,
        status: Status::new(known, lost, now),
        history,
        theirs: None,
        history_error,
    })
}

/// Adds why this attempt lacks something. Most attempts at another computer lack nothing, and
/// then there is nothing to store. Gives what went wrong.
fn explain(
    store: &Store,
    target: Option<&TargetId>,
    attempt: &Attempt,
    sleep: Option<Sleep>,
    (day, now): (&DayHistory, Millis),
) -> Option<Error> {
    let file = gaps_file(target);
    if sleep.is_none() && !attempt.has_failure() {
        let stored = load::<Gaps>(store, &file);
        // A damaged one is replaced below.
        if !stored.is_err_and(|e| is_damage(e.code)) {
            return None;
        }
    }
    let pairing = match target.map(|id| crate::remote::pairing(store, id)) {
        Some(Err(e)) => return Some(e),
        pairing => pairing.and_then(Result::ok).flatten(),
    };
    let (_, error) = add(
        store,
        &file,
        "the file with what failed in the last day",
        |known: Option<Gaps>| {
            let known = known.filter(|known| known.is_over(pairing.as_ref()));
            known.map(|known| known.of(day))
        },
        || Gaps::over(pairing.clone()),
        |gaps| gaps.record(attempt, sleep, now),
    );
    error
}

/// Adds an attempt to a stored history, whose `name` is for people. Gives what is known
/// afterwards, and what went wrong, see [`Refreshed`].
fn add<T: Message + Clone>(
    store: &Store,
    file: &str,
    name: &str,
    still_right: impl FnOnce(Option<T>) -> Option<T>,
    empty: impl FnOnce() -> T,
    record: impl FnOnce(&mut T),
) -> (Option<T>, Option<Error>) {
    let problem = |code, what: &str| Some(Error::new(code, format!("{name} {what}")));
    let (known, damage) = match usable(load(store, file).map(still_right)) {
        Ok(found) => found,
        Err(e) => {
            let what = format!("did not get this measurement: {e}");
            return (None, problem(e.code, &what));
        }
    };
    let before = known.unwrap_or_else(empty);
    let mut history = before.clone();
    record(&mut history);
    let stored = contract::encode(&history).and_then(|bytes| store.replace(file, &bytes));
    match (stored, damage) {
        (Ok(()), None) => (Some(history), None),
        (Ok(()), Some(damage)) => {
            let what = format!("was damaged and starts again: {damage}");
            (Some(history), problem(damage.code, &what))
        }
        // The new history is there.
        (Err(e), None) if e.code == ErrorCode::NotDurable => {
            let what = format!("may lose this measurement: {e}");
            (Some(history), problem(e.code, &what))
        }
        (Err(e), Some(damage)) if e.code == ErrorCode::NotDurable => {
            let what = format!(
                "was damaged and starts again, which may not survive a loss of power: {damage}"
            );
            (Some(history), problem(damage.code, &what))
        }
        (Err(e), None) => {
            let what = format!("did not get this measurement: {e}");
            (Some(before), problem(e.code, &what))
        }
        (Err(e), Some(_)) => {
            let what = format!("was damaged, and a new one could not be stored: {e}");
            (None, problem(e.code, &what))
        }
    }
}

/// For a new measurement a damaged file is as good as none. The error says that
/// its contents are gone.
pub(crate) fn usable<T>(
    loaded: Result<Option<T>, Error>,
) -> Result<(Option<T>, Option<Error>), Error> {
    match loaded {
        Err(e) if is_damage(e.code) => Ok((None, Some(e))),
        loaded => Ok((loaded?, None)),
    }
}

/// Forgets what is stored about another computer. No measurement is stored until
/// the lock is dropped.
pub(crate) fn forget(store: &Store, target: &TargetId) -> Result<Lock, Error> {
    let lock = lock(store, Some(target))?;
    store.remove(&file(Some(target)))?;
    store.remove(&history_file(Some(target)))?;
    store.remove(&averages_file(Some(target)))?;
    store.remove(&gaps_file(Some(target)))?;
    store.remove(&theirs_file(target))?;
    Ok(lock)
}

/// `None` if there is no such file.
pub(crate) fn load<T: Message>(store: &Store, file: &str) -> Result<Option<T>, Error> {
    let Some(bytes) = store.read(file)? else {
        return Ok(None);
    };
    contract::decode(&bytes)
        .map(Some)
        .map_err(|e| Error::new(e.code, format!("cannot use the stored {file}: {e}")))
}

/// Whether the contents are worthless to every version of Fleet. A file from a
/// newer version is not, and neither is one that could not be read just now.
pub(crate) fn is_damage(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::InvalidMessage
            | ErrorCode::DuplicateKey
            | ErrorCode::UnexpectedSchema
            | ErrorCode::MessageTooLarge
    )
}
