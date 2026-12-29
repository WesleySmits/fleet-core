//! Two installations with the real `ssh` and `sshd` between them. `sshd -i`
//! talks over its input, so nothing listens on the network. Every key, setting
//! and known host is made for one test and lies in its own folder.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::symlink;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fleet::contract::decode;
use fleet::error::Error;
use fleet::look::{PACE, Progress};
use fleet::measure::clock;
use fleet::model::*;
use fleet::remote;
use fleet::status::Status;
use fleet::version::platform;
use fleet::worker::Reply;

use crate::talk::*;
use crate::terminal::{Done, Terminal};
use crate::world::*;

/// Long enough for a busy computer, and shorter than what the program takes.
pub const LIMIT: Duration = Duration::from_secs(20);

/// The controller `desk`, and `laptop`, which it manages.
pub struct Two {
    pub desk: World,
    pub laptop: World,
    hidden: Hidden,
}

impl Two {
    pub fn new() -> Self {
        let two = Self {
            desk: World::new(),
            laptop: World::new(),
            hidden: Hidden::default(),
        };
        fs::create_dir(two.ssh("")).unwrap();
        for (name, private, public) in cached_keys() {
            let path = two.ssh(name);
            fs::write(&path, private).unwrap();
            chmod(&path, 0o600);
            fs::write(two.ssh(&format!("{name}.pub")), public).unwrap();
        }
        let folder = two.ssh("");
        let folder = folder.to_str().unwrap().trim_end_matches('/');
        let name = cached_user();
        fs::copy(two.ssh("user.pub"), two.ssh("authorized")).unwrap();
        two.know("host");
        fs::write(
            two.ssh("config"),
            format!(
                "Host *\nHostName desk.example\nUser {}\nIdentityFile {folder}/user\n\
                 IdentitiesOnly yes\nIdentityAgent none\nUserKnownHostsFile {folder}/known\n\
                 GlobalKnownHostsFile /dev/null\nProxyCommand {folder}/proxy\n",
                name.trim()
            ),
        )
        .unwrap();
        // The name of the folder is there to find the process with.
        two.script(
            "proxy",
            &format!("TEST_SSHD={folder} exec {} --skip {folder}", test_program()),
        );
        symlink(env!("CARGO_BIN_EXE_fleet"), two.ssh("fleet")).unwrap();
        two.serve(&[]);
        two.configure(&[]);
        two
    }

    pub fn ssh(&self, name: &str) -> PathBuf {
        self.desk.path("ssh").join(name)
    }

    /// A program for `ssh`, `sshd` or this route. The connection is its input
    /// and its descriptor 3.
    pub fn script(&self, name: &str, line: &str) {
        let text = format!("#!/bin/sh\nexec 3>&1 >/dev/null 2>&1\n{line}\n");
        fs::write(self.ssh(name), text).unwrap();
        chmod(&self.ssh(name), 0o755);
    }

    /// Which key `ssh` expects from the host.
    pub fn know(&self, key: &str) {
        let public = fs::read_to_string(self.ssh(&format!("{key}.pub"))).unwrap();
        fs::write(self.ssh("known"), format!("desk.example {public}")).unwrap();
    }

    /// The settings of `sshd`. The worker only sees the folders of this test.
    pub fn serve(&self, more: &[(&str, String)]) {
        let folder = self.ssh("");
        let folder = folder.to_str().unwrap().trim_end_matches('/');
        let home = self.laptop.path("private");
        let (home, root) = (home.display(), self.laptop.root());
        let mut variables = format!(
            "HOME={home} ZDOTDIR={home} BASH_ENV={home}/.zshenv FLEET_HOME={}",
            root.display()
        );
        #[cfg(feature = "crash-test")]
        {
            if fleet::crash::skips_flushes() {
                variables += " FLEET_NO_FLUSH=1";
            }
            if fleet::crash::fast_measure() {
                variables += " FLEET_FAST_MEASURE=1";
            }
            if fleet::crash::days_later() > 0 {
                variables += &format!(" FLEET_DAYS_LATER={}", fleet::crash::days_later());
            }
        }
        for (name, value) in more {
            variables += &format!(" {name}={value}");
        }
        fs::write(
            self.ssh("sshd_config"),
            format!(
                "HostKey {folder}/host\nAuthorizedKeysFile {folder}/authorized\n\
                 PasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\n\
                 StrictModes no\nPidFile none\nPermitUserRC no\nSetEnv {variables}\n"
            ),
        )
        .unwrap();
    }

