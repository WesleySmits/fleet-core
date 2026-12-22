//! What is known about this computer: reading it, and adding a measurement.

use serde::{Deserialize, Serialize};

use crate::contract::{self, Message};
use crate::error::{Error, ErrorCode};
use crate::model::{Attempt, BasisPoints, Millis, Observation, Reading, Usage};
use crate::store::Store;

const FILE: &str = "status/this-computer.json";

impl Message for Observation {
    const SCHEMA: &'static str = "fleet.observation";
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

/// What was measured before. Only reads.
pub fn stored(store: &Store, clock: impl FnOnce() -> Millis) -> Result<Status, Error> {
    match load(store) {
        // The clock comes after the file, or a value that another process stored
        // in between would seem to lie in the future.
        Ok(known) => Ok(Status::new(known, None, clock())),
        Err(e) if is_damage(e.code) => {
            let message = format!("{e}; 'fleet status --refresh' measures again and replaces it");
            Err(Error::new(e.code, message))
        }
        Err(e) => Err(e),
    }
}

/// Measures and stores nothing.
pub fn measured(measure: impl FnOnce() -> Attempt, clock: impl FnOnce() -> Millis) -> Status {
    let (attempt, now) = (measure(), clock());
    let mut known = Observation::NEVER;
    known.record(attempt, now);
    Status::new(known, None, now)
}

/// Measures, and adds the result to what is stored at that moment. The lock is
/// not held while measuring, so nobody has to wait for that.
pub fn refresh(
    store: &Store,
    measure: impl FnOnce() -> Attempt,
    clock: impl FnOnce() -> Millis,
) -> Result<Status, Error> {
    let attempt = measure();
    let _lock = store.lock("status")?;
    let now = clock();
    let (mut known, lost) = match load(store) {
        Ok(known) => (known, None),
        Err(e) if is_damage(e.code) => (Observation::NEVER, Some(e)),
        Err(e) => return Err(e),
    };
    known.record(attempt, now);
    store.replace(FILE, &contract::encode(&known)?)?;
    Ok(Status::new(known, lost, now))
}

fn load(store: &Store) -> Result<Observation, Error> {
    let Some(bytes) = store.read(FILE)? else {
        return Ok(Observation::NEVER);
    };
    contract::decode(&bytes)
        .map_err(|e| Error::new(e.code, format!("cannot use the stored {FILE}: {e}")))
}

/// Whether the contents are worthless to every version of Fleet. A file from a
/// newer version is not, and neither is one that could not be read just now.
fn is_damage(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::InvalidMessage
            | ErrorCode::DuplicateKey
            | ErrorCode::UnexpectedSchema
            | ErrorCode::MessageTooLarge
    )
}
