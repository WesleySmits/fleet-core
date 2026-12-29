//! What a controller does with another computer: pairing with it, asking how it
//! is, and changing its skills. `docs/pairing.md` and `docs/remote.md` explain it
//! for people.

mod operation;
mod run;

use std::path::Path;
use std::time::Duration;

use rustix::fs::{Access, access};

use crate::contract::{decode, encode};
use crate::error::{Error, ErrorCode};
use crate::look::{Progress, Question, Seen};
use crate::measure::about::boot;
use crate::model::{
    Attempt, Code, Desired, Enrolment, Millis, Observation, Paired, PairingId, Reading, Route,
    TargetId, fitting,
};
use crate::plan::{read_identity, target};
use crate::ssh::{PATIENCE, talk};
use crate::status::{self, Refreshed, Status};
use crate::store::Store;
use crate::worker::Client;

pub(crate) use operation::{answer, sent_operations};
pub use operation::{inspect_operation, operate, sent_operation, settle_operation};
pub use run::{
    Done, Ended, Finished, MOMENT, apply, inspect, install, install_all, plan, reconcile, rollback,
    rollback_all, sent,
};

/// The most time to connect and prove who both are, and then again for each
/// question.
pub const LIMIT: Duration = Duration::from_secs(30);

/// The most time to connect, prove who both are and measure, all together. Asking
/// how a computer is takes at most five seconds, whatever that computer does. What
/// this leaves is for ending `ssh` and for storing the outcome.
pub const STATUS_LIMIT: Duration = Duration::from_millis(4500);

/// How long `ssh` gets to end after that.
const LEAVE: Duration = Duration::from_millis(200);

fn path(id: &TargetId) -> String {
    format!("paired/{id}.json")
}

/// How to get to this target.
fn route<'a>(desired: &'a Desired, id: &TargetId) -> Result<&'a Route, Error> {
    target(desired, id)?.route.as_ref().ok_or_else(|| {
        let message = format!("{id} has transport \"local\", so there is nothing to pair with");
        Error::new(ErrorCode::WrongTarget, message)
    })
}

/// An error if [`accept`] cannot work, so that nobody types a code for nothing.
pub fn can_accept(root: &Path, desired: &Desired, id: &TargetId) -> Result<(), Error> {
    route(desired, id)?;
    Store::open_existing(root)?;
    // The folder can be missing still. Then it has to be possible to make it.
    let there = root.ancestors().find(|path| path.exists()).unwrap_or(root);
    access(there, Access::WRITE_OK | Access::EXEC_OK).map_err(|e| {
        let message = format!("a pairing cannot be stored in {}: {e}", there.display());
        Error::new(ErrorCode::Internal, message)
    })
}

/// Pairs with this target, which has to be exactly what the configuration says.
/// Stores nothing before that is certain.
pub fn accept(
    root: &Path,
    desired: &Desired,
    id: &TargetId,
    code: &Code,
    limit: Duration,
) -> Result<Enrolment, Error> {
    let name = name(root)?;
    let paired = talk(route(desired, id)?, limit, PATIENCE, |connection| {
        let (mut client, welcome) = Client::connect(connection, connection)?;
        client.pair(&welcome, &name, code)
    })?;
    let checked = paired
        .enrolment
        .check(id, &desired.owner, target(desired, id)?);
    let one_sided = |e: Error, here: &str| {
        let next = match e.code {
            // It can be here already, and then `fleet add` finds it and replaces nothing. Or
            // only what was known of that computer is gone, which comes first.
            ErrorCode::NotDurable => {
                "That computer has the new pairing. Whether this one has it too, and keeps it, is \
                 not certain. 'fleet pair revoke' there ends it"
                    .to_owned()
            }
            _ => format!(
                "{here}, but that computer has a pairing now that nobody uses. Make a new offer \
                 there or run 'fleet add {id}' here, which replaces it, or run 'fleet pair \
                 revoke' there"
            ),
        };
        Error::new(e.code, format!("{e}. {next}"))
    };
    checked.map_err(|e| one_sided(e, "Nothing was stored here"))?;
    keep(root, id, &paired).map_err(|e| one_sided(e, "The pairing could not be stored here"))?;
    Ok(paired.enrolment)
}

fn keep(root: &Path, id: &TargetId, paired: &Paired) -> Result<(), Error> {
    let store = Store::open(root)?;
    // Under the same name there can have been another computer. An answer of that
    // one can still be on its way, so the lock stays until the pairing is new.
    let _lock = status::forget(&store, id)?;
    store.replace(&path(id), &encode(paired)?)
}

/// The name of this computer for people, and what no other computer has: the ID of this
/// installation, or as long as there is none, that of the time since the computer started.
pub fn this_computer(root: &Path) -> Result<(TargetId, String), Error> {
    let known = Store::open_existing(root)?.map(|store| read_identity(&store));
    match known.transpose()?.flatten() {
        Some(identity) => Ok((identity.target, identity.instance.to_string())),
        None => Ok((name(root)?, boot()?)),
    }
}

