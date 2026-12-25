//! One conversation over the `ssh` of the system. It decides which key, user and
//! address belong to a host; Fleet writes none of its files.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, Signal, kill_process};

use crate::error::{Error, ErrorCode, quoted};
use crate::model::Route;
use crate::tool::spawn;

const SSH: &str = "/usr/bin/ssh";

/// These win from what the user's configuration says. No question, no unknown
/// host, nothing but this one conversation, and an end if the other side is gone.
/// OpenSSH knows all of them since 8.7.
const OPTIONS: [&str; 16] = [
    "BatchMode=yes",
    "StrictHostKeyChecking=yes",
    "UpdateHostKeys=no",
    "ClearAllForwardings=yes",
    "PermitLocalCommand=no",
    "ControlMaster=no",
    "ControlPath=none",
    "ConnectTimeout=10",
    "ServerAliveInterval=15",
    "ServerAliveCountMax=3",
    "ForkAfterAuthentication=no",
    "StdinNull=no",
    "SessionType=default",
    "RemoteCommand=none",
    "VerifyHostKeyDNS=no",
    "NoHostAuthenticationForLocalhost=no",
];

/// `ssh` finds its configuration and agent with these, and so do the programs
/// that this configuration can start.
const VARIABLES: [&str; 5] = ["HOME", "USER", "LOGNAME", "PATH", "SSH_AUTH_SOCK"];

/// The options do not reach the second `ssh` that a jump host needs. With these it
/// asks a program that always refuses, and not the person at the terminal.
const NO_QUESTIONS: [(&str, &str); 2] = [
    ("SSH_ASKPASS", "/usr/bin/false"),
    ("SSH_ASKPASS_REQUIRE", "force"),
];

/// How long `ssh` gets to end by itself, and again after it was asked to.
pub const PATIENCE: Duration = Duration::from_secs(1);

/// How much of what `ssh` says is kept: the end, where the reason is.
const MAX_TOLD: usize = 600;

/// How much of the answer to [`ask`] is read. More than any of them needs, also with what
/// a login script prints before it.
const MAX_ANSWER: u64 = 256 * 1024;

/// Runs the worker of this route, does the work with it, and ends it. It is gone
/// when this returns. `limit` is the most time for the work, until it calls
/// [`Connection::more_time`]. After it `ssh` gets `leave` to end by itself, and as
/// long again after it was asked to.
pub fn talk<T>(
    route: &Route,
    limit: Duration,
    leave: Duration,
    work: impl FnOnce(&Connection) -> Result<T, Error>,
) -> Result<T, Error> {
    let command = command(Path::new(SSH), route, |name| std::env::var_os(name));
    with(command, &route.host, limit, leave, work)
}

/// A computer of which nobody knows yet where Fleet is.
#[derive(Clone, Copy)]
pub struct Way<'a> {
    pub host: &'a str,
    pub ssh_config: Option<&'a str>,
}

impl<'a> Way<'a> {
    pub fn of(route: &'a Route) -> Self {
        Self {
            host: &route.host,
            ssh_config: route.ssh_config.as_deref(),
        }
    }
}

/// Gives this input to one command there, and all that it answers to `read`. The command
/// has to know by itself where its input ends. The shell there sees `there`, so that may
/// hold no text from elsewhere, except the path of Fleet.
pub fn ask<T>(
    way: Way<'_>,
    there: &str,
    input: &[u8],
    limit: Duration,
    read: impl FnOnce(&[u8]) -> Result<T, Error>,
) -> Result<T, Error> {
    shell(way, there, limit, |mut connection| {
        let failed = |e| {
            Error::new(
                ErrorCode::Internal,
                format!("cannot use the connection: {e}"),
            )
        };
        connection.write_all(input).map_err(failed)?;
        let mut answer = Vec::new();
        connection
            .take(MAX_ANSWER)
            .read_to_end(&mut answer)
            .map_err(failed)?;
        read(&answer)
    })
}

/// Runs one command there and does the work with it. For `there` see [`ask`].
pub fn shell<T>(
    way: Way<'_>,
    there: &str,
    limit: Duration,
    work: impl FnOnce(&Connection) -> Result<T, Error>,
) -> Result<T, Error> {
    let command = start(Path::new(SSH), way, there, |name| std::env::var_os(name));
    with(command, way.host, limit, PATIENCE, work)
}

fn command(ssh: &Path, route: &Route, env: impl Fn(&str) -> Option<OsString>) -> Command {
    // The shell there sees this text. A path has only characters that mean
    // nothing to it.
    let there = format!("{} worker", route.fleet);
    start(ssh, Way::of(route), &there, env)
}

