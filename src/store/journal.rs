//! What a run did, one file per record, written before and after each step.
//! `model::History` decides what may follow; this module only keeps it.

use serde::{Deserialize, Serialize};

use super::{Lock, Store};
use crate::contract::{Message, decode, encode};
use crate::error::{Error, ErrorCode};
use crate::model::{Event, History, Millis, Record, Run, RunId};

const OPEN: &str = "open.json";
/// A command that asks nothing needs more of the ID, because a mistake would be
/// carried out at once.
const MIN_PREFIX: usize = 4;
const MIN_PREFIX_UNASKED: usize = 8;

/// Names the only run that may be unsettled.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    run: RunId,
}

impl Message for Open {
    const SCHEMA: &'static str = "fleet.open-run";
}

/// A journal in which one record cannot be used. Nothing after it was read.
#[derive(Debug)]
pub struct BrokenJournal {
    /// The number of that record.
    pub number: u32,
    /// What the records before it say.
    pub before: Option<History>,
    pub error: Error,
}

impl From<Box<BrokenJournal>> for Error {
    fn from(broken: Box<BrokenJournal>) -> Self {
        broken.error
    }
}

/// Writes the journal of one run. It borrows [`STORE_LOCK`](super::STORE_LOCK),
/// so nobody else writes.
pub struct Journal<'a> {
    store: &'a Store,
    _lock: &'a Lock,
    history: History,
}

impl<'a> Journal<'a> {
    /// Claims the ID of an authorized run and makes it the open one. After an
    /// error the run may have been claimed: read its journal to find out.
    pub fn start(store: &'a Store, lock: &'a Lock, run: Run) -> Result<Self, Error> {
        store.require(lock)?;
        let id = run.id.clone();
        if store.last_record(&id)?.is_some() {
            let message = format!("run {id} was started before");
            return Err(Error::new(ErrorCode::RunExists, message));
        }
        let record = Record {
            number: 1,
            run: id.clone(),
            at_ms: run.changed_at_ms,
            event: Event::Started(run),
        };
        let history = History::new(record.clone())?;
        // In this order a run with a journal is never open without a name.
        store.name_open_run(&id)?;
        store.write_record(&record)?;
        Ok(Self {
            store,
            _lock: lock,
            history,
        })
    }

    /// Continues a run that an earlier process started. If the name of the open
    /// run was lost, this puts it back. Another run that is open is refused.
    pub fn resume(store: &'a Store, lock: &'a Lock, id: &RunId) -> Result<Self, Error> {
        store.require(lock)?;
        let history = store.read_run(id)?.ok_or_else(|| unknown(id.as_str()))?;
        // That process may have died before its last record was durable.
        store.flush(&folder(id))?;
        if !history.run().state.is_final() {
            store.name_open_run(id)?;
        }
        Ok(Self {
            store,
            _lock: lock,
            history,
        })
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    /// Writes down one event. Only after `Ok` is it certain to last, so do not
    /// take the step that it announces after an error. `history` then tells
    /// whether the event was written.
    ///
    /// After `NotDurable`, stop: a later flush that works proves nothing about
    /// the one that failed. Another process can continue with `resume`.
    pub fn append(&mut self, event: Event, now: Millis) -> Result<(), Error> {
        let record = self.history.next(event, now);
        let mut next = self.history.clone();
        next.add(record.clone())?;
        let written = self.store.write_record(&record);
        if matches!(&written, Err(e) if e.code != ErrorCode::NotDurable) {
            return written;
        }
        self.history = next;
        if written.is_ok() && self.history.run().state.is_final() {
            // The run is settled whether or not this works. The next start
            // replaces the name if it is still there.
            if self
                .store
                .named_run()
                .is_ok_and(|open| open.as_ref() == Some(&self.history.run().id))
            {
                let _ = self.store.remove(OPEN);
            }
        }
        written
    }
}

impl Store {
    /// The run as its journal tells it, or `None` if it was never started here.
    /// This needs no lock, also while another process adds records. The last
    /// record may not be durable yet.
    pub fn read_run(&self, id: &RunId) -> Result<Option<History>, Box<BrokenJournal>> {
        let mut history = None;
        let mut number = 1;
        let Err(e) = self.read_records(id, &mut number, &mut history) else {
            return Ok(history);
        };
        let code = match e.code {
            // These say nothing about the record itself.
            ErrorCode::Internal | ErrorCode::UnsupportedVersion => e.code,
            _ => ErrorCode::DamagedJournal,
        };
        let message = format!("record {number:06} of run {id} cannot be used: {e}");
        Err(Box::new(BrokenJournal {
            number,
            before: history,
            error: self.name_file(&record_path(id, number), Error::new(code, message)),
        }))
    }

    /// Leaves the number and history where an error stopped it.
    fn read_records(
        &self,
        id: &RunId,
        number: &mut u32,
        history: &mut Option<History>,
    ) -> Result<(), Error> {
        // Looked up first. A writer adds records in order, so a gap in front of
        // a record that was already there is real.
        let last = self.last_record(id)?;
        while let Some(record) = self.read_record(id, *number)? {
            match history {
                Some(history) => history.add(record)?,
                // `add` compares all later ones with this one.
                None if record.run != *id => return Err(damaged("it belongs to another run")),
                None => *history = Some(History::new(record)?),
            }
            *number += 1;
        }
        if last.is_some_and(|last| *number <= last) {
            return Err(damaged("it is missing"));
        }
        Ok(())
    }

    /// The run that has to be finished before another can start. A journal that
    /// cannot be read counts as unsettled. Without the lock the answer can be
    /// outdated.
    pub fn unsettled_run(&self) -> Result<Option<RunId>, Error> {
        Ok(self.named_run()?.filter(|id| {
            !matches!(self.read_run(id), Ok(history)
                if history.as_ref().is_none_or(|h| h.run().state.is_final()))
        }))
    }

