//! The real program in a terminal, and what it leaves in the skills folder.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::ops::{Deref, DerefMut};
use std::os::fd::OwnedFd;
use std::os::unix::fs::symlink;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::failure::Failure;
use fleet::inspect::RunReport;
use fleet::measure::clock;
use fleet::model::*;
use fleet::plan::{Outcome, read_owner};
use fleet::rollback::propose;
use fleet::store::{Journal, STORE_LOCK};
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Termios, tcgetattr};

use crate::world::*;

pub const QUESTION: &str = "Anything else changes nothing: ";
/// The end of the question for a code.
pub const CODE_QUESTION: &str = "(stays hidden): ";

/// Ends with the test. After a failed test nobody would answer its question.
pub struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        // An error if it has ended already.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Deref for Running {
    type Target = Child;

    fn deref(&self) -> &Child {
        &self.0
    }
}

impl DerefMut for Running {
    fn deref_mut(&mut self) -> &mut Child {
        &mut self.0
    }
}

/// The program in a terminal of its own. Standard output goes elsewhere.
pub struct Terminal {
    pub child: Running,
    pub keyboard: File,
    /// The settings of the terminal before the program could change them.
    pub before: Termios,
    pub asked: Receiver<()>,
    pub paused: Receiver<String>,
    pub screen: JoinHandle<String>,
    pub stdout: JoinHandle<Vec<u8>>,
}

/// The whole system shares a few hundred terminals, and closed ones take a moment
/// to come back.
fn new_terminal() -> OwnedFd {
    for _ in 0..300 {
        if let Ok(terminal) = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY) {
            // Otherwise the program holds its own terminal open.
            fcntl_setfd(&terminal, FdFlags::CLOEXEC).unwrap();
            return terminal;
        }
        thread::sleep(Duration::from_millis(100));
    }
    panic!("the system has no free terminal");
}

impl Terminal {
    pub fn start(command: Command) -> Self {
        Self::open(command, None, Stdio::piped())
    }

    /// The keys are typed before the program starts, so surely before it asks.
    pub fn typed_ahead(command: Command, keys: &str) -> Self {
        Self::with(command, keys, None, Stdio::piped())
    }

    /// Gives this answer as soon as the question is there.
    pub fn open(command: Command, answer: Option<&'static str>, stdout: Stdio) -> Self {
        Self::with(command, "", answer, stdout)
    }

    fn with(
        mut command: Command,
        ahead: &str,
        answer: Option<&'static str>,
        stdout: Stdio,
    ) -> Self {
        let screen = new_terminal();
        grantpt(&screen).unwrap();
        unlockpt(&screen).unwrap();
        let name = ptsname(&screen, Vec::new()).unwrap();
        let user: OwnedFd = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap()
            .into();
        let before = tcgetattr(&user).unwrap();
        let mut screen = File::from(screen);
        screen.write_all(ahead.as_bytes()).unwrap();
        let mut child = command
            .stdin(user.try_clone().unwrap())
            .stderr(user)
            .stdout(stdout)
            .spawn()
            .unwrap();
        // It still holds this side of the terminal open.
        drop(command);
        let out = child.stdout.take();
        let stdout = thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut out) = out {
                out.read_to_end(&mut bytes).unwrap();
            }
            bytes
        });
        let keyboard = screen.try_clone().unwrap();
        let mut keys = screen.try_clone().unwrap();
        let (tell, asked) = channel();
        let (tell_pause, paused) = channel();
        let screen = thread::spawn(move || {
            let (mut text, mut bytes, mut pauses) = (Vec::new(), [0; 4096], 0);
            // Linux gives an error at the end, macOS nothing.
            let asks = |text: &[u8]| contains(text, QUESTION) || contains(text, CODE_QUESTION);
            while let Ok(count @ 1..) = screen.read(&mut bytes) {
                let had = asks(&text);
                text.extend(&bytes[..count]);
                if !had && asks(&text) {
                    if let Some(answer) = answer {
                        keys.write_all(answer.as_bytes()).unwrap();
                    }
                    let _ = tell.send(());
                }
                // A line that is not complete yet does not count.
                let shown = String::from_utf8_lossy(&text);
                let lines = shown.split_inclusive('\n').filter(|l| l.ends_with('\n'));
                let names: Vec<_> = lines.filter_map(|l| l.split_once("paused at: ")).collect();
                for (_, name) in &names[pauses..] {
                    let _ = tell_pause.send(name.trim().to_owned());
                }
                pauses = names.len();
            }
            String::from_utf8(text).unwrap()
        });
        Self {
            child: Running(child),
            keyboard,
            before,
            asked,
            paused,
            screen,
            stdout,
        }
    }

    /// Waits for the question, or for the end of the program if it asks nothing.
    pub fn wait(&self) -> bool {
        self.asked.recv().is_ok()
    }

    pub fn answer(&self, keys: &str) {
        (&self.keyboard).write_all(keys.as_bytes()).unwrap();
    }

    /// Waits until the program pauses. `false` if it ended.
    pub fn pauses(&self) -> bool {
        self.pause().is_some()
    }

    /// The name of the step at which it waits.
    pub fn pause(&self) -> Option<String> {
        self.paused.recv().ok()
    }

    pub fn end(mut self) -> Done {
        let status = self.child.wait().unwrap();
        Done {
            exit: status.code(),
            signal: status.signal(),
            screen: self.screen.join().unwrap(),
            stdout: self.stdout.join().unwrap(),
        }
    }
}