fn start(ssh: &Path, way: Way<'_>, there: &str, env: impl Fn(&str) -> Option<OsString>) -> Command {
    let mut command = Command::new(ssh);
    if let Some(path) = way.ssh_config {
        command.arg("-F").arg(path);
    }
    command.args(["-T", "-a", "-x"]);
    command.args(OPTIONS.iter().flat_map(|option| ["-o", option]));
    command.args(["--", way.host, there]);
    command.env_clear();
    command.envs(VARIABLES.iter().filter_map(|name| Some((name, env(name)?))));
    command.envs(NO_QUESTIONS);
    command
}

fn with<T>(
    mut command: Command,
    host: &str,
    limit: Duration,
    leave: Duration,
    work: impl FnOnce(&Connection) -> Result<T, Error>,
) -> Result<T, Error> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    // Waiting for another conversation to start counts too.
    let deadline = Instant::now() + limit;
    let mut child = spawn(&mut command).map(Running).map_err(|e| {
        let ssh = command.get_program().to_string_lossy();
        let message = format!("cannot start {ssh}: {e}, so nothing was sent to {host}");
        Error::new(ErrorCode::NotReachable, message)
    })?;
    let connection = Connection::new(&mut child.0, limit, deadline)
        .map_err(|e| Error::new(ErrorCode::Internal, format!("cannot use ssh: {e}")))?;
    let result = work(&connection);
    let end = connection.end(&mut child, leave);
    result.map_err(|e| end.explain(e, host))
}

/// Whatever happens, no process stays behind and none is left unwaited for.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The three streams of `ssh`. No read or write waits longer than there is time.
pub struct Connection {
    requests: File,
    answers: File,
    errors: File,
    limit: Duration,
    /// How long it may take now, and until when.
    patience: Cell<(Duration, Instant)>,
    end: RefCell<End>,
}

/// What is known about the end of a conversation.
#[derive(Default)]
struct End {
    /// Something came from the other side.
    heard: bool,
    /// `ssh` closed one of its streams.
    closed: bool,
    late: Option<Duration>,
    status: Option<ExitStatus>,
    /// The last part of what `ssh` wrote for people.
    told: Vec<u8>,
    silent: bool,
}

impl Connection {
    fn new(child: &mut Child, limit: Duration, deadline: Instant) -> io::Result<Self> {
        fn stream(end: Option<impl Into<OwnedFd>>) -> io::Result<File> {
            let end: OwnedFd = end.ok_or(ErrorKind::NotConnected)?.into();
            fcntl_setfl(&end, fcntl_getfl(&end)? | OFlags::NONBLOCK)?;
            Ok(end.into())
        }
        Ok(Self {
            requests: stream(child.stdin.take())?,
            answers: stream(child.stdout.take())?,
            errors: stream(child.stderr.take())?,
            limit,
            patience: Cell::new((limit, deadline)),
            end: RefCell::default(),
        })
    }

    /// Starts the time again, for a next part of the work.
    pub fn more_time(&self) {
        self.wait_for(self.limit);
    }

    /// The same after a part of something large. `ssh` still holds megabytes when
    /// it has taken the last part, and a slow line needs long for those.
    pub fn time_to_arrive(&self) {
        self.wait_for(4 * self.limit);
    }

    fn wait_for(&self, most: Duration) {
        self.patience.set((most, Instant::now() + most));
    }

    /// Waits until this stream can be used. In the meantime it takes what `ssh`
    /// says, so that `ssh` never has to wait for that.
    fn wait(&self, stream: &File, flags: PollFlags) -> io::Result<()> {
        loop {
            let (most, deadline) = self.patience.get();
            let left = deadline - Instant::now();
            if left.is_zero() {
                self.end.borrow_mut().late = Some(most);
                return Err(ErrorKind::TimedOut.into());
            }
            let mut streams = vec![PollFd::new(stream, flags)];
            if !self.end.borrow().silent {
                streams.push(PollFd::new(&self.errors, PollFlags::IN));
            }
            await_any(&mut streams, left)?;
            let is_ready = |stream: &PollFd| !stream.revents().is_empty();
            let (usable, told) = (is_ready(&streams[0]), streams.get(1).is_some_and(is_ready));
            if told {
                self.end.borrow_mut().listen(&self.errors);
            }
            if usable {
                return Ok(());
            }
        }
    }