/// The ID of the installation of Fleet that this one is paired with under this name.
pub fn that_computer(root: &Path, id: &TargetId) -> Result<String, Error> {
    let store = Store::open_existing(root)?.ok_or_else(|| unknown(id))?;
    let (paired, _) = paired(&store, id)?;
    Ok(paired.enrolment.target.instance.to_string())
}

/// How this computer calls itself to another one: its name as a target, or else
/// that of the system. Only for people.
fn name(root: &Path) -> Result<TargetId, Error> {
    let known = Store::open_existing(root)?.map(|store| read_identity(&store));
    if let Some(identity) = known.transpose()?.flatten() {
        return Ok(identity.target);
    }
    system_name().or_else(|_| "controller".parse())
}

/// What the system calls this computer, as the name of a target.
pub(crate) fn system_name() -> Result<TargetId, Error> {
    let system = rustix::system::uname();
    name_from(&system.nodename().to_string_lossy())
}

/// The first part of a host name, as the name of a target.
pub(crate) fn name_from(host: &str) -> Result<TargetId, Error> {
    fitting(host.split('.').next().unwrap_or_default()).parse()
}

/// What this computer agreed on with this target, if it has a pairing that can be read.
pub(crate) fn enrolled(root: &Path, id: &TargetId) -> Option<Enrolment> {
    let store = Store::open_existing(root).ok().flatten()?;
    let (paired, _) = paired(&store, id).ok()?;
    Some(paired.enrolment)
}

/// Whether both sides can prove that they have the pairing, and it is about what the
/// configuration says. An error if there is no answer.
pub(crate) fn knows(root: &Path, desired: &Desired, id: &TargetId) -> Result<bool, Error> {
    let route = route(desired, id)?;
    let store = Store::open_existing(root)?;
    let Some((paired, _)) = store.and_then(|store| known(&store, desired, id).ok()) else {
        return Ok(false);
    };
    let answer = talk(route, LIMIT, PATIENCE, |connection| {
        Client::open(connection, connection, &paired).map(|_| ())
    });
    match answer {
        Ok(()) => Ok(true),
        Err(e) if matches!(e.code, ErrorCode::NotPaired | ErrorCode::WrongTarget) => Ok(false),
        Err(e) => Err(e),
    }
}

/// What was measured before, without a connection.
pub fn stored(
    root: &Path,
    desired: &Desired,
    id: &TargetId,
    clock: impl FnOnce() -> Millis,
) -> Result<Status, Error> {
    route(desired, id)?;
    match Store::open_existing(root)? {
        Some(store) => status::stored(&store, Some(id), clock),
        None => Ok(Status::new(Observation::NEVER, None, clock())),
    }
}

/// Lets this target measure itself, and stores the answer. A target that gives
/// none within `limit` is a failed attempt, like a measurement here that fails.
pub fn refresh(
    root: &Path,
    desired: &Desired,
    id: &TargetId,
    limit: Duration,
    clock: impl Fn() -> Millis,
) -> Result<Refreshed, Error> {
    let route = route(desired, id)?;
    let store = Store::open_existing(root)?.ok_or_else(|| unknown(id))?;
    let (paired, bytes) = known(&store, desired, id)?;

    let still_paired = || {
        if store.read(&path(id))?.as_ref() == Some(&bytes) {
            return Ok(());
        }
        let message = format!(
            "the pairing with {id} changed in the meantime, so the answer was not stored; \
             try again"
        );
        Err(Error::new(ErrorCode::Busy, message))
    };
    // The moment before the question, on the clock of this computer. So a value is
    // never older than it seems, whatever the clock there says.
    let at = clock();
    let keep = |answer| {
        status::refresh_if(
            &store,
            Some(id),
            || attempt(answer, at),
            still_paired,
            &clock,
        )
    };
    let (id, pairing) = (&paired.enrolment.target.id, &paired.enrolment.pairing);
    let (mut kept, mut asked, mut answered_ms) = (None, None, 0);
    let told = talk(route, limit, LEAVE, |connection| {
        let (mut client, _) = Client::open(connection, connection, &paired)?;
        let status = client.observe()?;
        // At once, so nobody waits for the rest and nothing that goes wrong there matters.
        let is_kept = kept.insert(keep(Ok(status))).is_ok();
        if !is_kept {
            return Ok(None);
        }
        // It can have measured itself while nobody here asked.
        asked = status::ask_theirs(&store, (id, pairing), still_paired, &clock).transpose();
        let Some(Ok(_)) = &asked else {
            return Ok(None);
        };
        let answer = client.look(&Question::History, |_| ());
        answered_ms = clock();
        answer.map(Some)
    });
    let told = told.map_err(|e| advise(id, e));
    match (kept, told) {
        (Some(kept), told) => {
            let mut kept = kept?;
            let stored = match asked {
                Some(Ok(asked)) => {
                    let answer = told.and_then(|seen| match seen {
                        Some(Seen::History(own)) => Ok(*own),
                        _ => Err(Error::new(ErrorCode::InvalidMessage, "this is no history")),
                    });
                    status::keep_theirs(&store, id, answer, (&asked, answered_ms), still_paired)
                }
                Some(Err(e)) => Err(e),
                None => Ok(()),
            };
            if let Err(e) = stored {
                let what = match e.code {
                    ErrorCode::NotDurable => "may not survive a loss of power",
                    _ => "could not be stored",
                };
                let message = format!("what {id} measured itself {what}: {e}");
                let error = Error::new(e.code, message);
                kept.history_error = kept.history_error.or(Some(error));
            }
            kept.theirs = status::day_from(&store, id, pairing);
            Ok(kept)
        }
        (None, told) => {
            let nothing = Error::new(ErrorCode::InvalidMessage, "no measurement");
            let mut kept = keep(told.and(Err(nothing)))?;
            kept.theirs = status::day_from(&store, id, pairing);
            Ok(kept)
        }
    }
}

