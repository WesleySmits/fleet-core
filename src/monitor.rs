//! Lets the system measure this computer now and then, without a program that keeps
//! running and only if somebody asked for it. `launchd` or `systemd` starts
//! `fleet monitor once`, which measures, stores and ends. `docs/monitor.md` has the rest.

use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fs::{AtFlags, RenameFlags, unlinkat};
use serde::{Deserialize, Serialize};

use crate::contract::Message;
use crate::error::{Error, ErrorCode};
use crate::model::{Attempt, Digest, Millis, Observation, Reading};
use crate::status;
use crate::store::{Lock, Store, dir};

#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod launchd;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod systemd;

#[cfg(target_os = "macos")]
use launchd as scheduler;
#[cfg(target_os = "linux")]
use systemd as scheduler;

/// How often the system starts a measurement.
const EVERY_S: u64 = 60;

/// Somebody else, such as an app that is open, measured so shortly before that another
/// measurement adds nothing. Less than [`EVERY_S`], or every other one would be skipped.
const RECENT_MS: Millis = 40_000;

/// The clock went on for this long while the computer did not.
const SLEPT_MS: Millis = 5_000;

/// The answer to `fleet monitor`, `fleet monitor start` and `fleet monitor stop`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Monitor {
    pub now_ms: Millis,
    pub state: MonitorState,
    pub every_ms: Millis,
    /// What the system starts, if that is known.
    pub program: Option<String>,
    /// Whether it stops when this user logs out. `None` if nobody can tell.
    pub needs_login: Option<bool>,
    /// The last attempt to measure this computer, by whatever asked for it.
    pub last_ms: Option<Millis>,
    /// Why it does not work as it should, or why the state is not known.
    pub problem: Option<Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MonitorState {
    Off,
    On,
    /// A part is missing, so nothing is certain. Both `start` and `stop` solve it.
    Incomplete,
    /// Something that Fleet did not make has its place. Fleet leaves it alone.
    Foreign,
    /// The system does not say whether it is on.
    Unknown,
}

impl Message for Monitor {
    const SCHEMA: &'static str = "fleet.monitor";
}

/// The answer to `fleet monitor once`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitorRun {
    pub outcome: MonitorOutcome,
    /// The values are stored, but something is wrong with their history.
    pub history_error: Option<Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MonitorOutcome {
    /// Also if a value could not be measured: that is stored as a failure.
    Measured,
    /// Something else measured this computer just before.
    Recent,
    /// The computer slept in the middle, so nothing was stored.
    Slept,
}

impl Message for MonitorRun {
    const SCHEMA: &'static str = "fleet.monitor-run";
}

/// What the system has to start.
#[derive(Debug)]
pub struct Job {
    pub program: PathBuf,
    /// The state folder, if it is not where the program would look by itself.
    pub root: Option<PathBuf>,
}

/// The same as text that both systems can keep.
struct Command<'a> {
    program: &'a str,
    root: Option<&'a str>,
}

impl Job {
    fn command(&self) -> Result<Command<'_>, Error> {
        Ok(Command {
            program: plain(&self.program)?,
            root: self.root.as_deref().map(plain).transpose()?,
        })
    }
}

/// Neither system can be given just any path, and each reads other characters in its own
/// way. So the ones that mean something to `systemd` are refused everywhere.
fn plain(path: &Path) -> Result<&str, Error> {
    let is_plain = |c: char| !c.is_control() && !matches!(c, '"' | '\\' | '$' | '%');
    let text = path.to_str().filter(|text| text.chars().all(is_plain));
    text.filter(|_| path.is_absolute()).ok_or_else(|| {
        let message = format!("the system cannot start something with the path {path:?}");
        Error::new(ErrorCode::InvalidValue, message)
    })
}

/// A file that tells the system what to start.
enum Place {
    Free,
    /// As Fleet wrote it, without the last line.
    Ours(String),
    Foreign,
}

/// The last line of each file says what is above it. So a file that somebody else made or
/// changed is never replaced or deleted.
fn stamp(body: &str) -> String {
    let (open, close) = scheduler::COMMENT;
    let digest = Digest::of(body.as_bytes());
    format!(
        "{open} Made by 'fleet monitor start'. Contents: {}{close}\n",
        digest.hex()
    )
}

