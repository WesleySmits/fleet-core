//! Asks a program of the system something. It gets fixed arguments, almost no
//! environment and no input, and it cannot run or talk without end.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind, Read as _};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};

use crate::error::{Error, ErrorCode, quoted};

/// What a program finds in its environment, next to what [`Tool::env`] adds.
const VARIABLES: [&str; 3] = ["HOME", "USER", "LOGNAME"];
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// How much of what a program says about an error is kept: the end.
const MAX_TOLD: usize = 600;

/// One question to one program.
pub struct Tool {
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    limit: Duration,
    most: usize,
}

/// What a program answered. Its exit code can say that it failed.
#[derive(Debug)]
pub struct Told {
    /// `None` if something killed it.
    pub code: Option<i32>,
    pub output: Vec<u8>,
    /// The end of what it wrote to standard error.
    pub errors: String,
    program: String,
}

impl Told {
    /// The output, or an error if the program did not end with 0.
    pub fn success(self) -> Result<Vec<u8>, Error> {
        if self.code == Some(0) {
            return Ok(self.output);
        }
        let ended = match self.code {
            Some(code) => format!("ended with {code}"),
            None => "was killed".into(),
        };
        let mut message = format!("{} {ended}", self.program);
        let errors = self.errors.trim();
        if !errors.is_empty() {
            message += &format!(" and says {}", quoted(errors));
        }
        Err(Error::new(ErrorCode::Internal, message))
    }
}

impl Tool {
    /// `program` is an absolute path, so that `PATH` decides nothing.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            env: Vec::new(),
            limit: Duration::from_secs(10),
            most: 4 * 1024 * 1024,
        }
    }

    pub fn args(mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        let args = args.into_iter().map(|arg| arg.as_ref().to_owned());
        self.args.extend(args);
        self
    }

    pub fn env(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    /// The most time that it gets. It is killed after that.
    pub fn limit(mut self, limit: Duration) -> Self {
        self.limit = limit;
        self
    }

    /// The most bytes of output that are read. More is an error, never a part.
    pub fn most(mut self, most: usize) -> Self {
        self.most = most;
        self
    }

    /// Runs it to its end. The errors are `not-installed` if there is no such
    /// program, `unreadable` if it may not be started, `timed-out`,
    /// `message-too-large` and `internal`. It has ended when this returns.
    pub fn run(&self) -> Result<Told, Error> {
        let name = self.program.display().to_string();
        let failed = |e: io::Error| Error::new(ErrorCode::Internal, format!("{name}: {e}"));
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .env_clear()
            .envs(
                VARIABLES
                    .iter()
                    .filter_map(|v| Some((v, std::env::var_os(v)?))),
            )
            .envs([("PATH", PATH), ("LC_ALL", "C")])
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let deadline = Instant::now() + self.limit;
        let mut child = spawn(&mut command).map(Running).map_err(|e| {
            let code = match e.kind() {
                ErrorKind::NotFound => ErrorCode::NotInstalled,
                ErrorKind::PermissionDenied => ErrorCode::Unreadable,
                _ => ErrorCode::Internal,
            };
            Error::new(code, format!("cannot start {name}: {e}"))
        })?;
        let mut output = Stream::new(child.0.stdout.take()).map_err(failed)?;
        let mut errors = Stream::new(child.0.stderr.take()).map_err(failed)?;
        let late = || {
            let limit = self.limit.as_secs_f64();
            let message = format!("{name} gave no answer within {limit} s");
            Error::new(ErrorCode::TimedOut, message)
        };
        while !(output.is_over && errors.is_over) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(late());
            }
            await_any(&[&output, &errors], left).map_err(failed)?;
            output.take().map_err(failed)?;
            errors.take().map_err(failed)?;
            if output.taken.len() > self.most {
                let message = format!("{name} said more than {} bytes", self.most);
                return Err(Error::new(ErrorCode::MessageTooLarge, message));
            }
            let old = errors.taken.len().saturating_sub(MAX_TOLD);
            errors.taken.drain(..old);
        }
        let status = loop {
            if let Some(status) = child.0.try_wait().map_err(failed)? {
                break status;
            }
            if Instant::now() >= deadline {
                return Err(late());
            }
            thread::sleep(Duration::from_millis(1));
        };
        Ok(Told {
            code: status.code(),
            output: output.taken,
            errors: String::from_utf8_lossy(&errors.taken).into_owned(),
            program: name,
        })
    }
}

/// The first of these programs that is there. `None` if none is.
pub fn first<'a>(places: &[&'a str]) -> Option<&'a Path> {
    let mut places = places.iter().copied().map(Path::new);
    places.find(|place| place.is_file())
}