/// The pairing that this computer has under this name, if any.
pub(crate) fn pairing(store: &Store, id: &TargetId) -> Result<Option<PairingId>, Error> {
    let Some(bytes) = store.read(&path(id))? else {
        return Ok(None);
    };
    Ok(Some(decode::<Paired>(&bytes)?.enrolment.pairing))
}

/// Lets this target look at something, and stores nothing here. For a question that
/// is slow it gets `limit` again each time that it says how far it is. If this ends,
/// the looking there ends at the next moment that it wants to say something.
pub fn look(
    root: &Path,
    desired: &Desired,
    id: &TargetId,
    question: &Question,
    limit: Duration,
    mut show: impl FnMut(Progress),
) -> Result<Seen, Error> {
    let route = route(desired, id)?;
    let store = Store::open_existing(root)?.ok_or_else(|| unknown(id))?;
    let (paired, _) = known(&store, desired, id)?;
    let answer = talk(route, limit, PATIENCE, |connection| {
        let (mut client, _) = Client::open(connection, connection, &paired)?;
        connection.more_time();
        client.look(question, |progress| {
            if question.is_slow() {
                connection.more_time();
            }
            show(progress);
        })
    });
    answer.map_err(|e| advise(id, e))
}

/// The pairing with this target, which has to be what the configuration is about
/// still, and how it is stored.
fn known(store: &Store, desired: &Desired, id: &TargetId) -> Result<(Paired, Vec<u8>), Error> {
    let (paired, bytes) = paired(store, id)?;
    let checked = paired
        .enrolment
        .check(id, &desired.owner, target(desired, id)?);
    checked.map_err(|e| again(id, e))?;
    Ok((paired, bytes))
}

fn paired(store: &Store, id: &TargetId) -> Result<(Paired, Vec<u8>), Error> {
    let bytes = store.read(&path(id))?.ok_or_else(|| unknown(id))?;
    let paired = decode(&bytes).map_err(|e| {
        let message = format!("cannot use the stored {}: {e}", store.at(&path(id)));
        again(id, Error::new(e.code, message))
    })?;
    Ok((paired, bytes))
}

fn unknown(id: &TargetId) -> Error {
    let message = format!("this computer is not paired with {id}");
    again(id, Error::new(ErrorCode::NotPaired, message))
}

fn again(id: &TargetId, e: Error) -> Error {
    let message = format!(
        "{e}; to pair again, run 'fleet add {id}' here, or 'fleet pair offer' there and 'fleet \
         pair accept {id}' here"
    );
    Error::new(e.code, message)
}

/// For an error of a conversation.
fn advise(id: &TargetId, e: Error) -> Error {
    match e.code {
        ErrorCode::NotPaired | ErrorCode::WrongTarget => again(id, e),
        _ => e,
    }
}

/// The values that another computer measured just now.
fn attempt(answer: Result<Status, Error>, at_ms: Millis) -> Attempt {
    fn value<T>(reading: Reading<T>) -> Result<T, Error> {
        match (reading.last_good, reading.failure) {
            (Some(good), None) => Ok(good.value),
            (_, Some(failure)) => Err(failure.error),
            (None, None) => {
                let message = "the computer there says nothing about this";
                Err(Error::new(ErrorCode::InvalidMessage, message))
            }
        }
    }
    match answer {
        Ok(status) => Attempt {
            at_ms,
            cpu: value(status.cpu.reading),
            memory: value(status.memory.reading),
            disk: value(status.disk.reading),
        },
        Err(e) => Attempt {
            at_ms,
            cpu: Err(e.clone()),
            memory: Err(e.clone()),
            disk: Err(e),
        },
    }
}
