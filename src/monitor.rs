//! Lets the system measure this computer now and then, without a program that keeps
//! running and only if somebody asked for it. `launchd` or `systemd` starts
//! `fleet monitor once`, which measures, stores and ends. `docs/monitor.md` has the rest.

use std::cell::Cell;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rustix::fd::OwnedFd;
use rustix::fs::{AtFlags, FlockOperation, RenameFlags, flock, unlinkat};
use rustix::io::retry_on_intr;
use rustix::time::{ClockId, clock_gettime};
use serde::{Deserialize, Serialize};

use crate::contract::Message;
use crate::error::{Error, ErrorCode};
use crate::failure::{Began, Failure, foremost};
use crate::model::{Attempt, Digest, Millis};
use crate::status;
use crate::store::{Store, dir, not_durable};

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

/// Shorter is only the time between reading two clocks.
const SLEPT: Duration = Duration::from_secs(1);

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
    /// The state folder. The system can have other variables than who starts this.
    pub root: PathBuf,
}

/// The same as text that both systems can keep.
struct Command<'a> {
    program: &'a str,
    root: &'a str,
}

impl Job {
    fn command(&self) -> Result<Command<'_>, Error> {
        Ok(Command {
            program: plain(&self.program)?,
            root: plain(&self.root)?,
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

/// Whether both paths are the same place, also if nothing is there any more.
fn is_same(one: &Path, other: &Path) -> bool {
    let real = |path: &Path| {
        Some((
            path.parent()?.canonicalize().ok()?,
            path.file_name()?.to_owned(),
        ))
    };
    one == other || real(one).is_some_and(|one| Some(one) == real(other))
}

/// The system knows a job with the name of Fleet, but from another file.
fn not_ours(from: &str) -> Error {
    let message = format!(
        "the system already has something with this name from {from}, so Fleet leaves it alone"
    );
    Error::new(ErrorCode::NotManaged, message)
}

/// Whether the system starts it, now and after the next login.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(target_os = "macos", allow(dead_code))]
enum Scheduled {
    No,
    /// Only one of the two.
    Partly,
    Yes,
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
    let is_empty = bodies.is_empty() && links(home).is_empty();
    let (state, problem) = match scheduler::scheduled(home) {
        Ok(Scheduled::Yes) if bodies.len() == paths.len() => (MonitorState::On, None),
        Ok(Scheduled::No) if is_empty => (MonitorState::Off, None),
        Ok(_) => {
            let message = "a part of it is missing; 'fleet monitor start' repairs it, and \
                           'fleet monitor stop' removes the rest";
            let problem = Error::new(ErrorCode::MissingFile, message);
            (MonitorState::Incomplete, Some(problem))
        }
        // Without files the system has nothing to start at the next login either.
        Err(e) if is_empty && is_absent(&e) => (MonitorState::Off, None),
        Err(e) if e.code == ErrorCode::NotManaged => (MonitorState::Foreign, Some(e)),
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
        last_ms: known.as_ref().and_then(status::last_attempt),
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
pub fn start(home: &Path, job: &Job) -> Result<(), Failure> {
    let bodies = scheduler::bodies(&job.command()?);
    let _lock = lock(home)?;
    let found = look(home)?;
    match (found.state, found.problem) {
        (MonitorState::On, _) if found.bodies == bodies => return Ok(()),
        (MonitorState::Foreign | MonitorState::Unknown, Some(e)) => return Err(Failure::told(e)),
        _ => {}
    }
    // Before anything changes, because it also tells whether the system can do it at all.
    scheduler::unschedule(home).map_err(changing)?;
    let started = write(home, &bodies)
        .and_then(|()| scheduler::schedule(home))
        .and_then(|()| match scheduler::scheduled(home)? {
            Scheduled::Yes => Ok(()),
            _ => {
                let message = "the system accepted it, but does not start it";
                Err(Error::new(ErrorCode::Internal, message))
            }
        });
    started.map_err(|e| {
        let Err(rest) = end(home) else {
            let message = format!("{e}; this computer is not measured by itself now");
            return changing(Error::new(e.code, message));
        };
        let message = format!("{e}; removing it again failed too: {rest}");
        let code = foremost([e, rest]).map_or(ErrorCode::Internal, |e| e.code);
        changing(Error::new(code, message))
    })
}

/// Starting and stopping do only what is still to be done.
fn changing(error: Error) -> Failure {
    Failure::resumable(error, Began::Unknown)
}

/// Ends that, and removes what [`start`] made. What was measured stays.
pub fn stop(home: &Path) -> Result<(), Failure> {
    let _lock = lock(home)?;
    let found = look(home)?;
    match (found.state, found.problem) {
        (MonitorState::Off, _) => Ok(()),
        (MonitorState::Foreign, Some(e)) => Err(Failure::told(e)),
        (MonitorState::Unknown, Some(e)) if !is_absent(&e) => Err(Failure::told(e)),
        _ => end(home).map_err(changing),
    }
}

fn end(home: &Path) -> Result<(), Error> {
    match scheduler::unschedule(home) {
        // Nothing runs now, and without the files nothing starts later.
        Err(e) if !is_absent(&e) => Err(e),
        _ => clear(home),
    }
}

/// Of the home folder, because each user has one such job, whatever the state folder is.
fn lock(home: &Path) -> Result<OwnedFd, Error> {
    let locked = dir::open_path(home).and_then(|folder| {
        retry_on_intr(|| flock(&folder, FlockOperation::LockExclusive))?;
        Ok(folder)
    });
    locked.map_err(|e| {
        let message = format!("cannot lock {}: {e}", home.display());
        Error::new(ErrorCode::Internal, message)
    })
}

fn write(home: &Path, bodies: &[String]) -> Result<(), Error> {
    for (path, body) in scheduler::places(home).iter().zip(bodies) {
        let failed = |e: io::Error| {
            let message = format!("cannot write {}: {e}", path.display());
            let own = e.get_ref().and_then(|e| e.downcast_ref::<Error>());
            let code = match e.kind() {
                ErrorKind::AlreadyExists => ErrorCode::NotManaged,
                // Why it could not be looked at once more.
                _ => own.map_or(ErrorCode::Internal, |e| e.code),
            };
            Error::new(code, message)
        };
        let (folder, name) = split(path)?;
        let flags = match place(path)? {
            Place::Free => RenameFlags::NOREPLACE,
            Place::Ours(_) => RenameFlags::empty(),
            Place::Foreign => return Err(failed(ErrorKind::AlreadyExists.into())),
        };
        let folder = dir::make_path(folder).map_err(|e| failed(e.into()))?;
        let text = format!("{body}{}", stamp(body));
        let is_durable = dir::publish(
            &folder,
            name,
            text.as_bytes(),
            dir::PRIVATE_FILE,
            flags,
            // Somebody could have changed it in the meantime.
            || match place(path) {
                Ok(Place::Free | Place::Ours(_)) => Ok(()),
                Ok(Place::Foreign) => Err(ErrorKind::AlreadyExists.into()),
                Err(e) => Err(io::Error::other(e)),
            },
        )
        .map_err(failed)?;
        // Before the system gets the job: a second start would find it, and not write again.
        if !is_durable {
            return Err(not_durable(&path.display().to_string()));
        }
    }
    Ok(())
}

/// The links that are there and point to a file of Fleet, also if that is gone.
fn links(home: &Path) -> Vec<PathBuf> {
    let links = scheduler::links(home).into_iter();
    let ours = links.filter(|(link, file)| {
        let target = fs::read_link(link).ok();
        let target = target.and_then(|target| Some(link.parent()?.join(target)));
        target.is_some_and(|target| is_same(&target, file))
    });
    ours.map(|(link, _)| link).collect()
}

/// Removes only files that are as Fleet wrote them.
fn clear(home: &Path) -> Result<(), Error> {
    // The files last, because they tell that there is still something to remove.
    for link in links(home) {
        remove(&link)?;
    }
    for path in scheduler::places(home) {
        if matches!(place(&path)?, Place::Ours(_)) {
            remove(&path)?;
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
        Ok(folder)
    });
    let folder = removed.map_err(|e| {
        let message = format!("cannot remove {}: {e}", path.display());
        Error::new(ErrorCode::Internal, message)
    })?;
    dir::sync(&folder).map_err(|_| not_durable(&path.display().to_string()))
}

fn split(path: &Path) -> Result<(&Path, &str), Error> {
    let name = path.file_name().and_then(|name| name.to_str());
    path.parent().zip(name).ok_or_else(|| {
        let message = format!("{} is no place for a file", path.display());
        Error::new(ErrorCode::Internal, message)
    })
}

/// Tells how long the computer slept since this call. The clock that people set has no part
/// in it.
pub fn asleep() -> impl Fn() -> Duration {
    // Both go on during sleep, and `Instant` does not.
    #[cfg(target_os = "macos")]
    const ALWAYS: ClockId = ClockId::Monotonic;
    #[cfg(target_os = "linux")]
    const ALWAYS: ClockId = ClockId::Boottime;
    let always = || Duration::try_from(clock_gettime(ALWAYS)).unwrap_or_default();
    let (awake, start) = (Instant::now(), always());
    move || {
        always()
            .saturating_sub(start)
            .saturating_sub(awake.elapsed())
    }
}

/// One measurement of this computer, for the system to start. It leaves out what would
/// only repeat another one, and what the computer slept through.
pub fn once(
    store: &Store,
    measure: impl FnOnce() -> Attempt,
    clock: impl Fn() -> Millis,
    asleep: impl Fn() -> Duration,
) -> Result<MonitorRun, Error> {
    let left_out = |outcome| {
        Ok(MonitorRun {
            outcome,
            history_error: None,
        })
    };
    // One that an app is busy with counts too.
    let (turn, is_done) = status::turn(store)?;
    // A damaged file is replaced by the measurement.
    let known = status::known(store, None).ok();
    if known.is_some_and(|known| status::is_recent(&known, clock())) {
        // For whoever waited for that one too, and comes after this.
        turn.set_done(is_done)?;
        return left_out(MonitorOutcome::Recent);
    }
    // In here, so that it sees a sleep around the measurement.
    let has_slept = Cell::new(false);
    let is_awake = || {
        has_slept.set(asleep() > SLEPT);
        match has_slept.get() {
            true => Err(Error::new(ErrorCode::Busy, "the computer slept meanwhile")),
            false => Ok(()),
        }
    };
    let stored = status::refresh_if(store, None, measure, is_awake, clock);
    if has_slept.get() {
        return left_out(MonitorOutcome::Slept);
    }
    let stored = stored?;
    turn.set_done(stored.is_done)?;
    Ok(MonitorRun {
        outcome: MonitorOutcome::Measured,
        history_error: stored.history_error,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

    use super::*;
    use crate::model::{BasisPoints, Observation, Usage};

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
        let (now, slept) = (Cell::new(1_000_000), Cell::new(0));
        let run = |takes: Millis| {
            let measure = || {
                now.set(now.get() + takes);
                attempt(now.get())
            };
            let asleep = || Duration::from_millis(slept.get());
            once(&store, measure, || now.get(), asleep).unwrap().outcome
        };
        let last = || status::last_attempt(&status::known(&store, None).unwrap());

        assert_eq!(run(1000), MonitorOutcome::Measured);
        assert_eq!(last(), Some(1_001_000));
        now.set(1_001_000 + 39_999);
        assert_eq!(run(1000), MonitorOutcome::Recent);
        now.set(1_001_000 + 40_000);
        slept.set(3_600_000);
        assert_eq!(run(3_601_000), MonitorOutcome::Slept);
        assert_eq!(last(), Some(1_001_000), "nothing is stored about the sleep");
        slept.set(0);
        // Somebody set the clock ahead in the middle, and that is no sleep.
        assert_eq!(run(3_600_000), MonitorOutcome::Measured);
        // The clock was set back.
        now.set(5000);
        assert_eq!(run(1000), MonitorOutcome::Measured);
    }

    /// Whichever comes first, the other one waits and uses what that one measured.
    #[test]
    fn two_at_the_same_moment_measure_only_once() {
        for app_is_first in [true, false] {
            let scratch = tempfile::tempdir().unwrap();
            let store = &Store::open(&scratch.path().join("fleet")).unwrap();
            let (runs, clock) = (&AtomicU64::new(0), &AtomicU64::new(1000));
            let now = || clock.fetch_add(1, SeqCst);
            let measure = || {
                runs.fetch_add(1, SeqCst);
                std::thread::sleep(Duration::from_millis(300));
                attempt(now())
            };
            let app = || {
                let shown = status::refresh_here(store, measure, now).unwrap();
                assert!(shown.history.is_some() && !shown.status.has_failure());
            };
            let timer = || {
                once(store, measure, now, || Duration::ZERO).unwrap();
            };
            std::thread::scope(|scope| {
                let (first, second): (&(dyn Fn() + Sync), &(dyn Fn() + Sync)) = if app_is_first {
                    (&app, &timer)
                } else {
                    (&timer, &app)
                };
                scope.spawn(first);
                while runs.load(SeqCst) == 0 {
                    std::thread::yield_now();
                }
                scope.spawn(second);
            });
            assert_eq!(runs.load(SeqCst), 1, "{app_is_first}");
        }
    }

    /// What a refresh shows that began when another measurement was already made, but not
    /// yet stored.
    fn waits(is_done: bool, at: Millis) -> Option<Millis> {
        let scratch = tempfile::tempdir().unwrap();
        let store = &Store::open(&scratch.path().join("fleet")).unwrap();
        status::refresh(store, None, || attempt(900), || 900).unwrap();
        let (turn, _) = status::turn(store).unwrap();
        std::thread::scope(|scope| {
            let app = scope.spawn(|| status::refresh_here(store, || attempt(at), || at).unwrap());
            std::thread::sleep(Duration::from_millis(200));
            if is_done {
                status::refresh(store, None, || attempt(1000), || 1000).unwrap();
                turn.set_done(true).unwrap();
            }
            drop(turn);
            app.join().unwrap();
        });
        status::last_attempt(&status::known(store, None).unwrap())
    }

    #[test]
    fn who_waits_uses_only_what_was_stored_just_then() {
        assert_eq!(waits(true, 1500), Some(1000));
        // The other one ended without a result, such as after sleep.
        assert_eq!(waits(false, 1500), Some(1500));
        // This one slept while it waited.
        assert_eq!(waits(true, 3_600_000), Some(3_600_000));
    }

    /// The one in the middle leaves its measurement out, and passes on why.
    #[test]
    fn a_third_one_that_waits_uses_the_same_measurement() {
        let scratch = tempfile::tempdir().unwrap();
        let store = &Store::open(&scratch.path().join("fleet")).unwrap();
        let (turn, _) = status::turn(store).unwrap();
        std::thread::scope(|scope| {
            let wait = || std::thread::sleep(Duration::from_millis(200));
            let again = || attempt(1500);
            let timer = scope.spawn(move || once(store, again, || 1500, || Duration::ZERO));
            wait();
            let app = scope.spawn(move || status::refresh_here(store, again, || 1500));
            wait();
            status::refresh(store, None, || attempt(1000), || 1000).unwrap();
            turn.set_done(true).unwrap();
            drop(turn);
            let outcome = timer.join().unwrap().unwrap().outcome;
            assert_eq!(outcome, MonitorOutcome::Recent);
            app.join().unwrap().unwrap();
        });
        let known = status::known(store, None).unwrap();
        assert_eq!(status::last_attempt(&known), Some(1000));
    }

    #[test]
    fn a_measurement_that_the_clock_left_behind_is_not_one_to_share() {
        let scratch = tempfile::tempdir().unwrap();
        let store = Store::open(&scratch.path().join("fleet")).unwrap();
        let is_done = |at, now| {
            let stored = status::refresh_here(&store, || attempt(at), || now).unwrap();
            assert!(stored.history_error.is_none());
            stored.is_done
        };
        // The clock was set back after the measurement. The values take it because there are
        // none yet, but the history does not.
        assert!(!is_done(61_000, 60_999));
        assert!(is_done(1000, 1000));
        // Now there are values, and nothing of it is stored.
        assert!(!is_done(61_000, 11_000));
        let known = status::known(&store, None).unwrap();
        assert_eq!(status::last_attempt(&known), Some(1000));
    }

    #[test]
    fn a_refresh_after_another_one_measures_again() {
        let scratch = tempfile::tempdir().unwrap();
        let store = Store::open(&scratch.path().join("fleet")).unwrap();
        for at in [1000, 1001, 500] {
            status::refresh_here(&store, || attempt(at), || at).unwrap();
            let known = status::known(&store, None).unwrap();
            assert_eq!(status::last_attempt(&known), Some(at));
        }
    }

    #[test]
    fn a_computer_that_is_awake_did_not_sleep() {
        let asleep = asleep();
        std::thread::sleep(Duration::from_millis(20));
        assert!(asleep() < SLEPT);
    }

    #[test]
    fn a_failed_attempt_counts_as_the_last_one_too() {
        let mut known = Observation::NEVER;
        assert_eq!(status::last_attempt(&known), None);
        known.record(attempt(1000), 1000);
        let failed = || Error::new(ErrorCode::Internal, "no answer");
        let later = Attempt {
            cpu: Err(failed()),
            memory: Err(failed()),
            disk: Err(failed()),
            at_ms: 2000,
        };
        known.record(later.clone(), 2000);
        assert_eq!(status::last_attempt(&known), Some(2000));

        // The value before it comes from before the clock was set back.
        let mut known = Observation::NEVER;
        known.record(attempt(100_000), 100_000);
        known.record(later, 2000);
        assert_eq!(status::last_attempt(&known), Some(2000));
        assert!(status::is_recent(&known, 2100));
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