    /// Hangs up and waits until `ssh` has ended, by force if it takes too long.
    fn end(self, child: &mut Running, leave: Duration) -> End {
        drop((self.requests, self.answers));
        let (_, deadline) = self.patience.get();
        let (mut end, errors) = (self.end.into_inner(), self.errors);
        let pid = Pid::from_child(&child.0);
        let mut ended_before = |end: &mut End, deadline| {
            loop {
                // First the process, so that its last words are there already.
                end.status = child.0.try_wait().ok().flatten();
                end.listen(&errors);
                if end.status.is_some() || Instant::now() >= deadline {
                    return end.status.is_some();
                }
                thread::sleep(Duration::from_millis(2));
            }
        };
        let now = Instant::now();
        let by_itself = match end.late {
            // As long as there is time for the work, and never less than `leave`.
            None => (now + PATIENCE).min(deadline).max(now + leave),
            Some(_) => now,
        };
        if !ended_before(&mut end, by_itself) {
            let _ = kill_process(pid, Signal::TERM);
            // Otherwise dropping it does the rest.
            ended_before(&mut end, Instant::now() + leave);
        }
        end
    }
}

fn await_any(streams: &mut [PollFd<'_>], most: Duration) -> io::Result<()> {
    let most = Timespec {
        tv_sec: most.as_secs() as _,
        tv_nsec: most.subsec_nanos().into(),
    };
    match poll(streams, Some(&most)) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Tries again each time that the stream has something to offer.
fn try_until<T>(
    mut attempt: impl FnMut() -> io::Result<T>,
    wait: impl Fn() -> io::Result<()>,
) -> io::Result<T> {
    loop {
        match attempt() {
            Err(e) if e.kind() == ErrorKind::WouldBlock => wait()?,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

impl Read for &Connection {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = try_until(
            || (&self.answers).read(buffer),
            || self.wait(&self.answers, PollFlags::IN),
        )?;
        let mut end = self.end.borrow_mut();
        end.heard |= count > 0;
        end.closed |= count == 0;
        Ok(count)
    }
}

impl Write for &Connection {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let result = try_until(
            || (&self.requests).write(bytes),
            || self.wait(&self.requests, PollFlags::OUT),
        );
        let is_closed = |e: &io::Error| e.kind() == ErrorKind::BrokenPipe;
        self.end.borrow_mut().closed |= result.as_ref().is_err_and(is_closed);
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl End {
    /// Takes what `ssh` says at this moment, and never waits for it.
    fn listen(&mut self, mut errors: &File) {
        let mut part = [0; 4096];
        loop {
            match errors.read(&mut part) {
                Ok(count @ 1..) => {
                    self.told.extend(&part[..count]);
                    let old = self.told.len().saturating_sub(MAX_TOLD);
                    self.told.drain(..old);
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                _ => {
                    self.silent = true;
                    return;
                }
            }
        }
    }

    /// Says what went wrong on the way, if that is why there was no answer.
    fn explain(&self, e: Error, host: &str) -> Error {
        // `ssh` gives the exit code of the program there, or 255 for itself. It has
        // none if somebody killed it.
        let is_own = |status: ExitStatus| matches!(status.code(), None | Some(255));
        let failed = self.closed && self.status.is_some_and(is_own);
        let (code, mut message) = match (self.late, failed) {
            // This matters more than why.
            _ if e.code == ErrorCode::OutcomeUnknown => (e.code, e.to_string()),
            (Some(limit), _) => {
                let message = format!("{host} gave no answer within {} s", limit.as_secs_f64());
                (ErrorCode::NotReachable, message)
            }
            (None, true) if self.heard => {
                let message = format!("the connection with {host} was lost");
                (ErrorCode::NotReachable, message)
            }
            (None, true) => {
                // A program there that ends with 255 looks the same.
                let message = format!("no connection with {host}");
                (ErrorCode::NotReachable, message)
            }
            (None, false) => (e.code, e.to_string()),
        };
        let told = String::from_utf8_lossy(&self.told);
        let lines = told.lines().map(str::trim).filter(|line| !line.is_empty());
        let told = lines.collect::<Vec<_>>().join(" / ");
        if !told.is_empty() {
            message += &format!("; ssh says: {}", quoted(&told));
        }
        Error::new(code, message)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn route() -> Route {
        Route {
            host: "desk.example".into(),
            fleet: "/opt/fleet/bin/fleet".into(),
            ssh_config: None,
        }
    }

    /// The command that a user of `ssh` could have typed.
    #[test]
    fn it_asks_ssh_for_exactly_this() {
        let env = |name: &str| (name != "SSH_AUTH_SOCK").then(|| format!("my {name}").into());
        let text = |command: &Command| {
            let args = command.get_args().map(|arg| arg.to_str().unwrap());
            args.collect::<Vec<_>>().join(" ")
        };
        let fixed = "-T -a -x -o BatchMode=yes -o StrictHostKeyChecking=yes -o UpdateHostKeys=no \
                     -o ClearAllForwardings=yes -o PermitLocalCommand=no -o ControlMaster=no \
                     -o ControlPath=none -o ConnectTimeout=10 -o ServerAliveInterval=15 \
                     -o ServerAliveCountMax=3 -o ForkAfterAuthentication=no -o StdinNull=no \
                     -o SessionType=default -o RemoteCommand=none -o VerifyHostKeyDNS=no \
                     -o NoHostAuthenticationForLocalhost=no -- desk.example /opt/fleet/bin/fleet worker";
        let plain = command(Path::new(SSH), &route(), env);
        assert_eq!(plain.get_program(), "/usr/bin/ssh");
        assert_eq!(text(&plain), fixed);
        let own = Route {
            ssh_config: Some("/tmp/my config".into()),
            ..route()
        };
        let own = command(Path::new(SSH), &own, env);
        assert_eq!(text(&own), format!("-F /tmp/my config {fixed}"));
        let given: Vec<_> = plain.get_envs().map(|(name, _)| name).collect();
        let known = ["HOME", "LOGNAME", "PATH"];
        let fixed = ["SSH_ASKPASS", "SSH_ASKPASS_REQUIRE"];
        assert_eq!(given, [&known[..], &fixed, &["USER"]].concat());
        // Nothing else that this process has: `env -i` begins with nothing.
        assert!(format!("{plain:?}").starts_with("env -i "), "{plain:?}");
    }

    #[test]
    fn a_missing_ssh_is_told_and_nothing_was_sent() {
        let command = command(Path::new("/nowhere/ssh"), &route(), |_| None);
        let work = |_: &Connection| -> Result<(), Error> { panic!("there is no connection") };
        let error = with(command, "desk.example", PATIENCE, PATIENCE, work).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotReachable);
        let text = error.to_string();
        assert!(text.contains("/nowhere/ssh") && text.contains("nothing was sent"));
    }

    /// Runs a script in the place of `ssh`. The work is to send a line and to
    /// read all that comes back.
    fn talk(script: &str, limit: Duration) -> (Result<String, Error>, Duration) {
        let folder = tempfile::tempdir().unwrap();
        let ssh = folder.path().join("ssh");
        fs::write(&ssh, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        let id = folder.path().join("id");
        let mut command = Command::new("/bin/sh");
        command.arg(&ssh).env("ID", &id);
        let started = Instant::now();
        let result = with(command, "desk", limit, PATIENCE, |mut connection| {
            let failed = |e: io::Error| Error::new(ErrorCode::InvalidMessage, e.to_string());
            connection.write_all(b"hello\n").map_err(failed)?;
            let mut text = String::new();
            connection.read_to_string(&mut text).map_err(failed)?;
            match text.ends_with("good\n") {
                true => Ok(text),
                false => Err(Error::new(ErrorCode::InvalidMessage, "nothing good")),
            }
        });
        if let Ok(id) = fs::read_to_string(id) {
            let id = Pid::from_raw(id.trim().parse().unwrap()).unwrap();
            assert!(rustix::process::test_kill_process(id).is_err());
        }
        (result, started.elapsed())
    }

    const LONG: Duration = Duration::from_secs(20);

    #[test]
    fn what_ssh_says_and_how_it_ends_tell_what_went_wrong() {
        let (good, _) = talk("read line; echo $line; echo good", LONG);
        assert_eq!(good.unwrap(), "hello\ngood\n");
        // What it says next to a good answer is nobody's business.
        assert!(
            talk("read line; echo warning >&2; echo good", LONG)
                .0
                .is_ok()
        );

        use ErrorCode::*;
        for (script, code, says) in [
            ("exit 255", NotReachable, "no connection with desk"),
            (
                "read line; echo x; exit 255",
                NotReachable,
                "the connection with desk was lost",
            ),
            ("read line; exit 127", InvalidMessage, "nothing good"),
            ("kill -9 $$", NotReachable, "no connection with desk"),
            (
                "read line; echo x; kill -9 $$",
                NotReachable,
                "the connection with desk was lost",
            ),
            (
                "printf 'one\\r\\n\\n  two \\033[2J\\r\\n' >&2; exit 255",
                NotReachable,
                "ssh says: \"one / two \\u{1b}[2J\"",
            ),
        ] {
            let error = talk(script, LONG).0.unwrap_err();
            assert_eq!(error.code, code, "{script}: {error}");
            let text = error.to_string().replace("\\\\u", "\\u");
            assert!(text.contains(says), "{script}: {text}");
            assert!(!text.contains("nothing was sent"), "{script}: {text}");
            assert!(!text.contains('\u{1b}'));
        }
    }

    /// More than a pipe can hold, on the stream that nobody waits for.
    #[test]
    fn a_talkative_ssh_does_not_get_stuck() {
        let much = "i=0; while [ $i -lt 4000 ]; do echo \"line $i of what nobody reads\" >&2; \
                    i=$((i+1)); done";
        assert!(talk(&format!("{much}; echo good"), LONG).0.is_ok());
        let error = talk(&format!("{much}; exit 255"), LONG).0.unwrap_err();
        // The end is what matters.
        assert!(error.to_string().contains("line 3999"), "{error}");
        assert!(error.to_string().chars().count() < 1000);
    }

    #[test]
    fn an_ssh_that_does_not_end_is_ended() {
        let short = Duration::from_millis(300);
        for (script, code) in [
            ("echo $$ >$ID; exec sleep 100", ErrorCode::NotReachable),
            (
                "trap '' TERM; echo $$ >$ID; while :; do sleep 0.1; done",
                ErrorCode::NotReachable,
            ),
        ] {
            let (result, took) = talk(script, short);
            let error = result.unwrap_err();
            assert_eq!(error.code, code);
            assert!(error.to_string().contains("no answer within"), "{error}");
            assert!(took < Duration::from_secs(5), "{took:?}");
        }
        // The answer was good, but it stays.
        let stays = "echo $$ >$ID; echo good; exec >&- sleep 100";
        let (result, took) = talk(stays, LONG);
        assert!(result.is_ok() && took < Duration::from_secs(5), "{took:?}");
    }

    /// A measurement has to be over in time, also when `ssh` does not listen.
    #[test]
    fn the_limit_and_the_time_to_leave_are_all_there_is() {
        let (limit, leave) = (Duration::from_millis(400), Duration::from_millis(100));
        for (script, works) in [
            ("trap '' TERM; echo x; while :; do sleep 0.02; done", false),
            (
                "trap '' TERM; echo good; while :; do sleep 0.02; done",
                true,
            ),
        ] {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            let started = Instant::now();
            let result = with(command, "desk", limit, leave, |mut connection| {
                let mut part = [0; 5];
                let late = |_| Error::new(ErrorCode::InvalidMessage, "late");
                connection.read_exact(&mut part).map_err(late)
            });
            let took = started.elapsed();
            assert_eq!(result.is_ok(), works);
            assert!(took < Duration::from_millis(900), "{took:?}");
        }
    }

    /// If one gets a copy of what another one reads from, that one does not see that
    /// Fleet hung up, and has to be ended.
    #[test]
    fn conversations_at_the_same_time_are_not_tied_together() {
        for _ in 0..5 {
            let short = AtomicUsize::new(20);
            let talk = |work: &dyn Fn()| {
                let started = Instant::now();
                let command = Command::new("/bin/cat");
                let work = |_: &Connection| {
                    work();
                    Ok(())
                };
                with(command, "desk", LONG, PATIENCE, work).unwrap();
                started.elapsed()
            };
            thread::scope(|threads| {
                for number in 0..40 {
                    let (short, talk) = (&short, &talk);
                    threads.spawn(move || {
                        let started = Instant::now();
                        if number % 2 == 0 {
                            let took = talk(&|| {});
                            short.fetch_sub(1, Ordering::Relaxed);
                            assert!(took < PATIENCE, "{took:?}");
                            return;
                        }
                        // As long as it takes, unless it is what they wait for.
                        talk(&|| {
                            while short.load(Ordering::Relaxed) > 0
                                && started.elapsed() < 3 * PATIENCE
                            {
                                thread::sleep(Duration::from_millis(2));
                            }
                        });
                    });
                }
            });
        }
    }

    #[test]
    fn a_panic_leaves_no_process_behind() {
        let mut id = 0;
        let mut command = Command::new("/bin/sleep");
        command.arg("100").stdin(Stdio::piped());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let child = Running(command.spawn().unwrap());
            id = child.0.id();
            panic!("on purpose");
        }));
        assert!(result.is_err());
        let id = Pid::from_raw(id as _).unwrap();
        assert!(rustix::process::test_kill_process(id).is_err());
    }

    #[test]
    fn an_unknown_outcome_stays_one() {
        let end = End {
            late: Some(LONG),
            told: b"bye".into(),
            ..End::default()
        };
        let error = end.explain(Error::new(ErrorCode::OutcomeUnknown, "who knows"), "desk");
        assert_eq!(error.code, ErrorCode::OutcomeUnknown);
        assert_eq!(error.to_string(), "who knows; ssh says: \"bye\"");
    }
}
