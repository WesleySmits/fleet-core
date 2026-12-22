//! `fleet apply` and `fleet inspect`, through the real program and a terminal.

#[allow(dead_code)]
mod support;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::thread::{self, JoinHandle};

use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::inspect::{Now, RunReport};
use fleet::measure::clock;
use fleet::model::*;
use fleet::plan::{owner_path, read_owner};
use fleet::store::{Journal, STORE_LOCK};
use rustix::process::Signal;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use world::*;

const QUESTION: &str = "Anything else changes nothing: ";

/// The program in a terminal of its own. Standard output goes elsewhere.
#[allow(dead_code)]
struct Terminal {
    child: Child,
    keyboard: File,
    asked: Receiver<()>,
    paused: Receiver<String>,
    screen: JoinHandle<String>,
    stdout: JoinHandle<Vec<u8>>,
}

#[allow(dead_code)]
impl Terminal {
    fn start(command: Command) -> Self {
        Self::open(command, None, Stdio::piped())
    }

    /// Gives this answer as soon as the question is there.
    fn open(mut command: Command, answer: Option<&'static str>, stdout: Stdio) -> Self {
        let screen = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&screen).unwrap();
        unlockpt(&screen).unwrap();
        let name = ptsname(&screen, Vec::new()).unwrap();
        let user: OwnedFd = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap())
            .unwrap()
            .into();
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
        let mut screen = File::from(screen);
        let keyboard = screen.try_clone().unwrap();
        let mut keys = screen.try_clone().unwrap();
        let (tell, asked) = channel();
        let (tell_pause, paused) = channel();
        let screen = thread::spawn(move || {
            let (mut text, mut bytes, mut pauses) = (Vec::new(), [0; 4096], 0);
            // Linux gives an error at the end, macOS nothing.
            while let Ok(count @ 1..) = screen.read(&mut bytes) {
                let had = contains(&text, QUESTION);
                text.extend(&bytes[..count]);
                if !had && contains(&text, QUESTION) {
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
            child,
            keyboard,
            asked,
            paused,
            screen,
            stdout,
        }
    }

    /// Waits for the question, or for the end of the program if it asks nothing.
    fn wait(&self) -> bool {
        self.asked.recv().is_ok()
    }

    fn answer(&self, keys: &str) {
        (&self.keyboard).write_all(keys.as_bytes()).unwrap();
    }

    /// Waits until the program pauses. `false` if it ended.
    fn pauses(&self) -> bool {
        self.pause().is_some()
    }

    /// The name of the step at which it waits.
    fn pause(&self) -> Option<String> {
        self.paused.recv().ok()
    }

    fn end(mut self) -> Done {
        let status = self.child.wait().unwrap();
        Done {
            exit: status.code(),
            signal: status.signal(),
            screen: self.screen.join().unwrap(),
            stdout: self.stdout.join().unwrap(),
        }
    }
}

fn contains(text: &[u8], part: &str) -> bool {
    text.windows(part.len()).any(|w| w == part.as_bytes())
}

#[derive(Debug)]
struct Done {
    exit: Option<i32>,
    signal: Option<i32>,
    screen: String,
    stdout: Vec<u8>,
}

#[allow(dead_code)]
impl Done {
    fn text(&self) -> String {
        String::from_utf8(self.stdout.clone()).unwrap() + &self.screen
    }

    fn error(&self) -> ErrorCode {
        let error: Error = decode(&self.stdout).unwrap_or_else(|e| panic!("{e}: {self:?}"));
        assert_eq!(self.exit, Some(i32::from(error.code.exit_code())));
        error.code
    }

    fn report(&self) -> RunReport {
        decode(&self.stdout).unwrap_or_else(|e| panic!("{e}: {self:?}"))
    }
}

fn applying(world: &World, run: &RunId, options: &[&str]) -> Command {
    let run = run.to_string();
    world.command(&[&["apply", &run], options].concat())
}

fn answered(command: Command, keys: &str) -> Done {
    let terminal = Terminal::start(command);
    if terminal.wait() {
        terminal.answer(keys);
    }
    terminal.end()
}

/// `yes` to the question, and the answer as JSON.
fn apply(world: &World, run: &RunId) -> Done {
    answered(applying(world, run, &["--json"]), "yes\n")
}

fn applied(world: &World) -> Plan {
    let plan = world.planned();
    let done = apply(world, &plan.run);
    assert_eq!(done.report().state, Some(RunState::Committed), "{done:?}");
    assert_eq!(done.exit, Some(0));
    plan
}

/// Only looks, and says the same twice.
fn inspected(world: &World, run: &RunId) -> (RunReport, Option<i32>) {
    let before = (world.state(), world.untouched());
    let out = world.fleet(&["inspect", &run.to_string(), "--json"]);
    assert_eq!((world.state(), world.untouched()), before);
    let report: RunReport = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    (report, out.status.code())
}

fn links(report: &RunReport) -> Vec<(&str, ChangeState, Option<Now>)> {
    let links = report.links.iter();
    links.map(|l| (l.name.as_str(), l.change, l.now)).collect()
}

fn owner(world: &World, name: &str) -> Option<OwnerRecord> {
    read_owner(&world.store(), world.skill(name).to_str().unwrap()).unwrap()
}

/// Things of the user in the same folder, which have nothing to do with Fleet.
fn bystanders(world: &World) {
    let folder = world.path("skills");
    fs::write(folder.join("notes.txt"), "mine").unwrap();
    fs::create_dir(folder.join("own-skill")).unwrap();
    fs::write(folder.join("own-skill/SKILL.md"), "mine too").unwrap();
    symlink("own-skill", folder.join("a-link")).unwrap();
    symlink("nowhere", folder.join("a-dead-link")).unwrap();
    fs::write(folder.join(".fleet-hidden"), "").unwrap();
    chmod(&folder.join("notes.txt"), 0o600);
}

fn bystanders_now(folder: &Path) -> Vec<String> {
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

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The link, the release behind it and the record all say the same.
fn assert_installed(world: &World, name: &str, plan: &Plan) {
    let link = name.parse().unwrap();
    let package = plan.body.package(&link, &world.package(name).tree);
    assert_eq!(
        fs::read_link(world.skill(name)).unwrap(),
        world.release(name)
    );
    for (path, executable) in [("scripts/run.sh", true), ("SKILL.md", false)] {
        let file = world.skill(name).join(path);
        let source = world.path("src").join(name).join(path);
        assert_eq!(fs::read(&file).unwrap(), fs::read(source).unwrap());
        let mode = fs::metadata(&file).unwrap().mode() & 0o777;
        assert_eq!(mode, if executable { 0o555 } else { 0o444 });
    }
    let expected = OwnerRecord {
        run: plan.run.clone(),
        package: package.unwrap().clone(),
        ..world.record(name)
    };
    let found = owner(world, name).unwrap();
    assert_eq!(found.target, plan.body.target);
    let target = found.target.clone();
    assert_eq!(found, OwnerRecord { target, ..expected });
}

#[test]
fn an_install_and_an_update_do_exactly_what_the_plan_says() {
    let world = World::new();
    bystanders(&world);
    let before = bystanders_now(&world.path("skills"));
    let all = names(&world.path("skills"));

    let first = applied(&world);
    for name in ["format-note", "other"] {
        assert_installed(&world, name, &first);
    }
    let mut expected = [&all[..], &["format-note".into(), "other".into()]].concat();
    expected.sort();
    assert_eq!(names(&world.path("skills")), expected);

    // Only one of the two packages changes.
    world.pin_each("2.0.0", "1.0.0");
    let other = (snapshot(&world.skill("other")), owner(&world, "other"));
    let second = world.planned();
    assert_eq!(second.body.changes.len(), 1);
    assert_eq!(second.body.relies_on.len(), 1);
    assert_eq!(second.body.changes[0].before, first.body.changes[1].after);
    let old = snapshot(&fs::read_link(world.skill("format-note")).unwrap());
    let done = apply(&world, &second.run);
    assert_eq!(done.report().state, Some(RunState::Committed));
    assert_installed(&world, "format-note", &second);
    assert_eq!(
        (snapshot(&world.skill("other")), owner(&world, "other")),
        other
    );
    // The old release stays.
    let releases = Path::new(&second.body.releases);
    let tree = second.body.changes[0].before.as_ref().unwrap();
    assert_eq!(snapshot(&releases.join(tree.hex())), old);

    assert_eq!(names(&world.path("skills")), expected);
    assert_eq!(bystanders_now(&world.path("skills")), before);
    assert_eq!(names(&world.root().join("staging")), [""; 0]);
}

/// The names of the events of a run, in order.
fn events(world: &World, run: &RunId) -> Vec<String> {
    let folder = world.root().join("runs").join(run.to_string());
    names(&folder)
        .iter()
        .map(|name| {
            let record: Record = decode(&fs::read(folder.join(name)).unwrap()).unwrap();
            match record.event {
                Event::Started(run) => format!("{:?}", run.state),
                Event::State(change) => format!("{:?}", change.state),
                Event::Intent(step) => format!("{:?} {}?", step.direction, step.change),
                Event::Done(step) => format!("{:?} {}", step.direction, step.change),
            }
        })
        .collect()
}

#[test]
fn the_journal_tells_every_step_and_what_was_there_before() {
    let world = World::new();
    world.install("format-note");
    world.pin("2.0.0");
    let plan = world.planned();
    let start = clock();
    assert_eq!(apply(&world, &plan.run).exit, Some(0));
    assert_eq!(
        events(&world, &plan.run),
        [
            "Authorized",
            "Prepared",
            "Switching",
            "Forward 1?",
            "Forward 1",
            "Forward 2?",
            "Forward 2",
            "Verifying",
            "Committed"
        ]
    );
    let history = world.store().read_run(&plan.run).unwrap().unwrap();
    let previous = &history.prepared().unwrap().previous;
    assert_eq!(*previous, [None, Some(RunId::from_random([9; 16]))]);
    let run = history.run();
    assert_eq!((&run.id, &run.plan), (&plan.run, &plan.digest));
    assert_eq!(run.owner, "alice".parse().unwrap());
    assert_eq!(run.target, plan.body.target);
    assert_eq!(run.actor.kind, ActorKind::Human);
    assert_eq!(run.actor.id, "alice".parse().unwrap());
    assert!(history.started_at_ms() >= start && run.changed_at_ms <= clock());
}

#[test]
fn only_yes_typed_after_the_question_is_an_approval() {
    let world = World::new();
    let plan = world.planned();
    let before = (world.state(), world.untouched());
    for keys in [
        "y\n",
        "\n",
        "no\n",
        "Yes\n",
        "YES\n",
        " yes\n",
        "yes \n",
        "yes!\n",
        "\u{4}",
        "yes\u{4}\u{4}",
        "no\nyes\n",
    ] {
        let done = answered(applying(&world, &plan.run, &["--json"]), keys);
        assert_eq!(done.error(), ErrorCode::NotApproved, "{keys:?}");
        assert_eq!(done.exit, Some(4));
        assert_eq!((world.state(), world.untouched()), before, "{keys:?}");
    }
    // Typed before the question, when nobody could have read the plan.
    let terminal = Terminal::start(applying(&world, &plan.run, &["--json"]));
    terminal.answer("yes\n");
    terminal.wait();
    // Now and then the program is slow enough to have seen all of it only later.
    terminal.answer("\n");
    let done = terminal.end();
    assert_eq!(done.error(), ErrorCode::NotApproved);
    assert_eq!((world.state(), world.untouched()), before);

    let done = answered(applying(&world, &plan.run, &[]), "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    // It showed what `fleet plan` showed, before it asked.
    let shown = done.screen.replace("\r\n", "\n");
    let (shown, _) = shown.split_once(QUESTION).unwrap();
    assert!(
        shown.contains(&format!("Digest: {}", plan.digest)),
        "{shown}"
    );
    assert!(shown.contains("format-note"), "{shown}");
}

#[test]
fn ctrl_c_at_the_question_changes_nothing() {
    let world = World::new();
    let plan = world.planned();
    let before = (world.state(), world.untouched());
    let mut command = support::process("own-terminal", &world.path("unused"));
    let program = applying(&world, &plan.run, &[]);
    command.env("TEST_PROGRAM", program.get_program());
    command.env("TEST_RUN", plan.run.to_string());
    for (name, value) in program.get_envs() {
        command.env(name, value.unwrap());
    }
    // A shell makes everything that it starts in the background ignore Ctrl-C.
    // Then the program goes on and reads the next answer.
    let mut shell = Command::new("/bin/sh");
    let ended = shell.args(["-c", "kill -INT $$"]).status().unwrap();
    let is_ignored = ended.signal() != Some(Signal::INT.as_raw());
    let done = answered(command, "\u{3}no\n");
    if is_ignored {
        let why = "this test ignores Ctrl-C itself, so the program had to read `no`";
        assert_eq!((done.exit, done.signal), (Some(4), None), "{why}: {done:?}");
        assert!(done.screen.contains("the answer was not yes"), "{done:?}");
    } else {
        let why = "Ctrl-C had to end the program";
        assert_eq!(done.signal, Some(Signal::INT.as_raw()), "{why}: {done:?}");
    }
    assert!(done.screen.contains(QUESTION));
    assert_eq!((world.state(), world.untouched()), before);
}

/// The jobs of this test binary when another test starts it.
#[test]
fn other_process() {
    let Some((job, _)) = support::job() else {
        return;
    };
    match job.as_str() {
        // Becomes the program, in a session that owns the terminal. Only then
        // does the terminal turn Ctrl-C into a signal.
        "own-terminal" => {
            use std::os::unix::process::CommandExt;
            rustix::process::setsid().unwrap();
            rustix::process::ioctl_tiocsctty(std::io::stdin()).unwrap();
            let run = std::env::var("TEST_RUN").unwrap();
            let program = std::env::var_os("TEST_PROGRAM").unwrap();
            panic!("{}", Command::new(program).args(["apply", &run]).exec());
        }
        other => panic!("{other}"),
    }
}

#[test]
fn without_a_person_at_a_terminal_nothing_is_approved() {
    let world = World::new();
    let plan = world.planned();
    let before = (world.state(), world.untouched());
    let run = plan.run.to_string();
    let check = |out: Output, how: &str| {
        let error: Error = decode(&out.stdout).unwrap_or_else(|e| panic!("{how}: {e} {out:?}"));
        assert_eq!(error.code, ErrorCode::ApprovalRequired, "{how}");
        assert_eq!(out.status.code(), Some(4), "{how}");
        assert_eq!((world.state(), world.untouched()), before, "{how}");
    };
    check(world.fleet(&["apply", &run, "--json"]), "no terminal");
    assert_eq!(world.fleet(&["apply", &run]).status.code(), Some(4));

    let piped = |command: &mut Command| {
        let mut child = command.stdin(Stdio::piped()).spawn().unwrap();
        // The program may be gone before it reads.
        let _ = child.stdin.take().unwrap().write_all(b"yes\nyes\n");
        child.wait_with_output().unwrap()
    };
    let mut command = world.command(&["apply", &run, "--json"]);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    check(piped(&mut command), "text piped in");

    let terminal = || {
        let side = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        grantpt(&side).unwrap();
        unlockpt(&side).unwrap();
        let name = ptsname(&side, Vec::new()).unwrap();
        let user = File::options()
            .read(true)
            .write(true)
            .open(name.to_str().unwrap());
        (File::from(side), user.unwrap())
    };
    // Only one of the two streams is a terminal.
    let (_other_side, user) = terminal();
    let mut command = world.command(&["apply", &run, "--json"]);
    command.stdout(Stdio::piped()).stderr(user);
    check(piped(&mut command), "input from a pipe");
    let (mut other_side, user) = terminal();
    other_side.write_all(b"yes\n").unwrap();
    let mut command = world.command(&["apply", &run, "--json"]);
    let command = command.stdin(user).stdout(Stdio::piped());
    let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
    // It must not ask. If it does, this is the answer.
    while child.try_wait().unwrap().is_none() {
        other_side.write_all(b"no\n").unwrap();
        thread::sleep(std::time::Duration::from_millis(20));
    }
    check(child.wait_with_output().unwrap(), "errors to a pipe");
}

/// Installed: both skills. Planned: a new version of `format-note`, which
/// relies on `other`.
fn before_an_update() -> (World, Plan) {
    let world = World::new();
    world.install("format-note");
    world.install("other");
    bystanders(&world);
    world.pin_each("2.0.0", "1.0.0");
    let plan = world.planned();
    assert_eq!(plan.body.relies_on.len(), 1);
    (world, plan)
}

fn edit(file: &Path) {
    let folder = file.parent().unwrap();
    force(folder, || {
        fs::remove_file(file).unwrap();
        fs::write(file, "edited by alice").unwrap();
    });
}

fn change_record(world: &World, name: &str, change: impl FnOnce(&mut OwnerRecord)) {
    let mut record = owner(world, name).unwrap();
    change(&mut record);
    world.write_record(&record, name);
}

fn change_identity(world: &World, change: impl FnOnce(&mut Identity)) {
    let path = world.root().join("identity.json");
    let mut identity: Identity = decode(&fs::read(&path).unwrap()).unwrap();
    change(&mut identity);
    fs::write(path, encode(&identity).unwrap()).unwrap();
}

fn old_release(world: &World) -> PathBuf {
    fs::read_link(world.skill("format-note")).unwrap()
}

type Change = fn(&World);

#[test]
fn whatever_changed_since_the_plan_stops_the_run() {
    use ErrorCode::*;
    // With the code, and whether the journal says it. The others are found
    // before there is a journal.
    let cases: [(&str, ErrorCode, bool, Change); 30] = [
        ("removed", OutdatedPlan, true, |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
        }),
        ("a file", NotManaged, true, |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            fs::write(w.skill("format-note"), "mine").unwrap();
        }),
        ("a folder", NotManaged, true, |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            fs::create_dir(w.skill("format-note")).unwrap();
            fs::write(w.skill("format-note").join("SKILL.md"), "mine").unwrap();
        }),
        ("another link", NotManaged, true, |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            symlink("own-skill", w.skill("format-note")).unwrap();
        }),
        (
            "a relative link to the same release",
            NotManaged,
            true,
            |w| {
                let release = old_release(w);
                fs::remove_file(w.skill("format-note")).unwrap();
                let relative = format!(
                    "../private/fleet/releases/{}",
                    release.file_name().unwrap().to_str().unwrap()
                );
                symlink(relative, w.skill("format-note")).unwrap();
            },
        ),
        ("a link to another release", NotManaged, true, |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            symlink(w.release("other"), w.skill("format-note")).unwrap();
        }),
        ("a real update by another plan", OutdatedPlan, true, |w| {
            let plan = w.planned();
            assert_eq!(apply(w, &plan.run).exit, Some(0));
        }),
        ("the folder was replaced", OutdatedPlan, true, |w| {
            fs::rename(w.path("skills"), w.path("moved")).unwrap();
            fs::create_dir(w.path("skills")).unwrap();
            for name in ["format-note", "other"] {
                fs::rename(w.path("moved").join(name), w.skill(name)).unwrap();
            }
        }),
        ("the folder is gone", MissingFile, true, |w| {
            fs::rename(w.path("skills"), w.path("moved")).unwrap();
        }),
        ("the folder is a link now", UnsafePath, true, |w| {
            fs::rename(w.path("skills"), w.path("moved")).unwrap();
            symlink("moved", w.path("skills")).unwrap();
        }),
        ("the folder is read-only", NotPermitted, true, |w| {
            chmod(&w.path("skills"), 0o555);
        }),
        ("the old release was edited", ModifiedRelease, true, |w| {
            edit(&old_release(w).join("SKILL.md"));
        }),
        (
            "a file was added to the old release",
            ModifiedRelease,
            true,
            |w| {
                let release = old_release(w);
                force(&release, || fs::write(release.join("new"), "mine").unwrap());
            },
        ),
        ("the old release is gone", MissingRelease, true, |w| {
            // Not every macOS renames a folder that is read-only.
            chmod(&old_release(w), 0o755);
            fs::rename(old_release(w), w.root().join("releases/moved")).unwrap();
        }),
        (
            "the new release is there and was edited",
            ModifiedRelease,
            true,
            |w| {
                w.build("format-note");
                edit(&w.release("format-note").join("SKILL.md"));
            },
        ),
        ("the record names another owner", ForeignOwner, true, |w| {
            change_record(w, "format-note", |r| r.owner = "bob".parse().unwrap());
        }),
        (
            "the record names another installation",
            ForeignOwner,
            true,
            |w| {
                change_record(w, "format-note", |r| {
                    r.target.instance = InstanceId::from_random([1; 16]);
                });
            },
        ),
        ("the record is damaged", InvalidMessage, true, |w| {
            let path = owner_path(w.skill("format-note").to_str().unwrap());
            fs::write(w.root().join(path), "{").unwrap();
        }),
        ("the record is gone", NotManaged, true, |w| {
            let path = owner_path(w.skill("format-note").to_str().unwrap());
            fs::remove_file(w.root().join(path)).unwrap();
        }),
        ("the required link is gone", OutdatedPlan, true, |w| {
            fs::remove_file(w.skill("other")).unwrap();
        }),
        ("the required link leads elsewhere", NotManaged, true, |w| {
            fs::remove_file(w.skill("other")).unwrap();
            symlink("own-skill", w.skill("other")).unwrap();
        }),
        (
            "the required release was edited",
            ModifiedRelease,
            true,
            |w| {
                edit(&w.release("other").join("SKILL.md"));
            },
        ),
        ("a source was changed", ContentMismatch, true, |w| {
            fs::write(w.path("src/format-note/SKILL.md"), "changed").unwrap();
        }),
        ("a source is gone", MissingFile, true, |w| {
            fs::remove_file(w.path("src/format-note/SKILL.md")).unwrap();
        }),
        (
            "the installation has another owner",
            ForeignOwner,
            false,
            |w| {
                change_identity(w, |i| i.owner = "bob".parse().unwrap());
            },
        ),
        ("another installation", WrongTarget, false, |w| {
            change_identity(w, |i| i.instance = InstanceId::from_random([1; 16]));
        }),
        ("the installation is gone", UnknownRun, false, |w| {
            fs::remove_file(w.root().join("identity.json")).unwrap();
        }),
        ("the plan was edited", DamagedPlan, false, |w| {
            let path = w
                .root()
                .join("plans")
                .join(&names(&w.root().join("plans"))[0]);
            let text = fs::read_to_string(&path).unwrap();
            fs::write(path, text.replace("2.0.0", "2.0.1")).unwrap();
        }),
        ("the plan is gone", UnknownRun, false, |w| {
            fs::remove_dir_all(w.root().join("plans")).unwrap();
        }),
        ("another run is open", UnsettledRun, false, |w| {
            let store = w.store();
            let lock = store.lock(STORE_LOCK).unwrap();
            let run = Run {
                id: RunId::from_random([5; 16]),
                plan: Digest::of(b"plan"),
                owner: "alice".parse().unwrap(),
                target: identity().target(),
                actor: Actor {
                    kind: ActorKind::Human,
                    id: "alice".parse().unwrap(),
                },
                state: RunState::Authorized,
                changed_at_ms: clock(),
            };
            Journal::start(&store, &lock, run).unwrap();
        }),
    ];
    let cases = &cases;
    thread::scope(|threads| {
        for part in 0..4 {
            threads.spawn(move || {
                for (case, code, in_journal, change) in cases.iter().skip(part).step_by(4) {
                    for is_asked in [false, true] {
                        let (world, plan) = before_an_update();
                        let terminal = if is_asked {
                            let terminal =
                                Terminal::start(applying(&world, &plan.run, &["--json"]));
                            assert!(terminal.wait());
                            change(&world);
                            terminal
                        } else {
                            change(&world);
                            let terminal =
                                Terminal::start(applying(&world, &plan.run, &["--json"]));
                            terminal.wait();
                            terminal
                        };
                        // The folder can be somewhere else now.
                        let all = || {
                            let mut all = snapshot(&world.path("src"));
                            for folder in ["skills", "moved", "private/fleet/releases"] {
                                if world.path(folder).symlink_metadata().is_ok() {
                                    all.extend(snapshot(&world.path(folder)));
                                }
                            }
                            all.extend(snapshot(&world.root().join("owners")));
                            all
                        };
                        let before = all();
                        // It may have refused already.
                        let _ = (&terminal.keyboard).write_all(b"yes\n");
                        let done = terminal.end();
                        // Only a new release may have been added.
                        let after = all();
                        for item in before.iter().filter(|i| !i.contains("releases\" ")) {
                            assert!(after.contains(item), "{case}: {item}");
                        }
                        let links =
                            |all: &[String]| all.iter().filter(|i| i.contains("/skills")).count();
                        assert_eq!(links(&after), links(&before), "{case}");
                        if *in_journal {
                            let report = done.report();
                            assert_eq!(
                                report.state,
                                Some(RunState::Abandoned),
                                "{case}: {report:?}"
                            );
                            let reason = report.reason.as_ref().unwrap();
                            assert_eq!(reason.code, *code, "{case}: {reason}");
                            let exit = if code.exit_code() == 4 { 4 } else { 5 };
                            assert_eq!(done.exit, Some(exit), "{case}");
                            assert!(
                                links_of(&report)
                                    .iter()
                                    .all(|c| *c == ChangeState::NotStarted)
                            );
                        } else {
                            assert_eq!(done.error(), *code, "{case}");
                            if *code != UnknownRun {
                                assert!(!world.root().join(format!("runs/{}", plan.run)).exists());
                            }
                        }
                    }
                }
            });
        }
    });
}