fn place(path: &Path) -> Result<Place, Error> {
    let failed = |e: io::Error| {
        let message = format!("cannot read {}: {e}", path.display());
        Error::new(ErrorCode::Unreadable, message)
    };
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Place::Free),
        Err(e) => return Err(failed(e)),
        Ok(there) if !there.is_file() || there.len() > 64 * 1024 => return Ok(Place::Foreign),
        Ok(_) => {}
    }
    let bytes = fs::read(path).map_err(failed)?;
    let text = String::from_utf8(bytes).unwrap_or_default();
    let last = text
        .trim_end_matches('\n')
        .rfind('\n')
        .map_or(0, |at| at + 1);
    let (body, line) = text.split_at(last);
    Ok(match line == stamp(body) {
        true => Place::Ours(body.to_owned()),
        false => Place::Foreign,
    })
}

/// What is there now.
struct Found {
    state: MonitorState,
    bodies: Vec<String>,
    problem: Option<Error>,
}

fn look(home: &Path) -> Result<Found, Error> {
    let mut bodies = Vec::new();
    let paths = scheduler::places(home);
    for path in &paths {
        match place(path)? {
            Place::Free => {}
            Place::Ours(body) => bodies.push(body),
            Place::Foreign => {
                let message = format!(
                    "{} was made or changed by something else, so Fleet leaves it alone",
                    path.display()
                );
                return Ok(Found {
                    state: MonitorState::Foreign,
                    bodies: Vec::new(),
                    problem: Some(Error::new(ErrorCode::NotManaged, message)),
                });
            }
        }
    }
    let (state, problem) = match scheduler::is_scheduled() {
        Ok(true) if bodies.len() == paths.len() => (MonitorState::On, None),
        Ok(false) if bodies.is_empty() => (MonitorState::Off, None),
        Ok(_) => {
            let message = "a part of it is missing; 'fleet monitor start' repairs it, and \
                           'fleet monitor stop' removes the rest";
            let problem = Error::new(ErrorCode::MissingFile, message);
            (MonitorState::Incomplete, Some(problem))
        }
        // Without files the system has nothing to start at the next login either.
        Err(e) if bodies.is_empty() && is_absent(&e) => (MonitorState::Off, None),
        Err(e) => (MonitorState::Unknown, Some(e)),
    };
    Ok(Found {
        state,
        bodies,
        problem,
    })
}

/// There is nothing that could start it now.
fn is_absent(e: &Error) -> bool {
    matches!(e.code, ErrorCode::NotReachable | ErrorCode::NotInstalled)
}

/// Whether this computer is measured by itself. Changes nothing.
pub fn state(
    store: Option<&Store>,
    home: &Path,
    clock: impl FnOnce() -> Millis,
) -> Result<Monitor, Error> {
    let mut found = look(home)?;
    let program = found
        .bodies
        .iter()
        .find_map(|body| scheduler::program(body));
    if let (MonitorState::On, Some(program)) = (found.state, &program)
        && !Path::new(program).is_file()
    {
        let message = format!("{program} is gone; 'fleet monitor start' uses this program instead");
        found.problem = Some(Error::new(ErrorCode::MissingFile, message));
    }
    // A damaged file is a problem of `fleet status`, which says what to do about it.
    let known = store.and_then(|store| status::known(store, None).ok());
    Ok(Monitor {
        last_ms: known.as_ref().and_then(last_attempt),
        now_ms: clock(),
        state: found.state,
        every_ms: EVERY_S * 1000,
        program,
        needs_login: scheduler::needs_login(),
        problem: found.problem,
    })
}