    /// Every run that has a journal here.
    pub fn runs(&self) -> Result<Vec<RunId>, Error> {
        let mut runs = Vec::new();
        for id in self.list("runs")?.iter().filter_map(|n| n.parse().ok()) {
            // A process can be killed between making the folder and the claim.
            if self.last_record(&id)?.is_some() {
                runs.push(id);
            }
        }
        Ok(runs)
    }

    /// Finds the only run with a journal or a plan, for this computer or another
    /// one, whose ID starts with these characters.
    pub fn find_run(&self, prefix: &str) -> Result<RunId, Error> {
        self.find_in(prefix, MIN_PREFIX, &["plans", "sent"])
    }

    /// The same for a command that can tell about an [operation](crate::operate) too.
    pub fn find_run_or_operation(&self, prefix: &str) -> Result<RunId, Error> {
        let folders = [
            "plans",
            "sent",
            "operations/plans",
            "operations/courses",
            "operations/sent",
        ];
        self.find_in(prefix, MIN_PREFIX, &folders)
    }

    /// The same for a command that asks nothing. It can also be the ID of a sync.
    pub fn find_run_or_sync(&self, prefix: &str) -> Result<RunId, Error> {
        self.find_in(prefix, MIN_PREFIX_UNASKED, &["plans", "sent", "syncs"])
    }

    fn find_in(&self, prefix: &str, min: usize, folders: &[&str]) -> Result<RunId, Error> {
        if prefix.len() < min {
            let message = format!("give at least {min} characters of the ID");
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        let mut plans = Vec::new();
        for folder in folders {
            plans.extend(self.list(folder)?);
        }
        let plans = plans.iter().filter_map(|name| name.strip_suffix(".json"));
        let mut found = self.runs()?;
        found.extend(plans.filter_map(|id| id.parse().ok()));
        found.retain(|id: &RunId| id.as_str().starts_with(prefix));
        found.sort();
        found.dedup();
        match &found[..] {
            [] => {
                let message = format!("there is no plan or journal of a run {prefix} here");
                Err(Error::new(ErrorCode::UnknownRun, message))
            }
            [_] => Ok(found.remove(0)),
            [first, second, ..] => {
                let message = format!("{prefix} can mean {first} or {second}; give more of it");
                Err(Error::new(ErrorCode::AmbiguousRun, message))
            }
        }
    }

    /// Makes this the open run, unless another one is not settled. It writes the
    /// name also if it is there: it may not be durable yet.
    fn name_open_run(&self, id: &RunId) -> Result<(), Error> {
        if let Some(open) = self.unsettled_run()?.filter(|open| open != id) {
            return Err(unfinished(&open));
        }
        if let Some(settled) = self.named_run()?.filter(|named| named != id)
            && self.last_record(&settled)?.is_some()
        {
            // Otherwise a loss of power could bring that run back to life
            // without anything that names it.
            self.flush(&folder(&settled))?;
        }
        self.replace(OPEN, &encode(&Open { run: id.clone() })?)
    }

    fn named_run(&self) -> Result<Option<RunId>, Error> {
        let Some(bytes) = self.read(OPEN)? else {
            return Ok(None);
        };
        let open: Result<Open, _> = decode(&bytes);
        open.map(|open| Some(open.run))
            .map_err(|e| self.name_file(OPEN, damaged(&self.without_a_name(&e))))
    }

    /// Only the journals can still tell which run it was.
    fn without_a_name(&self, e: &Error) -> String {
        let open =
            |id: &RunId| !matches!(self.read_run(id), Ok(Some(h)) if h.run().state.is_final());
        let open = self.runs().map(|mut runs| {
            runs.retain(open);
            let names: Vec<_> = runs.iter().map(RunId::as_str).collect();
            names.join(", ")
        });
        let open = match open.as_deref() {
            Ok("") => "every run in it is finished",
            Ok(open) => &format!("not finished: {open}"),
            Err(_) => "the runs cannot be read either",
        };
        format!("the name of the run that is not finished cannot be read: {e}; {open}")
    }

    /// `Ok` or `NotDurable` means that the record is there.
    fn write_record(&self, record: &Record) -> Result<(), Error> {
        self.create(&record_path(&record.run, record.number), &encode(record)?)
    }

    fn read_record(&self, id: &RunId, number: u32) -> Result<Option<Record>, Error> {
        let bytes = self.read(&record_path(id, number))?;
        bytes.map(|bytes| decode(&bytes)).transpose()
    }

    /// The highest number for which there is a record.
    fn last_record(&self, id: &RunId) -> Result<Option<u32>, Error> {
        let names = self.list(&folder(id))?;
        let numbers = names.iter().filter_map(|name| {
            let number = name.strip_suffix(".json").filter(|n| n.len() == 6)?;
            number.parse().ok()
        });
        Ok(numbers.max())
    }
}

fn folder(id: &RunId) -> String {
    format!("runs/{id}")
}

fn record_path(id: &RunId, number: u32) -> String {
    format!("runs/{id}/{number:06}.json")
}

/// Why nothing else can start.
pub(crate) fn unfinished(run: &RunId) -> Error {
    let message = format!("run {run} is not finished; run 'fleet reconcile {run}' first");
    Error::new(ErrorCode::UnsettledRun, message)
}

fn damaged(message: &str) -> Error {
    Error::new(ErrorCode::DamagedJournal, message)
}

fn unknown(id: &str) -> Error {
    let message = format!("there is no journal of run {id} here");
    Error::new(ErrorCode::UnknownRun, message)
}