    /// Does the work with a jump host in between, for which `sshd` of this test
    /// stands in too. That one can only reach the target over TCP, so this route
    /// has a port: on the loopback network, for one connection, and only during
    /// the work.
    pub fn behind_jump<T: Send>(&self, work: impl FnOnce() -> T + Send) -> T {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let old = fs::read_to_string(self.ssh("config")).unwrap();
        let jump = format!(
            "Host jump\nHostName jump.example\nStrictHostKeyChecking ask\nHost desk\n\
             HostName 127.0.0.1\nPort {port}\nHostKeyAlias desk.example\nProxyJump jump\n{old}"
        );
        fs::write(self.ssh("config"), jump).unwrap();
        let result = thread::scope(|threads| {
            let work = threads.spawn(work);
            let mut target = None;
            while !work.is_finished() {
                match listener.accept() {
                    Ok((connection, _)) if target.is_none() => {
                        connection.set_nonblocking(false).unwrap();
                        target = Some(sshd(&self.ssh(""), connection));
                    }
                    _ => thread::sleep(Duration::from_millis(2)),
                }
            }
            if let Some(mut target) = target {
                target.wait().unwrap();
            }
            work.join().unwrap()
        });
        fs::write(self.ssh("config"), old).unwrap();
        result
    }

    /// Writes the configuration of the controller with some parts replaced.
    pub fn configure(&self, changes: &[(&str, &str)]) {
        let mut text = format!(
            "schema = 1\nowner = \"alice\"\n\n[targets.laptop]\nplatform = \"{}\"\n\
             transport = \"ssh\"\nssh = \"desk\"\nfleet = \"{}\"\nssh_config = \"{}\"\n\
             profiles = [\"work\"]\n\n[targets.laptop.products.codex]\nskills = \"{}\"\n\n\
             [profiles.work]\nskills = [\"{SKILL}\"]\n",
            platform(),
            self.ssh("fleet").display(),
            self.ssh("config").display(),
            self.laptop.path("skills").display()
        );
        for (from, to) in changes {
            assert!(text.contains(from), "{from}");
            text = text.replace(from, to);
        }
        fs::write(self.desk.path("fleet.toml"), text).unwrap();
    }

    pub fn desired(&self) -> Desired {
        let checked = self.desk.checked();
        checked
            .desired
            .unwrap_or_else(|| panic!("{:?}", checked.report))
    }

    pub fn offer(&self) -> Offer {
        let offer = offered_as(&self.laptop, "laptop", "alice");
        self.hide(offer.code.shown());
        offer
    }

    pub fn hide(&self, text: String) {
        self.hidden.hide(text);
    }

    /// The secrets that are stored at this moment.
    pub fn hide_stored(&self) {
        let known = self.desk.root().join("paired/laptop.json");
        for file in [self.laptop.root().join("pairing.json"), known] {
            self.hidden.hide_stored(file);
        }
    }

    pub fn accept(&self, code: &Code) -> Result<Enrolment, Error> {
        self.accept_within(code, LIMIT)
    }

    pub fn accept_within(&self, code: &Code, limit: Duration) -> Result<Enrolment, Error> {
        let (root, desired, id) = (self.desk.root(), self.desired(), id());
        let result = remote::accept(&root, &desired, &id, code, limit);
        self.hide_stored();
        self.print(format!("{result:?}"));
        result
    }

    pub fn pair(&self) -> Paired {
        self.accept(&self.offer().code).unwrap();
        self.paired().unwrap()
    }

    /// What the controller keeps.
    pub fn paired(&self) -> Option<Paired> {
        let bytes = fs::read(self.desk.root().join("paired/laptop.json")).ok()?;
        Some(decode(&bytes).unwrap())
    }

    /// What the target keeps.
    pub fn pairing(&self) -> Option<Pairing> {
        stored_pairing(&self.laptop)
    }

    pub fn refresh(&self) -> Result<Status, Error> {
        self.refresh_within(LIMIT)
    }

    pub fn refresh_within(&self, limit: Duration) -> Result<Status, Error> {
        let (root, desired) = (self.desk.root(), self.desired());
        let result = remote::refresh(&root, &desired, &id(), limit, clock);
        self.print(format!("{result:?}"));
        result.map(|refreshed| refreshed.status)
    }