/// The code in the message of a command that needs a yes and had nobody to ask.
pub fn code_in(out: &Output) -> String {
    let Failure { error, .. } = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let message = error.to_string();
    let (_, rest) = message.split_once("'--yes ").expect("a code");
    rest.split_once('\'').unwrap().0.to_owned()
}

/// The question and the code of a `--review`.
pub fn reviewed(out: &Output) -> (String, String) {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let review: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["schema"], "fleet.operation-review");
    let text = |name: &str| review["data"][name].as_str().unwrap().to_owned();
    (text("question"), text("approval_code"))
}

/// Checks that a `--review` says why it is not possible, and that nobody can say yes to it.
pub fn is_no_question(out: &Output) {
    let review: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["schema"], "fleet.operation-review");
    let data = &review["data"];
    assert_eq!(data["proposal"]["refused"].as_array().unwrap().len(), 1);
    assert!(data["question"].is_null() && data["approval_code"].is_null());
    assert_ne!(out.status.code(), Some(0));
}

pub fn contains(text: &[u8], part: &str) -> bool {
    text.windows(part.len()).any(|w| w == part.as_bytes())
}

#[derive(Debug)]
pub struct Done {
    pub exit: Option<i32>,
    pub signal: Option<i32>,
    pub screen: String,
    pub stdout: Vec<u8>,
}

impl Done {
    pub fn text(&self) -> String {
        String::from_utf8(self.stdout.clone()).unwrap() + &self.screen
    }

    pub fn error(&self) -> ErrorCode {
        let Failure { error, action } =
            decode(&self.stdout).unwrap_or_else(|e| panic!("{e}: {self:?}"));
        assert_eq!(self.exit, Some(i32::from(error.code.exit_code())));
        let can_repeat = action.expect("it says whether it began").can_repeat;
        // Nothing that asks a question can be given again without looking first.
        assert!(error.code != ErrorCode::OutcomeUnknown || !can_repeat);
        error.code
    }

    pub fn report(&self) -> RunReport {
        decode(&self.stdout).unwrap_or_else(|e| panic!("{e}: {self:?}"))
    }
}

pub fn applying(world: &World, run: &RunId, options: &[&str]) -> Command {
    let run = run.to_string();
    world.command(&[&["apply", &run], options].concat())
}

pub fn answered(command: Command, keys: &str) -> Done {
    let terminal = Terminal::start(command);
    if terminal.wait() {
        terminal.answer(keys);
    }
    terminal.end()
}

/// `yes` to the question, and the answer as JSON.
pub fn apply(world: &World, run: &RunId) -> Done {
    answered(applying(world, run, &["--json"]), "yes\n")
}

pub fn applied(world: &World) -> Plan {
    let plan = world.planned();
    let done = apply(world, &plan.run);
    assert_eq!(done.report().state, Some(RunState::Committed), "{done:?}");
    assert_eq!(done.exit, Some(0));
    plan
}

/// Only looks, and says the same twice.
pub fn inspected(world: &World, run: &RunId) -> (RunReport, Option<i32>) {
    let before = (world.state(), world.untouched());
    let out = world.fleet(&["inspect", &run.to_string(), "--json"]);
    assert_eq!((world.state(), world.untouched()), before);
    let report: RunReport = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    (report, out.status.code())
}

pub fn owner(world: &World, name: &str) -> Option<OwnerRecord> {
    read_owner(&world.store(), world.skill(name).to_str().unwrap()).unwrap()
}