/// Starts one program at a time. macOS makes a pipe and marks it as not for other
/// programs in two steps. A program that another thread starts in between gets a
/// copy of its ends, and then this conversation does not end before that one.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    static ALONE: Mutex<()> = Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    command.spawn()
}

/// Whatever happens, the process does not stay behind and is waited for.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Stream {
    file: File,
    taken: Vec<u8>,
    is_over: bool,
}

impl Stream {
    fn new(end: Option<impl Into<OwnedFd>>) -> io::Result<Self> {
        let end: OwnedFd = end.ok_or(ErrorKind::NotConnected)?.into();
        fcntl_setfl(&end, fcntl_getfl(&end)? | OFlags::NONBLOCK)?;
        Ok(Self {
            file: end.into(),
            taken: Vec::new(),
            is_over: false,
        })
    }

    /// Takes one part of what is there, and never waits.
    fn take(&mut self) -> io::Result<()> {
        if self.is_over {
            return Ok(());
        }
        let mut part = [0; 16 * 1024];
        match self.file.read(&mut part) {
            Ok(0) => self.is_over = true,
            Ok(count) => self.taken.extend(&part[..count]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(e) => return Err(e),
        }
        Ok(())
    }
}

fn await_any(streams: &[&Stream], most: Duration) -> io::Result<()> {
    let open = streams.iter().filter(|stream| !stream.is_over);
    let mut open: Vec<_> = open
        .map(|stream| PollFd::new(&stream.file, PollFlags::IN))
        .collect();
    let most = Timespec {
        tv_sec: most.as_secs() as _,
        tv_nsec: most.subsec_nanos().into(),
    };
    match poll(&mut open, Some(&most)) {
        Ok(_) | Err(rustix::io::Errno::INTR) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shell(script: &str) -> Tool {
        Tool::new("/bin/sh").args(["-c", script])
    }

    #[test]
    fn it_gives_what_the_program_said_and_how_it_ended() {
        let told = shell("echo out; echo err >&2; exit 3").run().unwrap();
        assert_eq!((told.code, &*told.output), (Some(3), &b"out\n"[..]));
        assert_eq!(told.errors, "err\n");
        let error = told.success().unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal);
        assert_eq!(error.to_string(), "/bin/sh ended with 3 and says \"err\"");
        assert_eq!(shell("printf ok").run().unwrap().success().unwrap(), b"ok");
        assert_eq!(shell("kill -9 $$").run().unwrap().code, None);
    }

    #[test]
    fn a_program_that_is_not_there_is_not_a_failure_of_one_that_is() {
        let error = Tool::new("/nowhere/tool").run().unwrap_err();
        assert_eq!(error.code, ErrorCode::NotInstalled);
        let error = Tool::new("/etc/hosts").run().unwrap_err();
        assert_eq!(error.code, ErrorCode::Unreadable);
    }

    #[test]
    fn it_cannot_take_more_time_or_room_than_it_gets() {
        let start = Instant::now();
        let limit = Duration::from_millis(200);
        // One that says nothing, one that stops talking, and one that never does.
        for script in ["exec sleep 20", "exec >&- 2>&-; exec sleep 20", "yes >&2"] {
            let error = shell(script).limit(limit).run().unwrap_err();
            assert_eq!(error.code, ErrorCode::TimedOut, "{script}");
        }
        let error = shell("yes").most(1000).run().unwrap_err();
        assert_eq!(error.code, ErrorCode::MessageTooLarge);
        assert!(start.elapsed() < Duration::from_secs(10));
        // Both streams at once, more than a pipe holds.
        let told = shell("yes | head -c 300000 >&2; yes | head -c 300000").run();
        let told = told.unwrap();
        assert_eq!((told.output.len(), told.errors.len()), (300_000, MAX_TOLD));
    }

    #[test]
    fn it_gets_no_input_and_only_a_known_environment() {
        let told = shell("cat; pwd; env").env("OWN", "1").run().unwrap();
        let text = String::from_utf8(told.output).unwrap();
        assert!(text.starts_with("/\n"), "{text}");
        // The shell sets the last three by itself.
        let known = [
            &VARIABLES[..],
            &["PATH", "LC_ALL", "OWN", "PWD", "SHLVL", "_"],
        ]
        .concat();
        for line in text.lines().skip(1) {
            let name = line.split('=').next().unwrap();
            assert!(known.contains(&name) || name == "OLDPWD", "{line}");
        }
        assert!(text.contains(&format!("PATH={PATH}\n")) && text.contains("OWN=1\n"));
    }
}
