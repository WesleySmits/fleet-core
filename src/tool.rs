//! Asks a program of the system something. It gets fixed arguments, almost no
//! environment and no input except a file, and it cannot run or talk without end. What it
//! started itself ends with it.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, ErrorKind, Read as _};
use std::os::fd::OwnedFd;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

use crate::error::{Error, ErrorCode, quoted};

/// What a program finds in its environment, next to what [`Tool::env`] adds.
const VARIABLES: [&str; 3] = ["HOME", "USER", "LOGNAME"];
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// How much of what a program says about an error is kept: the end.
const MAX_TOLD: usize = 600;

/// How often a caller can say that nobody waits for the answer any more.
const BEAT: Duration = Duration::from_secs(1);

/// How often to look whether the program has ended, if it does not say so itself.
const STEP: Duration = Duration::from_millis(50);

/// How long to read on after it has ended. Only something that it started and that
/// left its group can still say more.
const GRACE: Duration = Duration::from_millis(200);

/// One question to one program.
pub struct Tool {
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    input: Option<File>,
    output: Option<File>,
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
            input: None,
            output: None,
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

    /// It reads this file, from where it is now.
    pub fn input(mut self, input: File) -> Self {
        self.input = Some(input);
        self
    }

    /// It writes its output here, and [`Told::output`] stays empty. For what is too
    /// large to keep in memory.
    pub fn output(mut self, output: File) -> Self {
        self.output = Some(output);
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
    /// `message-too-large` and `internal`. When this returns it has ended, and so has
    /// all that it started in its own group.
    pub fn run(&self) -> Result<Told, Error> {
        self.run_while(&mut || Ok(()))
    }

    /// Check before spawning too, since a cancelled scan can have more queries queued.
    pub fn run_until_stopped(&self, stop: &std::sync::atomic::AtomicBool) -> Result<Told, Error> {
        let mut check = || {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Error::new(ErrorCode::Internal, "nobody waits for it"));
            }
            Ok(())
        };
        check()?;
        self.run_while(&mut check)
    }

    /// The same, and asks about every second whether to go on. An error of
    /// `go_on` stops the program and comes back.
    pub fn run_while(&self, go_on: &mut dyn FnMut() -> Result<(), Error>) -> Result<Told, Error> {
        self.run_using(go_on, &mut |_| Ok(()))
    }

    /// The same for a long output. `take` sees each time what there is, and removes what
    /// it needs no more. The limit is for what stays, and only that is in the answer.
    pub fn run_using(
        &self,
        go_on: &mut dyn FnMut() -> Result<(), Error>,
        take: &mut dyn FnMut(&mut Vec<u8>) -> Result<(), Error>,
    ) -> Result<Told, Error> {
        let name = self.program.display().to_string();
        let failed = |e: io::Error| Error::new(ErrorCode::Internal, format!("{name}: {e}"));
        let deadline = Instant::now() + self.limit;
        let mut child = self.start(&name)?;
        let mut output = match self.output {
            Some(_) => Stream::none(),
            None => Stream::new(child.child.stdout.take()),
        }
        .map_err(failed)?;
        let mut errors = Stream::new(child.child.stderr.take()).map_err(failed)?;
        let (mut ended, mut asked) = (None::<Instant>, Instant::now());
        let mut is_talking = true;
        loop {
            if ended.is_none() && child.has_ended().map_err(failed)? {
                // What it started could keep the streams open, and talk on.
                child.end_group();
                ended = Some(Instant::now());
                // Its last words came after the last look.
                is_talking = true;
            }
            let is_over = output.is_over && errors.is_over;
            // All that it said itself is there already.
            if ended.is_some_and(|at| is_over || !is_talking || at.elapsed() >= GRACE) {
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() && ended.is_none() {
                let limit = self.limit.as_secs_f64();
                let message = format!("{name} gave no answer within {limit} s");
                return Err(Error::new(ErrorCode::TimedOut, message));
            }
            if asked.elapsed() >= BEAT {
                go_on()?;
                asked = Instant::now();
            }
            if is_over {
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            await_any(
                &[&output, &errors],
                if ended.is_none() {
                    left.min(STEP)
                } else {
                    Duration::ZERO
                },
            )
            .map_err(failed)?;
            is_talking = output.take().map_err(failed)?;
            is_talking |= errors.take().map_err(failed)?;
            take(&mut output.taken)?;
            if output.taken.len() > self.most {
                let message = format!("{name} said more than {} bytes", self.most);
                return Err(Error::new(ErrorCode::MessageTooLarge, message));
            }
            let old = errors.taken.len().saturating_sub(MAX_TOLD);
            errors.taken.drain(..old);
        }
        Ok(Told {
            code: child.end().map_err(failed)?.code(),
            output: output.taken,
            errors: String::from_utf8_lossy(&errors.taken).into_owned(),
            program: name,
        })
    }

    fn start(&self, name: &str) -> Result<Running, Error> {
        let given = |file: &Option<File>, other: fn() -> Stdio| match file {
            Some(file) => file.try_clone().map(Stdio::from),
            None => Ok(other()),
        };
        let failed = |e: io::Error| Error::new(ErrorCode::Internal, format!("{name}: {e}"));
        let input = given(&self.input, Stdio::null).map_err(failed)?;
        let output = given(&self.output, Stdio::piped).map_err(failed)?;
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
            .stdin(input)
            .stdout(output)
            .stderr(Stdio::piped())
            // A group of its own, to end all of it at once.
            .process_group(0);
        let child = spawn(&mut command).map_err(|e| {
            let code = match e.kind() {
                ErrorKind::NotFound => ErrorCode::NotInstalled,
                ErrorKind::PermissionDenied => ErrorCode::Unreadable,
                _ => ErrorCode::Internal,
            };
            Error::new(code, format!("cannot start {name}: {e}"))
        })?;
        Ok(Running {
            child,
            is_known: true,
        })
    }
}

/// The first of these programs that is there. The error is `not-installed` if none
/// is, and `unreadable` if nobody can tell.
pub fn first<P: AsRef<Path>>(places: &[P]) -> Result<&Path, Error> {
    for place in places.iter().map(AsRef::as_ref) {
        match place.metadata() {
            Ok(there) if there.is_file() => return Ok(place),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(e) => {
                let message = format!("cannot look at {}: {e}", place.display());
                return Err(Error::new(ErrorCode::Unreadable, message));
            }
        }
    }
    let places: Vec<_> = places
        .iter()
        .map(|p| p.as_ref().to_string_lossy())
        .collect();
    let message = format!("there is no {}", places.join(" or "));
    Err(Error::new(ErrorCode::NotInstalled, message))
}

/// Starts one program at a time. macOS makes a pipe and marks it as not for other
/// programs in two steps. A program that another thread starts in between gets a
/// copy of its ends, and then this conversation does not end before that one.
pub(crate) fn spawn(command: &mut Command) -> io::Result<Child> {
    static ALONE: Mutex<()> = Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    command.spawn()
}

/// Whatever happens, the process does not stay behind, and neither does its group.
struct Running {
    child: Child,
    /// Until it was waited for, its number cannot belong to another process.
    is_known: bool,
}

impl Running {
    fn pid(&self) -> Pid {
        Pid::from_child(&self.child)
    }

    /// Looks without waiting for it, so that its number stays its own.
    fn has_ended(&self) -> io::Result<bool> {
        let how = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
        Ok(waitid(WaitId::Pid(self.pid()), how)?.is_some())
    }

    /// Only before it was waited for. There can be nothing left to kill.
    fn end_group(&self) {
        let _ = kill_process_group(self.pid(), Signal::KILL);
    }

    /// For one that has ended.
    fn end(&mut self) -> io::Result<ExitStatus> {
        self.is_known = false;
        self.child.wait()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.is_known {
            return;
        }
        self.end_group();
        // One that hangs in the system does not even listen to that, and Fleet
        // must not hang with it.
        let deadline = Instant::now() + Duration::from_secs(1);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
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

    /// One that is over already.
    fn none() -> io::Result<Self> {
        Ok(Self {
            file: File::open("/dev/null")?,
            taken: Vec::new(),
            is_over: true,
        })
    }

    /// Takes one part of what is there, and never waits. Says if there was one.
    fn take(&mut self) -> io::Result<bool> {
        if self.is_over {
            return Ok(false);
        }
        let mut part = [0; 16 * 1024];
        match self.file.read(&mut part) {
            Ok(0) => self.is_over = true,
            Ok(count) => {
                self.taken.extend(&part[..count]);
                return Ok(true);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => return Ok(true),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
        Ok(false)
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
        for _ in 0..50 {
            let told = shell("sleep 0.01; printf last").run().unwrap();
            assert_eq!(told.output, b"last");
        }
        assert_eq!(shell("kill -9 $$").run().unwrap().code, None);
    }

    #[test]
    fn a_long_output_can_be_used_up_on_the_way() {
        let tool = shell("yes | head -c 1000000; printf rest").most(100_000);
        let mut count = 0;
        let told = tool.run_using(&mut || Ok(()), &mut |output| {
            let whole = output.len() / 2 * 2;
            count += output.drain(..whole).filter(|b| *b == b'y').count();
            Ok(())
        });
        assert_eq!((count, told.unwrap().output.len()), (500_000, 0));
        let stop = |_: &mut Vec<u8>| Err(Error::new(ErrorCode::InvalidMessage, "odd"));
        let error = tool.run_using(&mut || Ok(()), &mut { stop }).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidMessage);
    }

    #[test]
    fn it_can_read_and_write_a_file() {
        let folder = tempfile::tempdir().unwrap();
        let [from, to] = ["from", "to"].map(|name| folder.path().join(name));
        std::fs::write(&from, "a\nb\n").unwrap();
        let copy = shell("cat; echo err >&2; exit 3")
            .input(File::open(&from).unwrap())
            .output(File::create(&to).unwrap());
        let told = copy.run().unwrap();
        assert_eq!((told.code, &*told.errors), (Some(3), "err\n"));
        assert_eq!(told.output, b"");
        assert_eq!(std::fs::read(&to).unwrap(), b"a\nb\n");
    }

    #[test]
    fn a_program_that_is_not_there_is_not_a_failure_of_one_that_is() {
        let error = Tool::new("/nowhere/tool").run().unwrap_err();
        assert_eq!(error.code, ErrorCode::NotInstalled);
        let error = Tool::new("/etc/hosts").run().unwrap_err();
        assert_eq!(error.code, ErrorCode::Unreadable);

        let places = ["/nowhere/tool", "/etc/hosts/tool", "/bin", "/bin/sh"];
        assert_eq!(first(&places).unwrap(), Path::new("/bin/sh"));
        let error = first(&places[..2]).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotInstalled);
        // Nobody can tell what is behind a link that leads to itself.
        let folder = tempfile::tempdir().unwrap();
        let link = folder.path().join("link");
        std::os::unix::fs::symlink(&link, &link).unwrap();
        let error = first(&[&link, Path::new("/bin/sh")]).unwrap_err();
        assert_eq!(error.code, ErrorCode::Unreadable);
    }

    /// Whether this process is still there. One that ended counts as gone, also if
    /// nobody waited for it yet.
    fn is_there(pid: &str) -> bool {
        let told = Tool::new("/bin/ps").args(["-o", "stat=", "-p", pid]).run();
        let state = String::from_utf8(told.unwrap().output).unwrap();
        !matches!(state.trim().chars().next(), None | Some('Z'))
    }

    fn is_gone(pid: &str) {
        let start = Instant::now();
        while is_there(pid) {
            assert!(start.elapsed() < Duration::from_secs(10), "{pid} is there");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn what_a_program_started_does_not_outlive_it_or_hold_up_its_answer() {
        let start = Instant::now();
        let told = shell("sleep 20 & echo $!").run().unwrap();
        assert_eq!(told.code, Some(0));
        is_gone(std::str::from_utf8(&told.output).unwrap().trim());
        // Also if that never stops talking.
        for script in ["yes >&2 & echo ok; exit 0", "yes & exit 0"] {
            let told = shell(script).most(1 << 30).run().unwrap();
            assert_eq!(told.code, Some(0), "{script}");
        }

        // Also if the program itself is stopped.
        let folder = tempfile::tempdir().unwrap();
        let note = folder.path().join("pid");
        let script = "sleep 20 & echo $! > \"$NOTE\"; wait";
        let tool = shell(script).env("NOTE", &note);
        let error = tool.limit(Duration::from_millis(500)).run().unwrap_err();
        assert_eq!(error.code, ErrorCode::TimedOut);
        is_gone(std::fs::read_to_string(&note).unwrap().trim());
        assert!(start.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn cancelled_queries_do_not_start() {
        let stop = std::sync::atomic::AtomicBool::new(true);
        let error = shell("exit 0").run_until_stopped(&stop).unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal);
    }

    #[test]
    fn it_stops_as_soon_as_nobody_waits_any_more() {
        let start = Instant::now();
        let mut left = 2;
        let mut go_on = || {
            left -= 1;
            match left {
                0 => Err(Error::new(ErrorCode::NotPaired, "gone")),
                _ => Ok(()),
            }
        };
        let error = shell("exec sleep 20").run_while(&mut go_on).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotPaired);
        assert!(start.elapsed() >= 2 * BEAT && start.elapsed() < Duration::from_secs(9));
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