/// Things of the user in the same folder, which have nothing to do with Fleet.
pub fn bystanders(world: &World) {
    let folder = world.path("skills");
    fs::write(folder.join("notes.txt"), "mine").unwrap();
    fs::create_dir(folder.join("own-skill")).unwrap();
    fs::write(folder.join("own-skill/SKILL.md"), "mine too").unwrap();
    symlink("own-skill", folder.join("a-link")).unwrap();
    symlink("nowhere", folder.join("a-dead-link")).unwrap();
    fs::write(folder.join(".fleet-hidden"), "").unwrap();
    chmod(&folder.join("notes.txt"), 0o600);
}

pub fn bystanders_now(folder: &Path) -> Vec<String> {
    let names = [
        "notes.txt",
        "own-skill",
        "a-link",
        "a-dead-link",
        ".fleet-hidden",
    ];
    names
        .iter()
        .flat_map(|n| snapshot(&folder.join(n)))
        .collect()
}

pub fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

pub fn inspected_state(world: &World, run: &RunId) -> (RunReport, Option<i32>) {
    let out = world.fleet(&["inspect", run.as_str(), "--json"]);
    (decode(&out.stdout).unwrap(), out.status.code())
}

pub fn edit(file: &Path) {
    let folder = file.parent().unwrap();
    force(folder, || {
        fs::remove_file(file).unwrap();
        fs::write(file, "edited by alice").unwrap();
    });
}

pub fn quick(world: &World, plan: &Plan, variables: &[(&str, String)]) -> Terminal {
    let command = applying(world, &plan.run, &["--json"]);
    quickly(command, variables)
}

/// Any command that may ask something, without waiting for the disk.
pub fn quickly(mut command: Command, variables: &[(&str, String)]) -> Terminal {
    command.env("FLEET_NO_FLUSH", "1");
    command.envs(variables.iter().map(|(name, value)| (name, value)));
    Terminal::open(command, Some("yes\n"), Stdio::piped())
}

/// Does the work in a few threads, because most time goes to waiting.
/// Caps concurrency on macOS to avoid kernel lock contention when spawning many processes.
pub fn each<T: Sync>(work: &[T], job: impl Fn(&T) + Sync) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let limit = if std::env::var_os("NEXTEST_RUN_ID").is_some() {
        if cfg!(target_os = "macos") { 3 } else { 4 }
    } else if cfg!(target_os = "macos") {
        4
    } else {
        6
    };
    let count = limit.min(work.len().max(1));
    thread::scope(|threads| {
        for _ in 0..count {
            threads.spawn(|| {
                while let Some(item) =
                    work.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                {
                    job(item);
                }
            });
        }
    });
}

/// Runs `work` for step 1, 2, ... up to `most`, stopping early once a step returns `false`.
/// Returns how many steps returned `true`.
#[cfg(feature = "crash-test")]
pub fn until_done(most: usize, work: impl Fn(usize) -> bool + Sync) -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(1);
    let end = AtomicUsize::new(most.saturating_add(1));
    let count = AtomicUsize::new(0);
    each(&[(); 6], |()| {
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            if at >= end.load(Ordering::Relaxed) {
                return;
            }
            if work(at) {
                count.fetch_add(1, Ordering::Relaxed);
            } else {
                end.fetch_min(at, Ordering::Relaxed);
                return;
            }
        }
    });
    count.into_inner()
}

pub const MINE: &str = "alice made this";

/// Everywhere in the folder where the user's own item is.
pub fn mine(folder: &Path) -> Vec<PathBuf> {
    let is_mine = |path: &PathBuf| {
        let read = |path: &Path| fs::read(path).is_ok_and(|b| b == MINE.as_bytes());
        let is_link = path.is_symlink();
        fs::read_link(path).is_ok_and(|link| link == Path::new(MINE))
            || !is_link && (read(path) || read(&path.join("SKILL.md")))
    };
    let paths = names(folder).into_iter().map(|name| folder.join(name));
    paths.filter(is_mine).collect()
}

pub fn link_text(path: &Path) -> Option<String> {
    fs::read_link(path).ok().map(|l| l.to_str().unwrap().into())
}

/// Installed by a first run: both skills. Stored: a plan to undo that run, so to
/// take `other` away and to put back the old `format-note`, which does not
/// require it.
pub fn before_going_back() -> (World, Plan, Plan) {
    let world = World::new();
    world.pin_alone("1.0.0");
    world.install("format-note");
    let (first, back) = go_back(&world);
    (world, first, back)
}

/// Carries out an update to 2.0.0, and stores a plan to undo it.
pub fn go_back(world: &World) -> (Plan, Plan) {
    world.pin("2.0.0");
    bystanders(world);
    let first = applied(world);
    let back = going_back(world, &first);
    (first, back)
}