/// Has the system measure this computer from now on. Again, it changes nothing, or
/// repairs what is missing. If it fails, nothing of it stays behind.
pub fn start(store: &Store, home: &Path, job: &Job) -> Result<(), Error> {
    let bodies = scheduler::bodies(&job.command()?);
    let _lock = lock(store)?;
    let found = look(home)?;
    match (found.state, found.problem) {
        (MonitorState::On, _) if found.bodies == bodies => return Ok(()),
        (MonitorState::Foreign | MonitorState::Unknown, Some(e)) => return Err(e),
        _ => {}
    }
    // Before anything changes, because it also tells whether the system can do it at all.
    scheduler::unschedule()?;
    let started = write(home, &bodies)
        .and_then(|()| scheduler::schedule(home))
        .and_then(|()| match scheduler::is_scheduled()? {
            true => Ok(()),
            false => {
                let message = "the system accepted it, but does not start it";
                Err(Error::new(ErrorCode::Internal, message))
            }
        });
    started.map_err(|e| {
        let undone = scheduler::unschedule().and_then(|()| clear(home));
        let rest = match undone {
            Ok(()) => "this computer is not measured by itself now".to_owned(),
            Err(e) => format!("removing it again failed too: {e}"),
        };
        Error::new(e.code, format!("{e}; {rest}"))
    })
}

/// Ends that, and removes what [`start`] made. What was measured stays.
pub fn stop(store: &Store, home: &Path) -> Result<(), Error> {
    let _lock = lock(store)?;
    let found = look(home)?;
    match (found.state, found.problem) {
        (MonitorState::Off, _) => return Ok(()),
        (MonitorState::Foreign, Some(e)) => return Err(e),
        // Nothing runs now, and without the files nothing starts later.
        (MonitorState::Unknown, Some(e)) if is_absent(&e) => {}
        (MonitorState::Unknown, Some(e)) => return Err(e),
        _ => scheduler::unschedule()?,
    }
    clear(home)
}

fn lock(store: &Store) -> Result<Lock, Error> {
    store.lock("monitor")
}

fn write(home: &Path, bodies: &[String]) -> Result<(), Error> {
    for (path, body) in scheduler::places(home).iter().zip(bodies) {
        let failed = |e: io::Error| {
            let message = format!("cannot write {}: {e}", path.display());
            Error::new(ErrorCode::Internal, message)
        };
        let (folder, name) = split(path)?;
        let flags = match place(path)? {
            Place::Free => RenameFlags::NOREPLACE,
            Place::Ours(_) => RenameFlags::empty(),
            Place::Foreign => return Err(failed(ErrorKind::AlreadyExists.into())),
        };
        let folder = dir::make_path(folder).map_err(|e| failed(e.into()))?;
        let text = format!("{body}{}", stamp(body));
        // If it is lost with the power, `fleet monitor` says that a part is missing.
        dir::publish(
            &folder,
            name,
            text.as_bytes(),
            dir::PRIVATE_FILE,
            flags,
            || Ok(()),
        )
        .map_err(failed)?;
    }
    Ok(())
}

/// Removes only files that are as Fleet wrote them.
fn clear(home: &Path) -> Result<(), Error> {
    for path in scheduler::places(home) {
        if matches!(place(&path)?, Place::Ours(_)) {
            remove(&path)?;
        }
    }
    for link in scheduler::links(home) {
        if link.is_symlink() {
            remove(&link)?;
        }
    }
    scheduler::cleared()
}

fn remove(path: &Path) -> Result<(), Error> {
    let (folder, name) = split(path)?;
    let removed = dir::open_path(folder).and_then(|folder| {
        crate::crash::point("before removing a file of the monitor");
        unlinkat(&folder, name, AtFlags::empty())?;
        crate::crash::point("after removing a file of the monitor");
        dir::sync(&folder)
    });
    removed.map_err(|e| {
        let message = format!("cannot remove {}: {e}", path.display());
        Error::new(ErrorCode::Internal, message)
    })
}

fn split(path: &Path) -> Result<(&Path, &str), Error> {
    let name = path.file_name().and_then(|name| name.to_str());
    path.parent().zip(name).ok_or_else(|| {
        let message = format!("{} is no place for a file", path.display());
        Error::new(ErrorCode::Internal, message)
    })
}