    /// Why the last refresh gave no values.
    pub fn failure(&self) -> Error {
        let status = self.refresh().unwrap();
        let failure = status.cpu.reading.failure.expect("a failure").error;
        assert_eq!(status.disk.reading.failure.unwrap().error, failure);
        failure
    }

    pub fn print(&self, text: String) {
        self.hidden.print(text);
    }

    /// The program on the controller, or on the target.
    pub fn fleet(&self, world: &World, args: &[&str]) -> std::process::Output {
        let out = world.fleet(args);
        self.print(stdout(&out) + &stderr(&out));
        out
    }

    /// The same in a terminal, with this answer to its question.
    pub fn typed(&self, world: &World, args: &[&str], keys: &str) -> Done {
        let terminal = Terminal::start(world.command(args));
        if terminal.wait() {
            terminal.answer(keys);
        }
        let done = terminal.end();
        self.hide_stored();
        self.hidden.print_screen(&done);
        done
    }

    /// What `ssh` and `sshd` use. No command may change it.
    pub fn settings(&self) -> Vec<String> {
        let all = snapshot(&self.ssh(""));
        // Only `sshd` and this route write these.
        let logs = ["log", "wire", "pid"].map(|name| format!("{:?}", self.ssh(name)));
        let is_log = |line: &str| logs.iter().any(|log| line.starts_with(log));
        let folder = format!("{:?}", self.ssh(""));
        let folder = folder.trim_end_matches("/\"");
        all.into_iter()
            .filter(|line| !is_log(line) && !line.starts_with(&format!("{folder}/\" ")))
            .collect()
    }

    /// Everything on both computers, apart from what `fleet status` stores on
    /// the controller.
    pub fn both(&self) -> Vec<String> {
        let mut all = self.laptop.state();
        all.extend(self.laptop.untouched());
        all.extend(self.desk.untouched());
        all.extend(self.settings());
        let names = [
            "/fleet/status",
            "/fleet/history",
            "/fleet/averages",
            "/fleet/gaps",
            ".lock-status",
        ];
        let status = |line: &String| names.iter().any(|name| line.contains(name));
        let root = format!("{:?} ", self.desk.root());
        let own = self.desk.state().into_iter();
        all.extend(own.filter(|line| !status(line) && !line.starts_with(&root)));
        all
    }

    /// The bytes that each connection sent and got, with all that `ssh` adds. The
    /// oldest connection comes first.
    pub fn wire(&self) -> Vec<[u64; 2]> {
        self.is_quiet();
        let text = fs::read_to_string(self.ssh("wire")).unwrap_or_default();
        let mut all = BTreeMap::new();
        for line in text.lines() {
            let words: Vec<u64> = line.split(' ').map(|word| word.parse().unwrap()).collect();
            let [start, process, side, bytes] = words[..] else {
                panic!("{line}")
            };
            all.entry((start, process)).or_insert([0, 0])[side as usize] += bytes;
        }
        all.into_values().collect()
    }

    /// The processes of this route at this moment.
    pub fn processes(&self) -> Vec<String> {
        let folder = self.ssh("");
        let folder = folder.to_str().unwrap().trim_end_matches('/');
        let all = run("/bin/ps", &["-axww", "-o", "pid=,args="]);
        let all = String::from_utf8_lossy(&all);
        let here = all.lines().filter(|line| line.contains(folder));
        here.map(str::to_owned).collect()
    }

    /// Waits until every process of this route has gone. `sshd` needs a moment
    /// to notice that the other side has.
    pub fn is_quiet(&self) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let left = self.processes();
            if left.is_empty() {
                return;
            }
            assert!(Instant::now() < deadline, "still there: {left:#?}");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// At the end of every test: no process is left, and nothing secret was shown.
impl Drop for Two {
    fn drop(&mut self) {
        if thread::panicking() {
            return;
        }
        self.is_quiet();
        let log = fs::read_to_string(self.ssh("log")).unwrap_or_default();
        self.print(log);
        self.hidden.check();
    }
}

pub fn id() -> TargetId {
    "laptop".parse().unwrap()
}

/// This test program again, as a helper.
pub fn test_program() -> String {
    let program = std::env::current_exe().unwrap();
    format!("{} other_process --exact --nocapture", program.display())
}

pub fn run(program: &str, args: &[&str]) -> Vec<u8> {
    let out = Command::new(program).args(args).output().unwrap();
    assert!(out.status.success(), "{program}: {out:?}");
    out.stdout
}

fn cached_user() -> &'static str {
    static USER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    USER.get_or_init(|| String::from_utf8(run("/usr/bin/id", &["-un"])).unwrap())
}