/// Stores a plan to undo this.
pub fn going_back(world: &World, done: &Plan) -> Plan {
    let answer = propose(&world.store(), &world.root(), &done.run, clock).unwrap();
    let Outcome::Planned(back) = answer.outcome else {
        panic!("{answer:?}")
    };
    *back
}

/// A run as a process leaves it that was killed right after it claimed the ID.
pub fn claimed(world: &World, plan: &Plan) {
    let store = world.store();
    let lock = store.lock(STORE_LOCK).unwrap();
    let run = Run {
        id: plan.run.clone(),
        plan: plan.digest.clone(),
        owner: plan.body.owner.clone(),
        target: plan.body.target.clone(),
        actor: Actor {
            kind: ActorKind::Human,
            id: "alice".parse().unwrap(),
        },
        state: RunState::Authorized,
        changed_at_ms: clock(),
    };
    drop(Journal::start(&store, &lock, run).unwrap());
}

/// What a user does. The number is that of a change in the plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    File(usize),
    Folder(usize),
    Link(usize),
    Remove(usize),
    SpareFile(usize),
    SpareLink(usize),
    ProbeFile,
    EditOld,
    EditNew(usize),
    ReadOnly,
    ReplaceFolder,
}

/// Where the user put something, and whether anything was changed at all.
pub fn act(world: &World, plan: &Plan, act: Act) -> Option<PathBuf> {
    let name = |number: usize| world.skill(plan.body.changes[number - 1].name.as_str());
    let spare = |number| world.skill(&format!(".fleet-{}-{number}", plan.run));
    // A folder goes to the bin, so a test can see that nothing else happened to it.
    let clear = |path: PathBuf| {
        match path.is_dir() && !path.is_symlink() {
            true => fs::rename(&path, world.path("bin")).unwrap(),
            false => drop(fs::remove_file(&path)),
        }
        path
    };
    let file = |path: PathBuf| {
        fs::write(&path, MINE).unwrap();
        path
    };
    let link = |path: PathBuf| {
        symlink(MINE, &path).unwrap();
        path
    };
    let edited = |release: PathBuf| {
        let path = release.join("SKILL.md");
        path.exists().then(|| {
            force(&release, || {
                fs::remove_file(&path).unwrap();
                fs::write(&path, MINE).unwrap();
            });
            path
        })
    };
    let tree =
        |tree: &Option<Digest>| Path::new(&plan.body.releases).join(tree.as_ref().unwrap().hex());
    match act {
        Act::File(number) => Some(file(clear(name(number)))),
        Act::Folder(number) => {
            let path = clear(name(number));
            fs::create_dir(&path).unwrap();
            file(path.join("SKILL.md"));
            Some(path)
        }
        Act::Link(number) => Some(link(clear(name(number)))),
        Act::Remove(number) => {
            let path = name(number);
            let is_there = path.symlink_metadata().is_ok();
            is_there.then(|| clear(path))
        }
        Act::SpareFile(number) => Some(file(clear(spare(number)))),
        Act::SpareLink(number) => Some(link(clear(spare(number)))),
        Act::ProbeFile => Some(file(clear(world.skill(&format!(".fleet-{}-b", plan.run))))),
        Act::EditOld => edited(tree(&plan.body.changes[1].before)),
        Act::EditNew(number) => edited(tree(&plan.body.changes[number - 1].after)),
        Act::ReadOnly => {
            chmod(&world.path("skills"), 0o555);
            Some(world.path("skills"))
        }
        Act::ReplaceFolder => {
            fs::rename(world.path("skills"), world.path("moved")).unwrap();
            fs::create_dir(world.path("skills")).unwrap();
            Some(world.path("skills"))
        }
    }
}

/// A folder of the user with exactly the files of this skill as it is pinned now. The
/// rest is as a user has it, and not as Fleet makes it.
pub fn same_folder(world: &World, name: &str) {
    let folder = world.skill(name);
    let copied = Command::new("/bin/cp")
        .arg("-R")
        .args([&world.path("src").join(name), &folder])
        .status();
    assert!(copied.unwrap().success());
    fs::write(folder.join(".DS_Store"), "finder").unwrap();
    chmod(&folder.join("SKILL.md"), 0o600);
    chmod(&folder.join("scripts/run.sh"), 0o700);
    chmod(&folder.join("scripts"), 0o700);
    let old = std::time::SystemTime::UNIX_EPOCH + Duration::new(1_000_000_000, 7000);
    for path in ["SKILL.md", "scripts", ""] {
        let file = File::open(folder.join(path)).unwrap();
        file.set_modified(old).unwrap();
    }
}