/// The newest attempt, whether it worked or not.
fn last_attempt(known: &Observation) -> Option<Millis> {
    fn last<T>(reading: &Reading<T>) -> Option<Millis> {
        let good = reading.last_good.as_ref().map(|good| good.measured_at_ms);
        good.max(reading.failure.as_ref().map(|failure| failure.failed_at_ms))
    }
    last(&known.cpu)
        .max(last(&known.memory))
        .max(last(&known.disk))
}

/// One measurement of this computer, for the system to start. It leaves out what would
/// only repeat another one, and what the computer slept through.
pub fn once(
    store: &Store,
    measure: impl FnOnce() -> Attempt,
    clock: impl Fn() -> Millis,
) -> Result<MonitorRun, Error> {
    let left_out = |outcome| {
        Ok(MonitorRun {
            outcome,
            history_error: None,
        })
    };
    // A damaged file is replaced by the measurement.
    let last = status::known(store, None).ok();
    let last = last.as_ref().and_then(last_attempt);
    let before = clock();
    // One from the future comes from before the clock was set back, and is no reason.
    let age = last.and_then(|last| before.checked_sub(last));
    if age.is_some_and(|age| age < RECENT_MS) {
        return left_out(MonitorOutcome::Recent);
    }
    // On both systems this one stands still while the computer sleeps.
    let awake = Instant::now();
    let attempt = measure();
    let passed = Duration::from_millis(clock().saturating_sub(before));
    if passed.saturating_sub(awake.elapsed()) > Duration::from_millis(SLEPT_MS) {
        return left_out(MonitorOutcome::Slept);
    }
    let stored = status::refresh(store, None, || attempt, clock)?;
    Ok(MonitorRun {
        outcome: MonitorOutcome::Measured,
        history_error: stored.history_error,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::model::{BasisPoints, Usage};

    fn attempt(at_ms: Millis) -> Attempt {
        Attempt {
            at_ms,
            cpu: BasisPoints::try_from(100),
            memory: Usage::new(1, 2),
            disk: Usage::new(1, 2),
        }
    }

    #[test]
    fn it_leaves_out_what_repeats_and_what_was_slept_through() {
        let scratch = tempfile::tempdir().unwrap();
        let store = Store::open(&scratch.path().join("fleet")).unwrap();
        let now = Cell::new(1_000_000);
        let run = |takes: Millis| {
            let measure = || {
                now.set(now.get() + takes);
                attempt(now.get())
            };
            once(&store, measure, || now.get()).unwrap().outcome
        };
        let last = || last_attempt(&status::known(&store, None).unwrap());

        assert_eq!(run(1000), MonitorOutcome::Measured);
        assert_eq!(last(), Some(1_001_000));
        now.set(1_001_000 + RECENT_MS - 1);
        assert_eq!(run(1000), MonitorOutcome::Recent);
        now.set(1_001_000 + RECENT_MS);
        assert_eq!(run(3_600_000), MonitorOutcome::Slept);
        assert_eq!(last(), Some(1_001_000), "nothing is stored about the sleep");
        assert_eq!(run(1000), MonitorOutcome::Measured);
        // The clock was set back.
        now.set(5000);
        assert_eq!(run(1000), MonitorOutcome::Measured);
    }

    #[test]
    fn a_failed_attempt_counts_as_the_last_one_too() {
        let mut known = Observation::NEVER;
        assert_eq!(last_attempt(&known), None);
        known.record(attempt(1000), 1000);
        let failed = || Error::new(ErrorCode::Internal, "no answer");
        let later = Attempt {
            cpu: Err(failed()),
            memory: Err(failed()),
            disk: Err(failed()),
            at_ms: 2000,
        };
        known.record(later, 2000);
        assert_eq!(last_attempt(&known), Some(2000));
    }

    #[test]
    fn a_path_that_a_system_would_read_in_another_way_is_refused() {
        assert!(plain(Path::new("/home/example/a b/.local/bin/fleet")).is_ok());
        for path in ["fleet", "/a%h", "/a$HOME", "/a\"b", "/a\\b", "/a\nb"] {
            assert_eq!(
                plain(Path::new(path)).unwrap_err().code,
                ErrorCode::InvalidValue,
                "{path:?}"
            );
        }
    }
}