type KeyPair = (&'static str, Vec<u8>, Vec<u8>);

fn cached_keys() -> &'static [KeyPair] {
    static KEYS: std::sync::OnceLock<Vec<KeyPair>> = std::sync::OnceLock::new();
    KEYS.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        ["host", "other-host", "user", "other-user"]
            .into_iter()
            .map(|name| {
                let path = dir.path().join(name);
                key(&path);
                let private = fs::read(&path).unwrap();
                let public = fs::read(dir.path().join(format!("{name}.pub"))).unwrap();
                (name, private, public)
            })
            .collect()
    })
}

fn key(path: &Path) {
    let path = path.to_str().unwrap();
    let args = ["-q", "-t", "ed25519", "-N", "", "-C", "test", "-f", path];
    run("/usr/bin/ssh-keygen", &args);
}

/// What the test `other_process` of every user of this route does: what a script
/// starts it for. A normal run of the tests has no job.
pub fn perform() {
    if let Some(folder) = std::env::var_os("TEST_SSHD") {
        connect(Path::new(&folder));
    }
    if let Ok(job) = std::env::var("TEST_WORKER") {
        only_first(&job);
    }
}

/// The answers of a worker that is held in the middle of its work.
struct Holding(File);

impl Write for Holding {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !bytes.windows(10).any(|part| part == b"\"progress\"") {
            return self.0.write_all(bytes);
        }
        let folder = PathBuf::from(std::env::var_os("TEST_HELD").unwrap());
        fs::write(folder.join("held"), "").unwrap();
        while !folder.join("go").exists() {
            thread::sleep(Duration::from_millis(5));
        }
        loop {
            self.0.write_all(bytes)?;
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Serves like the program itself, in this process.
fn hold() {
    let folder = |name| PathBuf::from(std::env::var_os(name).unwrap());
    let (root, home) = (folder("FLEET_HOME"), folder("HOME"));
    let here = fleet::look::Here {
        root: &root,
        home: Some(&home),
        clock,
        places: None,
    };
    let measure = || panic!("nobody asks how busy this computer is");
    let served = fleet::worker::serve(io::stdin(), Holding(third()), &here, measure);
    std::process::exit(served.is_err().into());
}

const SLOW_PROOF: Duration = Duration::from_millis(1300);
const SLOW_ANSWER: Duration = Duration::from_millis(900);

/// A worker that says as many things as asked, and then stays silent until the
/// other side goes away. Or `slow`: it says all, but takes its time before it
/// answers a proof and a question. Or `deaf`: it stays a while after the other
/// side has gone, and so keeps a connection that nobody ended. Or `chatty`: it says
/// three times how far it is before it answers a question. Or `endless`: it never
/// stops saying that. Or `old`: it says that it speaks the protocol from before 0.5.0.
///
/// Or `held`: it serves by itself, and stops at the first time that it says how far it
/// is, until there is a file `go`. From then on it says that until nobody listens.
fn only_first(job: &str) {
    if job == "held" {
        return hold();
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_fleet"))
        .arg("worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    // Open until the end: the other side must not see that nothing more comes.
    let mut answers = third();
    let waits = match job {
        "slow" => vec![Duration::ZERO, SLOW_PROOF, SLOW_ANSWER],
        "old" => vec![Duration::ZERO; 3],
        "deaf" | "endless" => vec![Duration::ZERO; 2],
        "chatty" => vec![Duration::ZERO; 3],
        count => vec![Duration::ZERO; count.parse().unwrap()],
    };
    let progress = reply(&Reply::Progress(Progress {
        items: 7,
        bytes: 3 << 30,
        at: Some("/a\n\u{1b}[2J/".to_owned() + &"日本".repeat(60)),
    }));
    for (count, wait) in waits.into_iter().enumerate() {
        input.write_all(&next(&mut io::stdin())).unwrap();
        thread::sleep(wait);
        if job == "chatty" && count == 2 {
            for _ in 0..3 {
                answers.write_all(&progress).unwrap();
                thread::sleep(PACE + Duration::from_millis(50));
            }
        }
        let mut answer = next(&mut output);
        if job == "old" && count == 0 {
            let now = br#""minor":1}"#;
            let at = answer.windows(now.len()).position(|part| part == now);
            answer[at.unwrap() + now.len() - 2] = b'0';
        }
        answers.write_all(&answer).unwrap();
    }
    while job == "endless" && answers.write_all(&progress).is_ok() {
        thread::sleep(Duration::from_millis(20));
    }
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
    if job == "deaf" {
        thread::sleep(Duration::from_secs(1));
    }
    drop(input);
    child.wait().unwrap();
    std::process::exit(0);
}

/// Puts a helper where the controller expects Fleet on the target.
pub fn replace_fleet(two: &Two, line: &str) {
    two.script("helper", line);
    let (from, to) = (two.ssh("fleet"), two.ssh("helper"));
    two.configure(&[(from.to_str().unwrap(), to.to_str().unwrap())]);
}

pub fn silent_after(two: &Two, count: usize) {
    with_worker(two, &count.to_string());
}

/// What `only_first` does on the target from now on.
pub fn with_worker(two: &Two, job: &str) {
    let folder = two.ssh("");
    let folder = folder.display();
    let line = format!("TEST_WORKER={job} exec {} --skip {folder}", test_program());
    replace_fleet(two, &line);
}

/// The descriptor that a script keeps apart from what this program prints.
#[allow(unsafe_code)]
pub fn third() -> File {
    // Only a script of this route starts such a process, and opens it.
    unsafe { OwnedFd::from_raw_fd(3) }.into()
}

/// The job of a `ProxyCommand`: `sshd` for one connection. It wants a connected
/// socket, also where pipes would do.
pub fn connect(folder: &Path) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (server, from) = listener.accept().unwrap();
    assert_eq!(from, client.local_addr().unwrap());
    drop(listener);
    let mut child = sshd(folder, server);
    fs::write(folder.join("pid"), std::process::id().to_string()).unwrap();
    let mut wire = File::options();
    let wire = wire.create(true).append(true).open(folder.join("wire"));
    let wire = wire.unwrap();
    let mut up = client.try_clone().unwrap();
    let log = wire.try_clone().unwrap();
    // The number of a process says nothing about its age: they start again at the
    // bottom after the last one.
    let start = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let name = format!("{} {}", start.as_micros(), std::process::id());
    let own = name.clone();
    // In bytes per second, for what goes to the target.
    let slow = fs::read_to_string(folder.join("slow")).ok();
    let slow: Option<u32> = slow.map(|slow| slow.parse().unwrap());
    thread::spawn(move || {
        let _ = copy(&mut io::stdin(), &mut up, (&log, &own), 0, slow);
        let _ = up.shutdown(Shutdown::Write);
    });
    let _ = copy(&mut { client }, &mut third(), (&wire, &name), 1, None);
    // A closed connection ends `sshd`. This process has nothing more to wait for
    // than that.
    let _ = child.wait();
    std::process::exit(0);
}

fn sshd(folder: &Path, connection: TcpStream) -> Child {
    let connection = OwnedFd::from(connection);
    let mut sshd = Command::new("/usr/sbin/sshd");
    sshd.args(["-i", "-f"])
        .arg(folder.join("sshd_config"))
        .arg("-E")
        .arg(folder.join("log"))
        .stdin(Stdio::from(connection.try_clone().unwrap()))
        .stdout(Stdio::from(connection));
    sshd.spawn().unwrap()
}

/// Gives the program its own terminal, where `ssh` can find a person even though
/// its three streams go elsewhere.
#[allow(unsafe_code)]
pub fn own_terminal(command: &mut Command) {
    let take = || {
        rustix::process::setsid()?;
        rustix::process::ioctl_tiocsctty(std::io::stdin())?;
        Ok(())
    };
    // Two system calls and nothing else, which is allowed before exec.
    unsafe { command.pre_exec(take) };
}

/// Notes the bytes before it hands them on, because `ssh` can end this process at
/// any moment after that.
fn copy(
    from: &mut impl Read,
    to: &mut impl Write,
    (mut wire, name): (&File, &str),
    side: u8,
    slow: Option<u32>,
) -> io::Result<()> {
    let mut part = [0; 64 * 1024];
    loop {
        match from.read(&mut part)? {
            0 => return Ok(()),
            count => {
                let line = format!("{name} {side} {count}\n");
                wire.write_all(line.as_bytes())?;
                to.write_all(&part[..count])?;
                if let Some(slow) = slow {
                    thread::sleep(Duration::from_secs(1) * count as u32 / slow);
                }
            }
        }
        to.flush()?;
    }
}