fn links_of(report: &RunReport) -> Vec<ChangeState> {
    report.links.iter().map(|link| link.change).collect()
}

#[test]
fn a_second_time_writes_nothing_and_says_so() {
    let world = World::new();
    let plan = applied(&world);
    let before = (world.state(), world.untouched());
    let run = plan.run.to_string();
    for part in [&run[..], &run[..8]] {
        // No question, so no terminal is needed.
        let out = world.fleet(&["apply", part]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(
            stdout(&out).starts_with("This run was finished before. Nothing was changed now.\n")
        );
        assert!(stdout(&out).contains("Outcome: committed."), "{out:?}");
        let out = world.fleet(&["apply", part, "--json"]);
        let report: RunReport = decode(&out.stdout).unwrap();
        assert_eq!(report.state, Some(RunState::Committed));
    }
    assert_eq!((world.state(), world.untouched()), before);
    assert_eq!(world.outcome(), fleet::plan::Outcome::Unchanged(Vec::new()));

    // The same for a run that did not succeed.
    world.pin("2.0.0");
    let plan = world.planned();
    fs::remove_file(world.skill("other")).unwrap();
    assert_eq!(apply(&world, &plan.run).exit, Some(5));
    let before = (world.state(), world.untouched());
    let out = world.fleet(&["apply", &plan.run.to_string()]);
    assert_eq!(out.status.code(), Some(5));
    assert!(stdout(&out).starts_with("This run was finished before."));
    assert_eq!((world.state(), world.untouched()), before);
}

#[test]
fn at_the_same_time_a_run_is_carried_out_once() {
    for _ in 0..5 {
        let world = World::new();
        let plan = world.planned();
        let both = [(); 2].map(|()| Terminal::start(applying(&world, &plan.run, &["--json"])));
        for terminal in &both {
            assert!(terminal.wait());
        }
        for terminal in &both {
            terminal.answer("yes\n");
        }
        let both = both.map(Terminal::end);
        assert!(both.iter().any(|done| done.exit == Some(0)), "{both:?}");
        for done in &both {
            // The other one was too early to wait, or came after it.
            assert!(
                done.exit == Some(0) || done.error() == ErrorCode::Busy,
                "{done:?}"
            );
        }
        assert_eq!(events(&world, &plan.run).len(), 9);
        assert_installed(&world, "format-note", &plan);
    }
}

#[test]
fn of_two_plans_for_the_same_link_only_the_first_is_carried_out() {
    let world = World::new();
    let (first, second) = (world.planned(), world.planned());
    assert_ne!(first.run, second.run);
    assert_eq!(apply(&world, &first.run).exit, Some(0));
    let before = world.untouched();
    let done = apply(&world, &second.run);
    assert_eq!(done.exit, Some(5));
    let report = done.report();
    assert_eq!(report.state, Some(RunState::Abandoned));
    assert_eq!(report.reason.unwrap().code, ErrorCode::OutdatedPlan);
    assert_eq!(world.untouched(), before);
    assert_installed(&world, "format-note", &first);
    let (report, exit) = inspected(&world, &second.run);
    assert_eq!((report.state, exit), (Some(RunState::Abandoned), Some(0)));
    let link = ("format-note", ChangeState::NotStarted, Some(Now::AsAfter));
    assert!(links(&report).contains(&link), "{report:?}");
}

#[test]
fn another_state_folder_does_not_touch_what_the_first_one_made() {
    let world = World::new();
    let elsewhere = |mut command: Command| {
        command.env("FLEET_HOME", world.path("private/second"));
        command
    };
    let planned = elsewhere(world.command(&[&PLAN[..], &["--json"]].concat()));
    let answer = |mut command: Command| {
        let out = command.output().unwrap();
        decode::<fleet::plan::Answer>(&out.stdout).unwrap().outcome
    };
    let fleet::plan::Outcome::Planned(second) = answer(planned) else {
        panic!("a plan");
    };
    let first = applied(&world);
    let before = world.untouched();
    let done = answered(
        elsewhere(applying(&world, &second.run, &["--json"])),
        "yes\n",
    );
    assert_eq!(done.exit, Some(5));
    let report = done.report();
    assert_eq!(report.state, Some(RunState::Abandoned));
    assert_eq!(report.reason.unwrap().code, ErrorCode::NotManaged);
    assert_eq!(report.left_alone.paths.len(), 2);
    let planned = elsewhere(world.command(&[&PLAN[..], &["--json"]].concat()));
    assert!(matches!(answer(planned), fleet::plan::Outcome::Refused(_)));
    assert_eq!(world.untouched(), before);
    assert_installed(&world, "format-note", &first);
}

#[test]
fn a_skills_folder_that_another_process_changes_is_busy() {
    let world = World::new();
    let plan = world.planned();
    let folder = File::open(world.path("skills")).unwrap();
    folder.lock().unwrap();
    let before = (world.state(), world.untouched());
    assert_eq!(apply(&world, &plan.run).error(), ErrorCode::Busy);
    // Nothing was started, so it can be tried again.
    assert_eq!((world.state(), world.untouched()), before);
    drop(folder);
    assert_eq!(apply(&world, &plan.run).exit, Some(0));
}

/// The part that a program without a terminal of its own can call.
#[test]
fn a_grant_is_checked_again_when_the_run_starts() {
    use fleet::apply::{Applied, apply};
    let world = World::new();
    let plan = world.planned();
    let (store, root) = (world.store(), world.root());
    let now = clock();
    let person = |id: &str| Actor {
        kind: ActorKind::Human,
        id: id.parse().unwrap(),
    };
    let grant = Grant {
        run: plan.run.clone(),
        plan: plan.digest.clone(),
        owner: "alice".parse().unwrap(),
        target: plan.body.target.clone(),
        actions: [Action::Apply].into(),
        granted_to: person("alice"),
        granted_by: person("alice"),
        granted_at_ms: now,
        expires_at_ms: now + 1000,
    };
    let before = (world.state(), world.untouched());
    let try_with = |change: &dyn Fn(&mut Grant), actor: &str, at: Millis| {
        let mut grant = grant.clone();
        change(&mut grant);
        apply(&store, &root, &plan.run, &grant, &person(actor), || at).map_err(|e| e.code)
    };
    type Forge<'a> = &'a dyn Fn(&mut Grant);
    let refused: [(Forge, &str, Millis); 7] = [
        (&|_| {}, "bob", now),
        (&|_| {}, "alice", now + 1000),
        (&|g| g.actions = [Action::Rollback].into(), "alice", now),
        (&|g| g.plan = Digest::of(b"other"), "alice", now),
        (&|g| g.run = RunId::from_random([1; 16]), "alice", now),
        (&|g| g.owner = "bob".parse().unwrap(), "alice", now),
        (&|g| g.target.id = "lap".parse().unwrap(), "alice", now),
    ];
    for (index, (change, actor, at)) in refused.into_iter().enumerate() {
        let code = try_with(change, actor, at).unwrap_err();
        assert_eq!(code.exit_code(), 4, "{index}: {code}");
        assert_eq!((world.state(), world.untouched()), before, "{index}");
    }
    let end = plan.valid_until(now).unwrap();
    // It cannot last longer than a plan does, so it has to start later too.
    let longer = |g: &mut Grant| (g.granted_at_ms, g.expires_at_ms) = (now + 10, end + 10);
    assert_eq!(try_with(&longer, "alice", end), Err(ErrorCode::ExpiredPlan));
    assert_eq!((world.state(), world.untouched()), before);
    assert_eq!(try_with(&longer, "alice", end - 1), Ok(Applied::Now));
    assert_eq!(try_with(&|_| {}, "bob", end + 99), Ok(Applied::Before));
}

#[test]
fn an_expired_plan_is_not_even_asked_about() {
    let world = World::new();
    let plan = world.planned();
    let run = RunId::from_random([3; 16]);
    let old = plan.created_at_ms - (plan.valid_until(0).unwrap() - plan.created_at_ms);
    let old = Plan::new(run.clone(), old, plan.sources.clone(), plan.body.clone()).unwrap();
    let path = format!("plans/{run}.json");
    world.store().create(&path, &encode(&old).unwrap()).unwrap();
    let before = (world.state(), world.untouched());
    let done = apply(&world, &run);
    assert_eq!(done.error(), ErrorCode::ExpiredPlan);
    assert!(!done.screen.contains(QUESTION));
    assert_eq!((world.state(), world.untouched()), before);
    // It can still be looked at.
    let (report, exit) = inspected(&world, &run);
    assert_eq!((report.state, exit), (None, Some(0)));
}

#[test]
fn a_run_that_nobody_knows_is_refused() {
    let world = World::new();
    for command in ["apply", "inspect"] {
        assert_eq!(
            world.error(&[command, "abcd"]),
            (ErrorCode::UnknownRun, Some(3))
        );
        assert!(world.state().is_empty());
        for wrong in [&[command][..], &[command, "a", "b"], &[command, "--yes"]] {
            assert_eq!(world.error(wrong).1, Some(2), "{wrong:?}");
        }
    }
}

/// macOS stops the program if it tries.
#[cfg(target_os = "macos")]
#[test]
fn it_starts_no_other_program_and_uses_no_network() {
    let world = World::new();
    let plan = world.planned();
    let program = env!("CARGO_BIN_EXE_fleet");
    let rules = format!(
        "(version 1)(allow default)(deny network*)(deny process-fork)(deny process-exec*)\
         (allow process-exec (literal \"{program}\"))"
    );
    let inside = |args: &[&str]| {
        let plain = world.command(&[]);
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command.args(["-p", &rules, program]).args(args).env_clear();
        command.envs(plain.get_envs().filter_map(|(n, v)| Some((n, v?))));
        command
    };
    let run = plan.run.to_string();
    let done = answered(inside(&["apply", &run, "--json"]), "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    let out = inside(&["inspect", &run]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

/// Installed: an old `format-note`. Planned: a first `other` as change 1, and a
/// new `format-note` as change 2.
#[cfg(feature = "crash-test")]
mod interrupted {
    use fleet::plan::read_identity;
    use fleet::store::Store;

    use super::*;

    fn start() -> (World, Plan) {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let world = World::new();
        world.install("format-note");
        bystanders(&world);
        world.pin("2.0.0");
        let plan = world.planned();
        assert_eq!(plan.body.changes.len(), 2);
        (world, plan)
    }

    fn quick(world: &World, plan: &Plan, variables: &[(&str, String)]) -> Terminal {
        let mut command = applying(world, &plan.run, &["--json"]);
        command.env("FLEET_NO_FLUSH", "1");
        command.envs(variables.iter().map(|(name, value)| (name, value)));
        Terminal::open(command, Some("yes\n"), Stdio::piped())
    }

    /// Stops at every step and calls this with its name and the journal so far.
    fn watched(world: &World, plan: &Plan, mut at: impl FnMut(&str, Option<&History>)) -> Done {
        let terminal = quick(world, plan, &[("FLEET_PAUSE_AT", "1-".into())]);
        while let Some(name) = terminal.pause() {
            // Without making a state folder where somebody took it away.
            let store = Store::open_existing(&world.root()).unwrap();
            let history = store.and_then(|store| store.read_run(&plan.run).unwrap());
            at(&name, history.as_ref());
            terminal.answer("\n");
        }
        terminal.end()
    }

    /// Does this once: when all links are changed, just before Fleet reads them
    /// back.
    fn before_reading_back(world: &World, plan: &Plan, act: impl FnOnce()) -> Done {
        let mut act = Some(act);
        let done = watched(world, plan, |_, history| {
            if history.is_some_and(|h| h.run().state == RunState::Verifying)
                && let Some(act) = act.take()
            {
                act();
            }
        });
        assert!(act.is_none());
        done
    }

    /// The program, stopped at this step.
    fn stopped(world: &World, plan: &Plan, step: usize) -> Terminal {
        let terminal = quick(world, plan, &[("FLEET_PAUSE_AT", step.to_string())]);
        assert!(terminal.pauses(), "it ended before step {step}");
        terminal
    }

    fn go_on(terminal: Terminal) -> Done {
        terminal.answer("\n");
        terminal.end()
    }

    /// The names of all steps, from one run that stops at each of them. At one of
    /// them the user does something.
    fn steps(disturb: Option<(usize, Act)>) -> Vec<String> {
        let (world, plan) = start();
        let mut command = applying(&world, &plan.run, &[]);
        command.env("FLEET_PAUSE_AT", "1-");
        command.env("FLEET_NO_FLUSH", "1");
        let terminal = Terminal::open(command, Some("yes\n"), Stdio::piped());
        let mut step = 0;
        while terminal.pauses() {
            step += 1;
            if let Some((_, what)) = disturb.filter(|(at, _)| *at == step) {
                act(&world, &plan, what);
            }
            terminal.answer("\n");
        }
        let screen = terminal.screen.join().unwrap();
        let names = screen.lines().filter_map(|l| l.split_once("paused at: "));
        names.map(|(_, name)| name.trim().to_owned()).collect()
    }

    /// Does the work in a few threads, because most time goes to waiting.
    fn each<T: Sync>(work: &[T], job: impl Fn(&T) + Sync) {
        let next = std::sync::atomic::AtomicUsize::new(0);
        thread::scope(|threads| {
            for _ in 0..6 {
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

    /// What a user does. The number is that of a change in the plan.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Act {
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

    const ACTS: [Act; 18] = [
        Act::File(1),
        Act::File(2),
        Act::Folder(1),
        Act::Folder(2),
        Act::Link(1),
        Act::Link(2),
        Act::Remove(1),
        Act::Remove(2),
        Act::SpareFile(1),
        Act::SpareFile(2),
        Act::SpareLink(1),
        Act::SpareLink(2),
        Act::ProbeFile,
        Act::EditOld,
        Act::EditNew(1),
        Act::EditNew(2),
        Act::ReadOnly,
        Act::ReplaceFolder,
    ];

    const MINE: &str = "alice made this";

    /// Where the user put something, and whether anything was changed at all.
    fn act(world: &World, plan: &Plan, act: Act) -> Option<PathBuf> {
        let name = |number: usize| world.skill(plan.body.changes[number - 1].name.as_str());
        let spare = |number| world.skill(&format!(".fleet-{}-{number}", plan.run));
        let clear = |path: PathBuf| {
            let _ = fs::remove_file(&path);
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
        let tree = |tree: &Option<Digest>| {
            Path::new(&plan.body.releases).join(tree.as_ref().unwrap().hex())
        };
        match act {
            Act::File(number) => Some(file(clear(name(number)))),
            Act::Folder(number) => {
                let path = clear(name(number));
                fs::create_dir(&path).unwrap();
                file(path.join("SKILL.md"));
                Some(path)
            }
            Act::Link(number) => Some(link(clear(name(number)))),
            Act::Remove(number) => fs::remove_file(name(number)).ok().map(|()| name(number)),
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

    /// Everywhere in the folder where the user's own item is.
    fn mine(folder: &Path) -> Vec<PathBuf> {
        let is_mine = |path: &PathBuf| {
            let read = |path: &Path| fs::read(path).is_ok_and(|b| b == MINE.as_bytes());
            let is_link = path.is_symlink();
            fs::read_link(path).is_ok_and(|link| link == Path::new(MINE))
                || !is_link && (read(path) || read(&path.join("SKILL.md")))
        };
        let paths = names(folder).into_iter().map(|name| folder.join(name));
        paths.filter(is_mine).collect()
    }

    fn text(path: &Path) -> Option<String> {
        fs::read_link(path).ok().map(|l| l.to_str().unwrap().into())
    }

    /// `now` is what is there.
    fn check_now(world: &World, plan: &Plan, report: &RunReport) {
        for link in &report.links {
            let release = |tree: &Digest| release_path(&plan.body.releases, tree);
            let path = world.skill(link.name.as_str());
            let expected = match link.now.unwrap() {
                Now::AsBefore => link.before.as_ref().map(release),
                Now::AsAfter => link.after.as_ref().map(release),
                Now::Modified => {
                    assert_eq!(fs::read(path.join("SKILL.md")).unwrap(), MINE.as_bytes());
                    continue;
                }
                _ => {
                    let own = [&link.before, &link.after].map(|t| t.as_ref().map(release));
                    assert!(!own.contains(&text(&path)) || text(&path).is_none());
                    continue;
                }
            };
            assert_eq!(text(&path), expected);
        }
    }

    /// Checks what has to be true whatever happened.
    fn check(world: &World, plan: &Plan, done: &Done, was: Option<&History>, what: Act, at: &Path) {
        let folder = match what {
            Act::ReplaceFolder => {
                assert_eq!(names(&world.path("skills")), [""; 0]);
                world.path("moved")
            }
            _ => world.path("skills"),
        };
        if what == Act::ReadOnly {
            chmod(&folder, 0o755);
        }
        let report = done.report();
        let state = report.state.unwrap();
        let left: Vec<_> = report.left_alone.paths.iter().map(PathBuf::from).collect();
        let is_left = |path: &Path| left.iter().any(|p| p == path);
        // After the last look, it can be too late to notice.
        let state_then = was.map(|history| history.run().state);
        let is_late = matches!(state_then, Some(RunState::Verifying | RunState::Committed));

        // What was there before the first change stops the run before it.
        let is_early = matches!(state_then, None | Some(RunState::Authorized));
        let is_seen_later = matches!(
            what,
            Act::SpareFile(_) | Act::SpareLink(_) | Act::EditNew(_)
        );
        if is_early && !is_seen_later {
            assert_eq!(state, RunState::Abandoned);
        }
        // A release with an edit stays in sight, also for a moment.
        let second = |history: &History| history.change(2);
        if what == Act::EditOld && was.is_none_or(|h| second(h) == ChangeState::NotStarted) {
            let change = report.links[1].change;
            assert!(matches!(
                change,
                ChangeState::NotStarted | ChangeState::Intended
            ));
        }

        // The user's item is there once, at its place or where the report says.
        match what {
            Act::EditOld | Act::EditNew(_) => {
                assert_eq!(fs::read(at).unwrap(), MINE.as_bytes());
                if state != RunState::Committed {
                    assert!(is_left(at.parent().unwrap()), "the edit is not named");
                }
            }
            Act::Remove(_) | Act::ReadOnly | Act::ReplaceFolder => {}
            _ => {
                let mine = mine(&folder);
                assert_eq!(mine.len(), 1, "{mine:?}");
                assert!(is_left(&mine[0]) || mine[0] == at, "{mine:?}");
                let is_in_the_way = !matches!(what, Act::ProbeFile);
                if state != RunState::Committed && is_in_the_way {
                    assert!(is_left(&mine[0]), "{mine:?} is not named");
                }
            }
        }

        // All new, all old, or named.
        for change in &plan.body.changes {
            let name = change.name.as_str();
            let place = folder.join(name);
            let release = |tree: &Digest| release_path(&plan.body.releases, tree);
            let (before, after) = (
                change.before.as_ref().map(release),
                change.after.as_ref().map(release),
            );
            let is_touched = place == at;
            let is_free = place.symlink_metadata().is_err();
            let (is_old, is_new) = match text(&place) {
                Some(link) => (
                    before.as_ref() == Some(&link),
                    after.as_ref() == Some(&link),
                ),
                None => (before.is_none() && is_free, false),
            };
            let recorded = owner(world, name);
            if state == RunState::Committed {
                assert!(is_new || is_touched && is_late, "{name} is not new");
                assert_eq!(recorded.unwrap().run, plan.run);
                continue;
            }
            assert!(is_old || is_left(&world.skill(name)), "{name} is not named");
            // The record says what the link leads to, and who made that.
            if is_old && let Some(tree) = &change.before {
                let recorded = recorded.unwrap();
                assert_eq!(recorded.run, RunId::from_random([9; 16]), "{name}");
                assert_eq!(recorded.package.tree, *tree, "{name}");
            } else if is_new {
                let recorded = recorded.unwrap();
                assert_eq!(recorded.run, plan.run, "{name}");
                assert_eq!(Some(recorded.package.tree), change.after, "{name}");
            } else {
                assert!(recorded.is_none_or(|r| r.run != plan.run), "{name}");
            }
        }
        let is_open = state == RunState::Unknown;
        assert!(is_open || state.is_final());
        let exits: &[i32] = match state {
            RunState::Committed => &[0],
            RunState::Unknown => &[6],
            _ => &[4, 5],
        };
        assert!(exits.contains(&done.exit.unwrap()));
        // Only a folder that nobody can change leaves something halfway.
        assert!(!is_open || what == Act::ReadOnly);
        // Nothing of Fleet is left behind that is not named.
        for name in names(&folder) {
            if name.starts_with(".fleet-") && name != ".fleet-hidden" {
                let path = world.skill(&name);
                assert!(path == at || is_left(&path), "{name}");
            }
        }

        // `inspect` says the same later, and `now` is what is there.
        let (later, exit) = inspected(world, &plan.run);
        assert_eq!(exit, Some(if is_open { 6 } else { 0 }));
        assert_eq!((later.state, &later.reason), (report.state, &report.reason));
        assert_eq!(later.left_alone, report.left_alone);
        check_now(world, plan, &later);
        if is_open {
            assert_eq!(world.error(&PLAN), (ErrorCode::UnsettledRun, Some(6)));
        }
    }

    /// With `FLEET_TEST_ALL=1` every act at every step. That takes minutes, so
    /// otherwise the steps that only write in the state folder get a few each.
    #[test]
    fn a_user_who_does_something_between_two_steps_loses_nothing() {
        let steps = steps(None);
        let is_all = std::env::var_os("FLEET_TEST_ALL").is_some();
        let mut work = Vec::new();
        for (index, name) in steps.iter().enumerate() {
            let is_about_links = name.contains("link") || name.contains("file system");
            for (number, act) in ACTS.iter().enumerate() {
                if is_all || is_about_links || (index + number) % 6 == 0 {
                    work.push((index + 1, name, *act));
                }
            }
        }
        assert!(steps.len() > 100 && work.len() > 700, "{}", work.len());
        let seen = std::sync::Mutex::new(Vec::new());
        let failed = std::sync::Mutex::new(Vec::new());
        each(&work, |&(step, name, what)| {
            let (world, plan) = start();
            let before = bystanders_now(&world.path("skills"));
            let terminal = stopped(&world, &plan, step);
            let history = world.store().read_run(&plan.run).unwrap();
            let at = act(&world, &plan, what);
            let done = go_on(terminal);
            let check = || {
                let report = done.report();
                let Some(at) = &at else {
                    assert_eq!(report.state, Some(RunState::Committed));
                    return;
                };
                check(&world, &plan, &done, history.as_ref(), what, at);
                let folder = match what {
                    Act::ReplaceFolder => "moved",
                    _ => "skills",
                };
                let folder = world.path(folder);
                let now = bystanders_now(&folder).join("\n");
                assert_eq!(now.replace("/moved/", "/skills/"), before.join("\n"));
                seen.lock().unwrap().push((what, report.state.unwrap()));
            };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).is_err() {
                let line = format!("{what:?} at {step} ({name}): {}", done.text());
                failed.lock().unwrap().push(line);
            }
        });
        let failed = failed.into_inner().unwrap();
        assert!(
            failed.is_empty(),
            "{}:\n{}",
            failed.len(),
            failed[..failed.len().min(12)].join("\n")
        );
        // Each way that a run can end was really there.
        let seen = seen.into_inner().unwrap();
        for state in [
            RunState::Committed,
            RunState::Abandoned,
            RunState::RolledBack,
            RunState::Conflict,
            RunState::Unknown,
        ] {
            let count = seen.iter().filter(|(_, s)| *s == state).count();
            assert!(count > 0, "{state:?}");
        }
    }

    /// Another folder has the path when the run starts, and the right one is back
    /// when it looks again.
    #[test]
    fn a_folder_that_took_the_place_for_a_moment_is_not_used() {
        // Without an old link there is nothing else by which to notice it.
        let first_install = || {
            let world = World::new();
            let plan = world.planned();
            (world, plan)
        };
        for (world, plan) in [start(), first_install()] {
            let [skills, moved, other] = ["skills", "moved", "other"].map(|name| world.path(name));
            fs::rename(&skills, &moved).unwrap();
            fs::create_dir(&skills).unwrap();
            let before = snapshot(&skills).join("\n");
            let terminal = quick(&world, &plan, &[("FLEET_PAUSE_AT", "1-".into())]);
            while terminal.pauses() {
                let has_started = world.store().read_run(&plan.run).unwrap().is_some();
                if has_started && moved.exists() {
                    fs::rename(&skills, &other).unwrap();
                    fs::rename(&moved, &skills).unwrap();
                }
                terminal.answer("\n");
            }
            let report = terminal.end().report();
            assert_eq!(report.state, Some(RunState::Abandoned));
            assert_eq!(report.reason.unwrap().code, ErrorCode::OutdatedPlan);
            // Not even the links for trying the disk were made in it.
            let now = snapshot(&other).join("\n");
            assert_eq!(now.replace("/other", "/skills"), before);
        }
    }

    /// Checks what is there after the program was killed or gave up, and that
    /// nobody can go on as if nothing happened.
    fn check_left(world: &World, plan: &Plan, what: Option<Act>) {
        let (report, exit) = inspected(world, &plan.run);
        check_now(world, plan, &report);
        let is_mine = |path: &Path| text(path).as_deref() == Some(MINE) || path.is_file();
        for (link, change) in report.links.iter().zip(&plan.body.changes) {
            let place = world.skill(link.name.as_str());
            let release = |tree: &Digest| release_path(&plan.body.releases, tree);
            let is_free = place.symlink_metadata().is_err();
            let is_old = match &change.before {
                Some(tree) => text(&place) == Some(release(tree)),
                None => is_free,
            };
            let is_new = text(&place) == change.after.as_ref().map(release);
            let is_mine = what.is_some() && is_mine(&place);
            let fits = match link.change {
                ChangeState::NotStarted | ChangeState::Undone => is_old,
                ChangeState::Intended | ChangeState::UndoIntended => is_old || is_new,
                ChangeState::Done => is_new,
            };
            assert!(fits || is_mine, "{link:?}");
            match report.state {
                Some(RunState::Committed) => assert!(is_new, "{link:?}"),
                Some(state) if state.is_final() => assert!(is_old || is_mine, "{link:?}"),
                _ => {}
            }
            if report.state.is_none_or(|state| state.is_final()) && !is_mine {
                let made = owner(world, link.name.as_str()).is_some_and(|r| r.run == plan.run);
                assert_eq!(made, report.state == Some(RunState::Committed), "{link:?}");
            }
        }
        let temporary = report.temporary.as_ref().unwrap();
        for name in names(&world.path("skills")) {
            let is_ours = name.starts_with(".fleet-") && name != ".fleet-hidden";
            let path = world.skill(&name);
            assert!(
                !is_ours || temporary.iter().any(|t| Path::new(t) == path),
                "{name}"
            );
        }
        if what.is_some() {
            assert_eq!(mine(&world.path("skills")).len(), 1);
        }
        let again = || quick(world, plan, &[]).end();
        match report.state {
            // Nothing of it was started, so it can simply be done again.
            None => {
                assert_eq!(exit, Some(0));
                assert_eq!(again().report().state, Some(RunState::Committed));
            }
            Some(state) if state.is_final() => assert_eq!(exit, Some(0)),
            Some(_) => {
                assert_eq!(exit, Some(6));
                let before = (world.state(), world.untouched());
                assert_eq!(world.error(&PLAN), (ErrorCode::UnsettledRun, Some(6)));
                assert_eq!(again().error(), ErrorCode::UnsettledRun);
                assert_eq!((world.state(), world.untouched()), before);
            }
        }
    }

    /// Moments at which a user makes a run fail, so that it has to be undone:
    /// just before the second change, and when all changes are made.
    fn disturbances(steps: &[String]) -> [(usize, Act, RunState); 2] {
        let mut changing = steps.iter().enumerate();
        let second = changing
            .by_ref()
            .filter(|(_, s)| *s == "before changing a link")
            .nth(1);
        // After that come the records `done` and `verifying`, of six steps each.
        let last = steps
            .iter()
            .rposition(|s| s == "after removing a link")
            .unwrap();
        [
            (second.unwrap().0 + 1, Act::File(2), RunState::Switching),
            (last + 1 + 12, Act::Link(1), RunState::Verifying),
        ]
    }

    #[test]
    fn a_kill_at_any_step_is_told_as_it_is() {
        let steps_of = |disturb| steps(disturb).len();
        let all = steps(None);
        let mut work: Vec<_> = (1..=all.len()).map(|kill| (None, kill)).collect();
        for (at, what, state) in disturbances(&all) {
            let last = steps_of(Some((at, what)));
            assert!(last > at + 10);
            work.extend((at + 1..=last).map(|kill| (Some((at, what, state)), kill)));
        }
        each(&work, |&(disturb, kill)| {
            let (world, plan) = start();
            let before = bystanders_now(&world.path("skills"));
            let mut variables = vec![("FLEET_CRASH_AT", kill.to_string())];
            if let Some((at, ..)) = disturb {
                variables.push(("FLEET_PAUSE_AT", at.to_string()));
            }
            let terminal = quick(&world, &plan, &variables);
            if let Some((_, what, state)) = disturb {
                assert!(terminal.pauses());
                let history = world.store().read_run(&plan.run).unwrap().unwrap();
                assert_eq!(history.run().state, state);
                act(&world, &plan, what);
                terminal.answer("\n");
            }
            let done = terminal.end();
            println!("{disturb:?} {}", done.screen.lines().last().unwrap());
            assert_eq!(done.signal, Some(9), "{done:?}");
            check_left(&world, &plan, disturb.map(|(_, what, _)| what));
            assert_eq!(bystanders_now(&world.path("skills")), before);
        });
    }

    const FLUSHES: usize = 77;
    const FLUSHES_UNDONE: usize = 72;

    #[test]
    fn a_flush_that_fails_is_never_called_a_success() {
        let all = steps(None);
        let undone = disturbances(&all)[0];
        let mut work = Vec::new();
        for (disturb, flushes) in [(None, FLUSHES), (Some(undone), FLUSHES_UNDONE)] {
            for number in 1..=flushes + 1 {
                for rest in ["", "-"] {
                    work.push((disturb, number, rest, number > flushes));
                }
            }
        }
        each(&work, |&(disturb, number, rest, is_past)| {
            let (world, plan) = start();
            let mut variables = vec![("FLEET_FAIL_AT", format!("{number}{rest}"))];
            if let Some((at, ..)) = disturb {
                variables.push(("FLEET_PAUSE_AT", at.to_string()));
            }
            let terminal = quick(&world, &plan, &variables);
            let mut what = None;
            if let Some((_, act_now, _)) = disturb
                // Otherwise it gave up before that step.
                && terminal.pauses()
            {
                act(&world, &plan, act_now);
                what = Some(act_now);
                terminal.answer("\n");
            }
            let done = terminal.end();
            let has_failed = done.screen.contains("a flush failed");
            println!(
                "{disturb:?} {number}{rest} {has_failed} {:?} {}",
                done.exit,
                done.text()
            );
            assert_eq!(has_failed, !is_past, "flush {number}");
            // The last one only tidies up, after the run is over.
            let is_success = done.exit == Some(0);
            let flushes = if disturb.is_some() {
                FLUSHES_UNDONE
            } else {
                FLUSHES
            };
            assert_eq!(
                is_success,
                disturb.is_none() && number >= flushes,
                "flush {number}"
            );
            // It only says that nothing was started if there is no journal.
            let state = world.store().read_run(&plan.run).unwrap();
            let state = state.map(|history| history.run().state);
            let expected = match state {
                None => 1,
                // The last record is there, but may not last.
                Some(state) if state.is_final() && number + 1 == flushes => 6,
                Some(RunState::Committed) => 0,
                Some(state) if state.is_final() => 5,
                Some(_) => 6,
            };
            assert_eq!(done.exit, Some(expected), "flush {number}{rest}: {state:?}");
            // The plan is certain to last before there is a journal of it.
            if number == 1 {
                assert_eq!(state, None);
                assert!(done.text().contains("plans"), "{}", done.text());
            }
            // A run that ended knows what is on the disk.
            if done.exit == Some(5) {
                let reason = done.report().reason.unwrap();
                assert_ne!(
                    reason.code,
                    ErrorCode::NotDurable,
                    "flush {number}: {reason}"
                );
            }
            check_left(&world, &plan, what);
        });
    }

    fn text_of(done: &Done) -> (RunState, ErrorCode, Vec<PathBuf>) {
        let report = done.report();
        let left = report.left_alone.paths.iter().map(PathBuf::from);
        let state = report.state.unwrap();
        (state, report.reason.unwrap().code, left.collect())
    }

    fn release_of(plan: &Plan, tree: &Option<Digest>) -> PathBuf {
        Path::new(&plan.body.releases).join(tree.as_ref().unwrap().hex())
    }

    /// Edits a file and gives what puts it back.
    fn edit_for_now(release: &Path) -> impl FnOnce() + use<> {
        let file = release.join("SKILL.md");
        let was = fs::read(&file).unwrap();
        edit(&file);
        let release = release.to_owned();
        move || {
            force(&release, || {
                chmod(&file, 0o644);
                fs::write(&file, was).unwrap();
                chmod(&file, 0o444);
            });
        }
    }

    /// Whoever has edits in a new release keeps seeing them, and can go on with
    /// Fleet after taking them back.
    #[test]
    fn a_new_link_that_stays_is_still_managed() {
        for both in [false, true] {
            let (world, plan) = start();
            let [first, second] = &plan.body.changes[..] else {
                panic!("two changes")
            };
            let mut take_back = Vec::new();
            let done = before_reading_back(&world, &plan, || {
                take_back.push(edit_for_now(&release_of(&plan, &second.after)));
                if both {
                    take_back.push(edit_for_now(&release_of(&plan, &first.after)));
                }
            });
            let (state, code, left) = text_of(&done);
            assert_eq!(state, RunState::Conflict);
            assert_eq!(code, ErrorCode::ModifiedRelease);
            assert!(left.contains(&world.skill("format-note")), "{left:?}");
            assert!(left.contains(&release_of(&plan, &second.after)), "{left:?}");
            // It was not even taken out of sight for a moment.
            let stays = ChangeState::UndoIntended;
            let other = if both { stays } else { ChangeState::Undone };
            assert_eq!(links_of(&done.report()), [other, stays]);
            for undo in take_back {
                undo();
            }
            assert_installed(&world, "format-note", &plan);
            if both {
                assert_installed(&world, "other", &plan);
                let unchanged = fleet::plan::Outcome::Unchanged(Vec::new());
                assert_eq!(world.outcome(), unchanged);
            } else {
                assert_eq!(owner(&world, "other"), None);
                assert_eq!(apply(&world, &world.planned().run).exit, Some(0));
            }
        }
    }

    #[test]
    fn what_is_wrong_when_it_is_read_back_is_not_called_a_success() {
        // The old release was edited. It is in use again afterwards.
        let (world, plan) = start();
        let old = release_of(&plan, &plan.body.changes[1].before);
        let done = before_reading_back(&world, &plan, || edit(&old.join("SKILL.md")));
        let found = text_of(&done);
        let expected = (RunState::RolledBack, ErrorCode::ModifiedRelease, vec![old]);
        assert_eq!(found, expected);

        // Another folder has the path, with the same links in it.
        let (world, plan) = start();
        let (skills, moved) = (world.path("skills"), world.path("moved"));
        let done = before_reading_back(&world, &plan, || {
            fs::rename(&skills, &moved).unwrap();
            fs::create_dir(&skills).unwrap();
            for change in &plan.body.changes {
                let link = skills.join(change.name.as_str());
                symlink(release_of(&plan, &change.after), link).unwrap();
            }
        });
        let found = text_of(&done);
        let expected = (RunState::RolledBack, ErrorCode::OutdatedPlan, Vec::new());
        assert_eq!(found, expected);
        assert!(moved.join("other").symlink_metadata().is_err());
        assert_eq!(names(&skills).len(), 2);

        // The state folder was moved, so the links lead nowhere. Or a copy took
        // its place, so they lead to something that nobody checked.
        for is_copied in [false, true] {
            let (world, plan) = start();
            let done = before_reading_back(&world, &plan, || {
                fs::rename(world.root(), world.path("private/moved")).unwrap();
                if is_copied {
                    let mut copy = Command::new("cp");
                    let copy = copy.arg("-Rp").arg(world.path("private/moved"));
                    assert!(copy.arg(world.root()).status().unwrap().success());
                }
            });
            let (state, code, _) = text_of(&done);
            assert_eq!(
                (state, code),
                (RunState::RolledBack, ErrorCode::OutdatedPlan)
            );
            let reason = done.report().reason.unwrap().to_string();
            assert!(reason.contains("does not lead to the release"), "{reason}");
        }

        // The system fails. Nobody knows then what is in the release.
        let (world, plan) = start();
        let new = release_of(&plan, &plan.body.changes[1].after);
        let done = before_reading_back(&world, &plan, || chmod(&new, 0o000));
        let (state, code, left) = text_of(&done);
        assert_eq!((state, code), (RunState::Unknown, ErrorCode::Internal));
        assert_eq!(done.exit, Some(6));
        assert!(left.contains(&world.skill("format-note")), "{left:?}");
    }

    #[test]
    fn a_required_link_that_changed_is_named() {
        type Break = fn(&World);
        let cases: [(Break, ErrorCode, bool); 4] = [
            (
                |w| fs::remove_file(w.skill("other")).unwrap(),
                ErrorCode::OutdatedPlan,
                false,
            ),
            (
                |w| {
                    fs::remove_file(w.skill("other")).unwrap();
                    symlink("own-skill", w.skill("other")).unwrap();
                },
                ErrorCode::NotManaged,
                false,
            ),
            (
                |w| edit(&w.release("other").join("SKILL.md")),
                ErrorCode::ModifiedRelease,
                true,
            ),
            (
                |w| {
                    chmod(&w.release("other"), 0o755);
                    fs::rename(w.release("other"), w.path("gone")).unwrap();
                },
                ErrorCode::MissingRelease,
                false,
            ),
        ];
        for (number, (spoil, expected, is_edited)) in cases.into_iter().enumerate() {
            for is_early in [true, false] {
                let (world, plan) = before_an_update();
                let done = if is_early {
                    spoil(&world);
                    quick(&world, &plan, &[]).end()
                } else {
                    before_reading_back(&world, &plan, || spoil(&world))
                };
                let (state, code, left) = text_of(&done);
                let case = format!("{number} {is_early}: {}", done.text());
                let ended = match is_early {
                    true => RunState::Abandoned,
                    false => RunState::RolledBack,
                };
                assert_eq!((state, code), (ended, expected), "{case}");
                let mut named = vec![world.skill("other")];
                named.extend(is_edited.then(|| world.release("other")));
                assert_eq!(left, named, "{case}");
                let reason = done.report().reason.unwrap().to_string();
                let path = world.skill("other");
                assert!(reason.starts_with(path.to_str().unwrap()), "{case}");
            }
        }
    }

    /// The new link is there, but the old one cannot be removed from its
    /// temporary name. No other change shows that something went wrong.
    #[test]
    fn a_link_that_is_changed_by_half_leaves_the_run_open() {
        let (world, plan) = before_an_update();
        let done = watched(&world, &plan, |name, history| {
            let is_changing = history.is_some_and(|h| h.run().state == RunState::Switching);
            if is_changing && name == "after moving a link" {
                chmod(&world.path("skills"), 0o555);
            }
        });
        chmod(&world.path("skills"), 0o755);
        let (state, code, left) = text_of(&done);
        assert_eq!((state, code), (RunState::Unknown, ErrorCode::NotPermitted));
        assert_eq!(done.exit, Some(6));
        let spare = world.skill(&format!(".fleet-{}-1", plan.run));
        assert_eq!(left, [world.skill("format-note"), spare]);
        assert_installed(&world, "format-note", &plan);
    }

    #[test]
    fn something_new_in_the_place_of_a_link_that_was_put_back_is_a_conflict() {
        let (world, plan) = start();
        let old = release_of(&plan, &plan.body.changes[1].before);
        let place = world.skill("format-note");
        let (mut is_edited, mut is_replaced) = (false, false);
        let done = watched(&world, &plan, |_, history| {
            let Some(history) = history else { return };
            if history.run().state == RunState::Verifying && !is_edited {
                edit(&old.join("SKILL.md"));
                is_edited = true;
            }
            if history.change(2) == ChangeState::Undone && !is_replaced {
                fs::remove_file(&place).unwrap();
                fs::write(&place, MINE).unwrap();
                is_replaced = true;
            }
        });
        let (state, _, left) = text_of(&done);
        assert_eq!(state, RunState::Conflict);
        assert_eq!(left, [place.clone(), old]);
        assert_eq!(fs::read(place).unwrap(), MINE.as_bytes());
    }

    #[test]
    fn who_saves_twice_during_a_change_keeps_both_versions() {
        let (world, plan) = start();
        let place = world.skill("format-note");
        let save = |text: &str| {
            let _ = fs::remove_file(&place);
            fs::write(&place, text).unwrap();
        };
        let mut saved = 0;
        let done = watched(&world, &plan, |name, history| {
            if !history.is_some_and(|h| h.change(2) == ChangeState::Intended) {
                return;
            }
            match (name, saved) {
                ("after making a link under a temporary name", 0) => save("first"),
                ("after moving a link", 1) => save("second"),
                _ => return,
            }
            saved += 1;
        });
        assert_eq!(saved, 2);
        let (state, code, left) = text_of(&done);
        assert_eq!((state, code), (RunState::Conflict, ErrorCode::NotManaged));
        let spare = world.skill(&format!(".fleet-{}-2", plan.run));
        assert_eq!(fs::read(&place).unwrap(), b"first");
        assert_eq!(fs::read(&spare).unwrap(), b"second");
        assert_eq!(left, [place.clone(), spare]);
    }

    #[test]
    fn a_failure_while_trying_the_disk_is_not_blamed_on_the_disk() {
        for (what, expected) in [
            (Act::ReadOnly, ErrorCode::NotPermitted),
            (Act::ProbeFile, ErrorCode::NotManaged),
        ] {
            let (world, plan) = start();
            let done = watched(&world, &plan, |name, _| {
                if name == "while trying the file system" {
                    act(&world, &plan, what);
                }
            });
            let (state, code, left) = text_of(&done);
            assert_eq!((state, code), (RunState::Abandoned, expected), "{what:?}");
            // The exchange can have moved it to the other name.
            let tried = ["a", "b"].map(|n| world.skill(&format!(".fleet-{}-{n}", plan.run)));
            let is_named = |path: &PathBuf| left.contains(path);
            match what {
                Act::ReadOnly => assert_eq!(left, tried),
                _ => assert!(mine(&world.path("skills")).iter().all(is_named), "{left:?}"),
            }
        }
    }

    /// The record of a link that was taken away comes back with the link, also if
    /// another process ends the run.
    #[test]
    fn undoing_a_removal_brings_its_record_back() {
        use fleet::apply::{Work, lock_folder};
        let is_removed = |name: &str, history: Option<&History>| {
            let is_late = history.is_some_and(|h| h.run().state == RunState::Verifying);
            is_late && name == "after removing a file"
        };
        for is_killed in [false, true] {
            let (world, _, back) = before_going_back();
            let records = || ["other", "format-note"].map(|name| owner(&world, name).unwrap());
            let before = records();
            // From now on the second record cannot be written.
            let path = owner_path(world.skill("format-note").to_str().unwrap());
            let (path, aside) = (world.root().join(path), world.path("aside"));
            let block = || {
                assert_eq!(owner(&world, "other"), None);
                fs::rename(&path, &aside).unwrap();
                fs::create_dir(&path).unwrap();
            };
            if is_killed {
                let mut terminal = quick(&world, &back, &[("FLEET_PAUSE_AT", "1-".into())]);
                loop {
                    let name = terminal.pause().unwrap();
                    let history = world.store().read_run(&back.run).unwrap();
                    if is_removed(&name, history.as_ref()) {
                        break;
                    }
                    terminal.answer("\n");
                }
                terminal.child.kill().unwrap();
                terminal.end();
                block();
                let store = world.store();
                let lock = store.lock(STORE_LOCK).unwrap();
                let folder = lock_folder(&back, &world.root()).unwrap().unwrap();
                let mut work = Work {
                    store: &store,
                    lock: &lock,
                    root: &world.root(),
                    plan: &back,
                    identity: &read_identity(&store).unwrap().unwrap(),
                    journal: Journal::resume(&store, &lock, &back.run).unwrap(),
                    clock: &clock,
                };
                work.finish(&folder).unwrap();
            } else {
                let mut is_blocked = false;
                watched(&world, &back, |name, history| {
                    if is_removed(name, history) && !is_blocked {
                        block();
                        is_blocked = true;
                    }
                });
            }
            let (report, _) = inspected_state(&world, &back.run);
            assert_eq!(report.state, Some(RunState::RolledBack), "{report:?}");
            fs::remove_dir(&path).unwrap();
            fs::rename(&aside, &path).unwrap();
            assert_eq!(records(), before);
            let unchanged = fleet::plan::Outcome::Unchanged(Vec::new());
            assert_eq!(world.outcome(), unchanged);
        }
    }
}

#[test]
fn the_text_says_what_happened_and_what_is_there() {
    let world = World::new();
    world.install("format-note");
    world.pin("2.0.0");
    let plan = world.planned();
    let run = plan.run.to_string();
    let short = |tree: &Digest| tree.hex()[..12].to_owned();
    let tree = |name: &str| short(&world.package(name).tree);
    let old = short(plan.body.changes[1].before.as_ref().unwrap());
    let expected = |now: [&str; 2]| {
        format!(
            "Run {run}, to install example/format-note for codex on desk\n\
             Outcome: committed. Every link was changed and read back\n\
             Last step: 0 s ago\n\
             \n\
             Skills folder: {:?}\n\
             \x20 other\n\
             \x20   before:  nothing\n\
             \x20   planned: example/other, tree {}, version \"2.0.0\"\n\
             \x20   journal: changed\n{}\
             \x20 format-note\n\
             \x20   before:  example/format-note, tree {old}, version \"1.0.0\"\n\
             \x20   planned: example/format-note, tree {}, version \"2.0.0\"\n\
             \x20   journal: changed\n{}\
             \n\
             Digest: {}\n",
            world.path("skills"),
            tree("other"),
            now[0],
            tree("format-note"),
            now[1],
            plan.digest,
        )
    };
    let ago = |text: String| {
        let line = text.lines().find(|l| l.starts_with("Last step: ")).unwrap();
        text.replace(line, "Last step: 0 s ago")
    };
    let done = answered(applying(&world, &plan.run, &[]), "yes\n");
    assert_eq!(
        ago(String::from_utf8(done.stdout).unwrap()),
        expected(["", ""])
    );
    let now = ["    now:     as planned\n"; 2];
    assert_eq!(ago(stdout(&world.fleet(&["inspect", &run]))), expected(now));
    fs::remove_file(world.skill("other")).unwrap();
    edit(&world.release("format-note").join("SKILL.md"));
    let now = [
        "    now:     as before\n",
        "    now:     a link of Fleet, but the files that it leads to were changed\n",
    ];
    assert_eq!(ago(stdout(&world.fleet(&["inspect", &run]))), expected(now));

    // Before it is carried out, and after it was refused.
    let world = World::new();
    let plan = world.planned();
    let run = plan.run.to_string();
    let text = stdout(&world.fleet(&["inspect", &run]));
    let none = "Outcome: there is no journal of this run here. So there is no evidence here that \
                the plan was carried out\n";
    assert!(text.contains(none), "{text}");
    fs::write(world.skill("other"), "mine").unwrap();
    symlink("mine", world.skill(&format!(".fleet-{run}-2"))).unwrap();
    assert_eq!(apply(&world, &plan.run).exit, Some(5));
    let text = stdout(&world.fleet(&["inspect", &run]));
    let place = world.skill("other");
    for part in [
        "Outcome: abandoned. This run changed no link\n".to_owned(),
        format!(
            "Reason: not-managed: {}: a file that Fleet did not make is in the way\n",
            place.display()
        ),
        "    now:     something else\n".to_owned(),
        format!("\nIn the way, or not put back. Fleet left this alone:\n  {place:?}\n"),
        format!(
            "\nUnder a temporary name of this run now. It can be yours, so look before you delete it:\n  {:?}\n",
            world.skill(&format!(".fleet-{run}-2"))
        ),
    ] {
        assert!(text.contains(&part), "{part}\n{text}");
    }
}

/// A disk image, as another disk with a skills folder.
#[cfg(target_os = "macos")]
struct Disk(PathBuf);

#[cfg(target_os = "macos")]
impl Disk {
    fn new(world: &World, system: &str) -> Self {
        let image = world.path("disk.dmg");
        let place = world.path("disk");
        let run = |args: &[&str]| {
            let out = Command::new("/usr/bin/hdiutil")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        let (image, place) = (image.to_str().unwrap(), place.to_str().unwrap());
        run(&["create", "-quiet", "-size", "4m", "-fs", system, image]);
        run(&["attach", "-quiet", "-nobrowse", "-mountpoint", place, image]);
        Self(place.into())
    }
}

#[cfg(target_os = "macos")]
impl Drop for Disk {
    fn drop(&mut self) {
        let mut command = Command::new("/usr/bin/hdiutil");
        let _ = command
            .args(["detach", "-quiet", "-force"])
            .arg(&self.0)
            .status();
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_disk_that_cannot_exchange_two_links_is_left_as_it_is() {
    let world = World::new();
    let disk = Disk::new(&world, "HFS+");
    let folder = disk.0.join("skills");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("notes.txt"), "mine").unwrap();
    let (old, new) = (world.path("skills"), folder.to_str().unwrap());
    world.configure(&[(old.to_str().unwrap(), new)]);
    let plan = world.planned();
    let done = apply(&world, &plan.run);
    let report = done.report();
    assert_eq!(report.state, Some(RunState::Abandoned));
    assert_eq!(report.reason.unwrap().code, ErrorCode::UnsafeStorage);
    assert_eq!(done.exit, Some(5));
    assert_eq!(names(&folder), ["notes.txt"]);
}

/// Installed by a first run: both skills. Planned: to undo that run, so to take
/// `other` away and to put back the old `format-note`. No command makes such a
/// plan yet.
fn before_going_back() -> (World, Plan, Plan) {
    let world = World::new();
    world.install("format-note");
    world.pin("2.0.0");
    bystanders(&world);
    let first = applied(&world);
    let mut body = first.body.clone();
    body.action = PlanAction::Rollback {
        reverses: first.run.clone(),
    };
    for change in &mut body.changes {
        std::mem::swap(&mut change.before, &mut change.after);
    }
    let run = RunId::from_random([3; 16]);
    let back = Plan::new(run.clone(), clock(), first.sources.clone(), body).unwrap();
    let bytes = encode(&back).unwrap();
    let store = world.store();
    store.create(&format!("plans/{run}.json"), &bytes).unwrap();
    (world, first, back)
}

/// The same executor carries out a plan that goes the other way and takes a
/// link away.
#[test]
fn a_plan_can_also_take_a_link_away() {
    use fleet::apply::{Applied, apply};
    let (world, first, back) = before_going_back();
    let run = &back.run;
    // The sources are not needed to go back, not even to build a release again.
    fs::remove_dir_all(world.path("src")).unwrap();
    let tree = back.body.changes[1].after.clone().unwrap();
    let old = Path::new(&back.body.releases).join(tree.hex());
    let free = Command::new("chmod").args(["-R", "u+w"]).arg(&old).status();
    assert!(free.unwrap().success());
    fs::remove_dir_all(&old).unwrap();

    let alice = Actor {
        kind: ActorKind::Human,
        id: "alice".parse().unwrap(),
    };
    let now = clock();
    let mut grant = Grant {
        run: run.clone(),
        plan: back.digest.clone(),
        owner: "alice".parse().unwrap(),
        target: back.body.target.clone(),
        actions: [Action::Apply].into(),
        granted_to: alice.clone(),
        granted_by: alice.clone(),
        granted_at_ms: now,
        expires_at_ms: now + 60_000,
    };
    let (store, root) = (world.store(), world.root());
    assert!(apply(&store, &root, run, &grant, &alice, clock).is_err());
    grant.actions = [Action::Rollback].into();
    let applied = apply(&store, &root, run, &grant, &alice, clock);
    assert_eq!(applied, Ok(Applied::Now));
    let (report, exit) = inspected_state(&world, run);
    assert_eq!((report.state, exit), (Some(RunState::Committed), Some(0)));
    assert!(report.links.iter().all(|l| l.now == Some(Now::AsAfter)));
    assert_eq!(fs::read_link(world.skill("format-note")).unwrap(), old);
    assert_eq!(names(&world.path("skills")).len(), 6);
    assert_eq!(owner(&world, "other"), None);
    let now = owner(&world, "format-note").unwrap();
    assert_eq!((&now.run, now.package.tree), (run, tree));
    assert_ne!(first.run, *run);
}

fn inspected_state(world: &World, run: &RunId) -> (RunReport, Option<i32>) {
    let out = world.fleet(&["inspect", run.as_str(), "--json"]);
    (decode(&out.stdout).unwrap(), out.status.code())
}

/// Nobody reads standard output any more.
fn nowhere() -> Stdio {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    writer.into()
}

#[test]
fn a_run_whose_outcome_cannot_be_printed_is_not_called_a_failure() {
    for options in [&[][..], &["--json"]] {
        let world = World::new();
        let plan = world.planned();
        let run = plan.run.to_string();
        let hint = format!("'fleet inspect {run}' tells how run {run} ended");
        let command = applying(&world, &plan.run, options);
        let done = Terminal::open(command, Some("yes\n"), nowhere()).end();
        assert_eq!(done.exit, Some(6), "{done:?}");
        assert!(done.screen.contains(&hint), "{done:?}");
        assert_installed(&world, "format-note", &plan);
        // Also when it was finished before.
        let mut again = applying(&world, &plan.run, options);
        let again = again.stdout(nowhere()).stderr(Stdio::piped());
        let out = again.spawn().unwrap().wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(6), "{out:?}");
        assert!(stderr(&out).contains(&hint), "{out:?}");

        // Without a run it is what it was: a failure of the program.
        let mut other = world.command(&[&["inspect", &run], options].concat());
        let other = other.stdout(nowhere()).stderr(Stdio::piped());
        let out = other.spawn().unwrap().wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(stderr(&out).contains("cannot write output"), "{out:?}");
    }
}

#[test]
fn a_folder_that_cannot_be_read_is_not_called_empty() {
    let world = World::new();
    let plan = applied(&world);
    let run = plan.run.to_string();
    let text = "Fleet cannot see whether a temporary name of this run is still used.";
    assert_eq!(inspected(&world, &plan.run).0.temporary, Some(Vec::new()));
    assert!(!stdout(&world.fleet(&["inspect", &run])).contains(text));
    chmod(&world.path("skills"), 0o000);
    let (report, exit) = inspected(&world, &plan.run);
    assert_eq!((report.temporary, exit), (None, Some(0)));
    assert!(report.links.iter().all(|l| l.now == Some(Now::Unreadable)));
    assert!(stdout(&world.fleet(&["inspect", &run])).contains(text));
    chmod(&world.path("skills"), 0o755);
    // Nothing is there, and that is certain.
    fs::remove_dir_all(world.path("skills")).unwrap();
    let (report, _) = inspected_state(&world, &plan.run);
    assert_eq!(report.temporary, Some(Vec::new()));
}
