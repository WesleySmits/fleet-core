// Measures the real program against fixed limits, and fails if one is broken.
// `docs/limits.md` says how to run it and what the numbers mean. A time is from
// the start of the program to its end, and only counts after its answer was
// checked. `tests/limits.rs` includes this file, so these are no doc comments.

#[allow(dead_code)]
#[path = "../tests/support/many.rs"]
mod many;
#[allow(dead_code)]
#[path = "../tests/support/repository.rs"]
mod repository;
#[allow(dead_code)]
#[path = "../tests/support/route.rs"]
mod route;
#[allow(dead_code)]
#[path = "../tests/support/mod.rs"]
mod support;
#[allow(dead_code)]
#[path = "../tests/support/talk.rs"]
mod talk;
#[allow(dead_code)]
#[path = "../tests/support/terminal.rs"]
mod terminal;
#[allow(dead_code)]
#[path = "../tests/support/world.rs"]
mod world;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use fleet::contract::{Message, decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::inspect::{Now, RunReport};
use fleet::measure::clock;
use fleet::model::{
    Attempt, Averages, BasisPoints, DayHistory, Digest, Millis, Observation, Plan, RunId, RunState,
    Usage,
};
use fleet::overview::{Computer, Overview};
use fleet::plan::{Answer, Outcome};
use fleet::projects::Projects;
use fleet::projects::prefer::Shown;
use fleet::status::Status;
use many::{Many, measured_at, named};
use route::Two;
use rustix::process::{Pid, test_kill_process_group};
use terminal::Terminal;
use world::{SKILL, World};

/// What is limited. The 95th percentile is the value that at least 95 of 100
/// runs did not exceed.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Of {
    Median,
    P95,
    Most,
}
use Of::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Unit {
    Micros,
    Bytes,
    Count,
}
use Unit::*;

/// Name, what it is about, unit and limits. The part of the name before the dot is
/// what the command line can ask for.
type Row = (&'static str, &'static str, Unit, &'static [(Of, u64)]);

const MS: u64 = 1000;
const KIB: u64 = 1024;

#[rustfmt::skip]
const LIMITS: [Row; 17] = [
    ("B1", "stored status", Micros, &[(P95, 75 * MS)]),
    ("B2", "plan one skill of 134", Micros, &[(Median, 102 * MS), (P95, 200 * MS)]),
    ("B3.run", "apply a finished run again", Micros, &[(P95, 250 * MS)]),
    ("B3.select", "apply, all is right already", Micros, &[(P95, 250 * MS)]),
    ("B3.large", "the same for 6.5 MB", Micros, &[(P95, 250 * MS)]),
    ("B4.time", "5 KiB to a second computer", Micros, &[(P95, 2000 * MS)]),
    ("B4.bytes", "sent and received for that", Bytes, &[(Most, 128 * KIB)]),
    ("B4.connections", "connections for that", Count, &[(Most, 1)]),
    ("B5.fresh", "measure two computers", Micros, &[(P95, 2500 * MS)]),
    ("B5.healthy", "seen despite a silent one", Micros, &[(Most, 2500 * MS)]),
    ("B5.silent", "until that one is given up", Micros, &[(Most, 5000 * MS)]),
    ("B7.status", "peak memory of status", Bytes, &[(Most, 64 * KIB * KIB)]),
    ("B7.plan", "peak memory of plan", Bytes, &[(Most, 64 * KIB * KIB)]),
    ("B7.projects", "peak memory of projects", Bytes, &[(Most, 64 * KIB * KIB)]),
    ("B8.status", "stored status of 101, a day", Micros, &[(P95, 150 * MS)]),
    ("B8.projects", "stored projects, a full list", Micros, &[(P95, 150 * MS)]),
    ("recovery", "reconcile after a kill", Micros, &[(P95, 1000 * MS)]),
];

/// The name of a row, its values, and what else there is to say about them.
type Measured = (&'static str, Vec<u64>, String);

type Group = (&'static str, fn() -> Vec<Measured>);

const GROUPS: [Group; 8] = [
    ("B1", status),
    ("B2", plan),
    ("B3", repeat),
    ("B4", second_computer),
    ("B5", all_computers),
    ("B7", memory),
    ("B8", stored),
    ("recovery", recovery),
];

/// How often: what changes no skills folder, and what does. For `recovery` it is
/// the least. Under `tests/limits.rs` (`cfg!(test)`), smaller counts still test
/// every percentile, limit, and check without running the full benchmark suite.
const MANY: usize = if cfg!(test) { 10 } else { 100 };
const FEW: usize = if cfg!(test) { 3 } else { 30 };
/// For what takes five seconds each time. The limits are for every run then.
const SLOW: usize = if cfg!(test) { 2 } else { 10 };

fn main() {
    // The connection of `ssh` is this program again.
    if let Some(folder) = std::env::var_os("TEST_SSHD") {
        route::connect(Path::new(&folder));
    }
    std::process::exit(run(std::env::args().skip(1)));
}

fn run(args: impl Iterator<Item = String>) -> i32 {
    let (mut wanted, mut is_bench) = (Vec::new(), false);
    for arg in args {
        let is_group = GROUPS.iter().any(|(name, _)| *name == arg);
        match (&*arg, is_group) {
            ("--bench", _) => is_bench = true,
            (_, true) => wanted.push(arg),
            _ => {
                let names = GROUPS.map(|(name, _)| name).join(" ");
                eprintln!("unknown: {arg}; use some of: {names}");
                return 2;
            }
        }
    }
    if !is_bench {
        // `cargo test --all-targets` starts this too.
        println!("Nothing was measured. Use 'cargo bench --bench limits'.");
        return 0;
    }
    let machine = machine();
    println!("{}\n", machine.join(", "));
    println!(
        "{:<15} {:<28} {:>4} {:>9} {:>9}  range",
        "row", "what", "runs", "median", "p95"
    );
    let mut broken = Vec::new();
    for (name, measure) in GROUPS {
        if !wanted.is_empty() && !wanted.iter().any(|w| w == name) {
            continue;
        }
        // The checks are those of the tests, and they panic.
        let measured = std::panic::catch_unwind(|| {
            let measured = measure();
            nothing_runs();
            measured
        });
        match measured {
            Ok(measured) => {
                let due = LIMITS
                    .iter()
                    .filter(|row| row.0.split('.').next() == Some(name));
                assert_eq!(measured.len(), due.count(), "every limit has a value");
                for row in measured {
                    judge(row, &mut broken);
                }
            }
            Err(_) => broken.push(format!("{name}: wrong, see the message above")),
        }
    }
    println!();
    for line in &broken {
        println!("BROKEN {line}");
    }
    if broken.is_empty() {
        println!("Every answer was right and every limit was kept.");
    }
    i32::from(!broken.is_empty())
}

/// Prints one row and compares it with its limits.
fn judge(measured: Measured, broken: &mut Vec<String>) {
    let (name, mut values, note) = measured;
    let &(_, what, unit, limits) = LIMITS.iter().find(|row| row.0 == name).unwrap();
    values.sort();
    let (least, most) = (values[0], values[values.len() - 1]);
    let value = |of| match of {
        Median => at(&values, 50),
        P95 => at(&values, 95),
        Most => most,
    };
    let show = |value| show(unit, value);
    println!(
        "{name:<15} {what:<28} {:>4} {:>9} {:>9}  {} to {}{note}",
        values.len(),
        show(value(Median)),
        show(value(P95)),
        show(least),
        show(most),
    );
    for &(of, allowed) in limits {
        let measured = value(of);
        if measured > allowed {
            let (measured, allowed) = (show(measured), show(allowed));
            broken.push(format!(
                "{name}, {what}: {of:?} is {measured}, allowed is {allowed}"
            ));
        }
    }
}

/// The smallest value that at least this part of all values does not exceed.
fn at(sorted: &[u64], percent: usize) -> u64 {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

fn show(unit: Unit, value: u64) -> String {
    match unit {
        Micros => format!("{:.1} ms", value as f64 / 1e3),
        Bytes if value >= KIB * KIB => format!("{:.1} MiB", value as f64 / (KIB * KIB) as f64),
        Bytes => format!("{:.1} KiB", value as f64 / KIB as f64),
        Count => value.to_string(),
    }
}

/// The kind of computer and how busy it is, without its name.
fn machine() -> Vec<String> {
    let cores = thread::available_parallelism().unwrap();
    let (kind, load) = if cfg!(target_os = "macos") {
        let names = ["-n", "machdep.cpu.brand_string", "vm.loadavg"];
        let text = String::from_utf8(route::run("/usr/sbin/sysctl", &names)).unwrap();
        let (kind, load) = text.split_once('\n').unwrap();
        (kind.to_owned(), load.trim_start_matches("{ ").to_owned())
    } else {
        let text = fs::read_to_string("/proc/cpuinfo").unwrap();
        let kind = text.lines().find_map(|l| l.strip_prefix("model name"));
        let kind = kind.unwrap_or("unknown").trim_matches(['\t', ' ', ':']);
        (kind.into(), fs::read_to_string("/proc/loadavg").unwrap())
    };
    let load = load.split(' ').next().unwrap();
    vec![
        kind,
        format!("{cores} cores"),
        fleet::version::platform().into(),
        format!("load {load} at the start"),
    ]
}

// The program

fn program() -> PathBuf {
    let own = || env!("CARGO_BIN_EXE_fleet").into();
    let path: PathBuf = std::env::var_os("FLEET_PROGRAM").map_or_else(own, PathBuf::from);
    path.canonicalize().expect("the program to measure")
}

/// Also not in a process group of its own, where `timed` would not see it.
fn nothing_runs() {
    let program = program();
    let all = route::run("/bin/ps", &["-axww", "-o", "args="]);
    let all = String::from_utf8_lossy(&all);
    let left = all.lines().find(|l| l.contains(program.to_str().unwrap()));
    assert_eq!(left, None, "a process was left");
}

/// `World::command`, for the program that is measured.
fn command(world: &World, args: &[&str]) -> Command {
    with_environment(world, Command::new(program()), args)
}

fn with_environment(world: &World, mut command: Command, args: &[&str]) -> Command {
    let usual = world.command(args);
    let variables = usual.get_envs().filter_map(|(n, v)| Some((n, v?)));
    command.args(args).env_clear().envs(variables);
    command.current_dir("/");
    command
}

struct Ended {
    micros: u64,
    exit: Option<i32>,
    text: Vec<u8>,
}

impl Ended {
    fn answer<T: Message>(&self) -> T {
        let shown = String::from_utf8_lossy(&self.text);
        assert_eq!(self.exit, Some(0), "{shown}");
        decode(&self.text).unwrap_or_else(|e| panic!("{e}: {shown}"))
    }
}

/// Runs it without a terminal. No process may be left when it has ended.
fn timed(world: &World, mut command: Command) -> Ended {
    // A file, because something that is left could keep a pipe open.
    let path = world.path("answer");
    let out = File::create(&path).unwrap();
    command.stdin(Stdio::null()).stdout(out).process_group(0);
    let started = Instant::now();
    let mut child = command.spawn().unwrap();
    let status = child.wait().unwrap();
    let micros = started.elapsed().as_micros() as u64;
    let group = Pid::from_child(&child);
    assert!(
        test_kill_process_group(group).is_err(),
        "a process was left"
    );
    Ended {
        micros,
        exit: status.code(),
        text: fs::read(&path).unwrap(),
    }
}

fn fleet(world: &World, args: &[&str]) -> Ended {
    timed(world, command(world, args))
}

/// Repeats it once more than asked. The first time does not count.
fn warm(runs: usize, mut once: impl FnMut() -> u64) -> Vec<u64> {
    once();
    (0..runs).map(|_| once()).collect()
}

/// Every path with its inode and the time of its last change, which no program can
/// put back.
type Marks = BTreeMap<PathBuf, (u64, i64, i64)>;

/// This path and all that is below it.
fn marks(path: &Path) -> Marks {
    let stat = path.symlink_metadata().unwrap();
    let mut all = Marks::new();
    if stat.is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            all.extend(marks(&entry.unwrap().path()));
        }
    }
    let mark = (stat.ino(), stat.ctime(), stat.ctime_nsec());
    all.insert(path.to_owned(), mark);
    all
}

// The data

struct Skill {
    name: String,
    version: String,
    requires: Option<String>,
    files: Vec<(String, String)>,
}

fn pin(world: &World, skills: &[Skill]) {
    let mut lock = "schema = 1\n".to_owned();
    for skill in skills {
        let (name, version) = (&skill.name, &skill.version);
        let requires = skill.requires.iter().map(|r| format!("\"example/{r}\""));
        let requires: String = requires.collect();
        lock += &format!(
            "\n[[package]]\nname = \"example/{name}\"\nkind = \"skill\"\nversion = \"{version}\"\n\
             license = \"MIT\"\nsource = \"src/{name}\"\nrequires = [{requires}]\n"
        );
        for (path, text) in &skill.files {
            let file = world.path("src").join(name).join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
            lock += &format!(
                "[[package.files]]\npath = \"{path}\"\nsha256 = \"{}\"\nsize = {}\n\
                 executable = false\n",
                Digest::of(text.as_bytes()).hex(),
                text.len()
            );
        }
    }
    fs::write(world.path("fleet.lock"), lock).unwrap();
}

fn filled(name: &str, path: &str, size: usize) -> String {
    let line = format!("{name}, {path}: one more line of an invented skill.\n");
    line.repeat(size / line.len() + 1)[..size].to_owned()
}

fn numbered(number: usize) -> String {
    format!("skill-{number:03}")
}

/// Set M: 133 skills, of which every odd one requires the next, a package of 6.5
/// MB, and two computers with two products each. Nothing is installed.
fn set_m() -> World {
    let world = World::new();
    let mut skills: Vec<_> = (1..=133)
        .map(|number| Skill {
            name: numbered(number),
            version: "1.0.0".into(),
            requires: (number % 2 == 1 && number < 133).then(|| numbered(number + 1)),
            files: [("SKILL.md", 4000), ("docs/more.md", 8000), ("run.sh", 1000)]
                .map(|(path, size)| (path.into(), filled(&numbered(number), path, size)))
                .into(),
        })
        .collect();
    let parts = (1..65).map(|part| format!("data/{part}.txt"));
    let parts = parts.chain(["SKILL.md".into()]);
    skills.push(Skill {
        name: "large".into(),
        version: "1.0.0".into(),
        requires: None,
        files: parts
            .map(|path| (path.clone(), filled("large", &path, 100_000)))
            .collect(),
    });
    pin(&world, &skills);
    fs::create_dir(world.path("skills-b")).unwrap();
    let names = skills.iter().map(|s| format!("\"example/{}\"", s.name));
    let names = names.collect::<Vec<_>>().join(", ");
    let (platform, here) = (fleet::version::platform(), world.path(""));
    let here = here.display();
    let text = format!(
        "schema = 1\nowner = \"alice\"\n\n\
         [targets.desk]\nplatform = \"{platform}\"\ntransport = \"local\"\nprofiles = [\"work\"]\n\
         [targets.desk.products.codex]\nskills = \"{here}skills\"\n\
         [targets.desk.products.claude]\nskills = \"{here}skills-b\"\n\n\
         [targets.laptop]\nplatform = \"{platform}\"\ntransport = \"ssh\"\nssh = \"laptop\"\n\
         fleet = \"/opt/fleet\"\nprofiles = [\"work\"]\n\
         [targets.laptop.products.codex]\nskills = \"/Users/example/.codex/skills\"\n\
         [targets.laptop.products.claude]\nskills = \"/Users/example/.claude/skills\"\n\n\
         [profiles.work]\nskills = [{names}]\n"
    );
    fs::write(world.path("fleet.toml"), text).unwrap();
    world
}

/// `plan` or `apply` of one skill of set M.
#[rustfmt::skip]
fn about<'a>(what: &'a str, product: &'a str, skill: &'a str) -> [&'a str; 8] {
    [what, "--target", "desk", "--product", product, "--select", skill, "--json"]
}

/// The plan in this answer, which has to add exactly these skills.
fn planned(answer: &Ended, folder: &Path, expected: &[(String, Digest)]) -> Plan {
    let answer: Answer = answer.answer();
    let Outcome::Planned(plan) = answer.outcome else {
        panic!("{answer:?}")
    };
    assert_eq!(Path::new(&plan.body.folder.path), folder);
    let changes = plan.body.changes.iter();
    let mut changes: Vec<_> = changes
        .map(|change| {
            assert_eq!(change.before, None);
            (change.name.to_string(), change.after.clone().unwrap())
        })
        .collect();
    changes.sort();
    assert_eq!(changes, expected);
    *plan
}

/// These skills with the digests that the lock file gives them.
fn trees(world: &World, names: &[String]) -> Vec<(String, Digest)> {
    let desired = world.checked().desired.expect("no problems");
    let tree = |name: &String| {
        let package = &desired.packages[&format!("example/{name}").parse().unwrap()];
        (name.clone(), package.tree.clone())
    };
    names.iter().map(tree).collect()
}

/// Installs a skill with a `yes` in a terminal.
fn install(world: &World, skill: &str) -> RunReport {
    let command = command(world, &about("apply", "codex", skill));
    let done = Terminal::open(command, Some("yes\n"), Stdio::piped()).end();
    let report = done.report();
    assert_eq!(report.state, Some(RunState::Committed), "{done:?}");
    assert_eq!(done.exit, Some(0));
    report
}

// The rows

fn measured_status(world: &World) -> Status {
    let args = ["status", "--refresh", "--json"];
    let status: Status = fleet(world, &args).answer();
    assert!(!status.is_empty() && !status.has_failure(), "{status:?}");
    status
}

fn check_status(known: &Status, answer: &Ended) {
    let now: Status = answer.answer();
    assert_eq!(now.lost, None);
    assert_eq!(now.cpu.reading, known.cpu.reading);
    assert_eq!(now.memory.reading, known.memory.reading);
    assert_eq!(now.disk.reading, known.disk.reading);
}

fn status() -> Vec<Measured> {
    let world = set_m();
    let known = measured_status(&world);
    let before = marks(&world.root());
    let times = warm(MANY, || {
        let answer = fleet(&world, &["status", "--json"]);
        check_status(&known, &answer);
        answer.micros
    });
    assert_eq!(marks(&world.root()), before);
    vec![("B1", times, String::new())]
}

const ONE: &str = "skill:example/skill-001";

fn plan() -> Vec<Measured> {
    let world = set_m();
    let expected = trees(&world, &[numbered(1), numbered(2)]);
    let folders = ["skills", "skills-b", "src"].map(|name| world.path(name));
    let before = folders.each_ref().map(|folder| marks(folder));
    let times = warm(MANY, || {
        let answer = fleet(&world, &about("plan", "codex", ONE));
        planned(&answer, &world.path("skills"), &expected);
        answer.micros
    });
    assert_eq!(folders.each_ref().map(|folder| marks(folder)), before);
    vec![("B2", times, String::new())]
}

fn repeat() -> Vec<Measured> {
    let world = set_m();
    let first = install(&world, ONE);
    install(&world, "skill:example/large");
    let folders = [world.path("skills"), world.root()];
    // Links, releases and owner records, and everything else that Fleet keeps.
    let before = folders.each_ref().map(|folder| marks(folder));
    let is_same = || assert_eq!(folders.each_ref().map(|folder| marks(folder)), before);
    let again = warm(MANY, || {
        let answer = fleet(&world, &["apply", first.run.as_str(), "--json"]);
        assert_eq!(answer.answer::<RunReport>(), first);
        is_same();
        answer.micros
    });
    let select = |skill: &str| {
        warm(MANY, || {
            let answer = fleet(&world, &about("apply", "codex", skill));
            let outcome = answer.answer::<Answer>().outcome;
            assert_eq!(outcome, Outcome::Unchanged(Vec::new()));
            is_same();
            answer.micros
        })
    };
    vec![
        ("B3.run", again, String::new()),
        ("B3.select", select(ONE), String::new()),
        ("B3.large", select("skill:example/large"), String::new()),
    ]
}

/// Set S. Every run brings another version of the one skill.
fn second_computer() -> Vec<Measured> {
    let two = Two::new();
    fs::remove_file(two.ssh("fleet")).unwrap();
    symlink(program(), two.ssh("fleet")).unwrap();
    let theirs = ["AGENTS.md", "own-skill"].map(|name| two.laptop.skill(name));
    fs::write(&theirs[0], "Always answer in rhyme.\n").unwrap();
    symlink("/opt/example/own-skill", &theirs[1]).unwrap();
    let before = theirs.each_ref().map(|path| marks(path));
    two.pair();
    let mut number = 0;
    let (mut bytes, mut connections) = (Vec::new(), Vec::new());
    let times = warm(FEW, || {
        number += 1;
        // Contents that `ssh` could not make smaller.
        let mut text = format!("{number}\n");
        while text.len() < 5 * KIB as usize {
            text += Digest::of(text.as_bytes()).hex();
        }
        text.truncate(5 * KIB as usize);
        let skill = Skill {
            name: "format-note".into(),
            version: format!("1.0.{number}"),
            requires: None,
            files: vec![("SKILL.md".into(), text.clone())],
        };
        pin(&two.desk, &[skill]);
        two.is_quiet();
        let _ = fs::remove_file(two.ssh("wire"));
        let select = format!("skill:{SKILL}");
        let args = ["apply", "--target", "laptop", "--select", &select, "--json"];
        let command = command(&two.desk, &args);
        let started = Instant::now();
        let mut terminal = Terminal::open(command, Some("yes\n"), Stdio::piped());
        terminal.child.wait().unwrap();
        let micros = started.elapsed().as_micros() as u64;
        let done = terminal.end();
        assert_eq!(done.report().state, Some(RunState::Committed), "{done:?}");
        assert_eq!(done.exit, Some(0));
        let there = two.laptop.skill("format-note").join("SKILL.md");
        assert_eq!(fs::read_to_string(there).unwrap(), text);
        // This also waits until `ssh` and `sshd` have gone.
        let wire = two.wire();
        assert!(wire.iter().map(|[up, _]| up).sum::<u64>() > 5 * KIB);
        bytes.push(wire.iter().flatten().sum());
        connections.push(wire.len() as u64);
        micros
    });
    assert_eq!(theirs.each_ref().map(|path| marks(path)), before);
    vec![
        ("B4.time", times, String::new()),
        ("B4.bytes", bytes.split_off(1), String::new()),
        ("B4.connections", connections.split_off(1), String::new()),
    ]
}

const REFRESH: [&str; 4] = ["status", "--all", "--refresh", "--json"];

/// This computer and another one, and then also one that accepts a connection and
/// never says anything.
fn all_computers() -> Vec<Measured> {
    let mut many = Many::new();
    fs::remove_file(many.two.ssh("fleet")).unwrap();
    symlink(program(), many.two.ssh("fleet")).unwrap();
    let fresh = warm(FEW, || {
        let before = clock();
        let ended = fleet(&many.two.desk, &REFRESH);
        let all: Overview = ended.answer();
        assert!(all.computers.iter().all(Computer::is_measured), "{all:?}");
        assert!(works(&all, before), "{all:?}");
        many.two.is_quiet();
        ended.micros
    });

    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    many.add_at("silent", silent.local_addr().unwrap());
    let mut healthy = Vec::new();
    let whole = warm(SLOW, || {
        let desk = &many.two.desk;
        let before = clock();
        let (ended, seen) = thread::scope(|threads| {
            let reader = threads.spawn(|| seen(desk, before));
            (fleet(desk, &REFRESH), reader.join().unwrap())
        });
        healthy.push(seen);
        assert_eq!(ended.exit, Some(1));
        let all: Overview = decode(&ended.text).unwrap();
        assert!(works(&all, before), "{all:?}");
        let failure = &named(&all, "silent").cpu.reading.failure;
        let code = failure.as_ref().map(|failure| failure.error.code);
        assert_eq!(code, Some(ErrorCode::NotReachable), "{all:?}");
        many.two.is_quiet();
        ended.micros
    });
    vec![
        ("B5.fresh", fresh, String::new()),
        ("B5.healthy", healthy.split_off(1), String::new()),
        ("B5.silent", whole, String::new()),
    ]
}

/// Whether both that work were measured after this moment.
fn works(all: &Overview, before: Millis) -> bool {
    let is_new = |name| measured_at(named(all, name)).is_some_and(|at| at >= before);
    named(all, "desk").is_here && is_new("desk") && is_new("laptop")
}

/// How long it takes until another process that only reads can see that.
fn seen(desk: &World, before: Millis) -> u64 {
    let started = Instant::now();
    loop {
        let out = command(desk, &["status", "--all", "--json"]).output();
        let all: Overview = decode(&out.unwrap().stdout).unwrap();
        let micros = started.elapsed().as_micros() as u64;
        if works(&all, before) {
            return micros;
        }
        assert!(micros < 20_000 * MS, "never seen");
        thread::sleep(Duration::from_millis(20));
    }
}

/// The same with `time` in between, which says how much memory the program had
/// at most. It is small itself, and a new process on Linux starts with the peak
/// of the one that made it.
fn peak(world: &World, args: &[&str]) -> (Ended, u64) {
    let mut time = Command::new("/usr/bin/time");
    let notes = world.path("time");
    time.arg("-o").arg(&notes);
    let is_mac = cfg!(target_os = "macos");
    time.args(if is_mac { &["-l"][..] } else { &["-f", "%M"] });
    time.arg(program());
    let ended = timed(world, with_environment(world, time, args));
    let text = fs::read_to_string(notes).unwrap();
    let line = text.lines().find(|l| !is_mac || l.contains("maximum res"));
    let number = line.and_then(|line| line.split_whitespace().next());
    let number: u64 = number.unwrap().parse().unwrap();
    (ended, if is_mac { number } else { number * KIB })
}

fn memory() -> Vec<Measured> {
    let world = set_m();
    let known = measured_status(&world);
    let status = warm(MANY, || {
        let (answer, bytes) = peak(&world, &["status", "--json"]);
        check_status(&known, &answer);
        bytes
    });
    let expected = trees(&world, &[numbered(1), numbered(2)]);
    let plan = warm(MANY, || {
        let (answer, bytes) = peak(&world, &about("plan", "codex", ONE));
        planned(&answer, &world.path("skills"), &expected);
        bytes
    });
    let world = World::new();
    let (seen, _) = full_list(&world);
    let projects = warm(MANY, || {
        let (answer, bytes) = peak(&world, &["projects", "--json"]);
        check_list(&seen, &answer);
        bytes
    });
    vec![
        ("B7.status", status, String::new()),
        ("B7.plan", plan, String::new()),
        ("B7.projects", projects, String::new()),
    ]
}

/// A full day of invented values that end now, of which some attempts failed.
fn invented(number: u64, now: Millis) -> (Observation, DayHistory) {
    let mut known = Observation::NEVER;
    let mut history = DayHistory::empty(now);
    for quarter in (0..96).rev() {
        let part = (quarter * 97 + number * 131) % 10_000;
        let mut attempt = Attempt {
            at_ms: now - quarter * 15 * 60 * MS,
            cpu: BasisPoints::try_from(part as u16),
            memory: Usage::new(part << 20, 10_000 << 20),
            disk: Usage::new(part << 24, 10_000 << 24),
        };
        history.record(&attempt, now);
        if number.is_multiple_of(5) && quarter < 8 {
            attempt.cpu = Err(Error::new(ErrorCode::NotReachable, "no connection"));
            history.record(&attempt, now);
        }
        known.record(attempt, now);
    }
    (known, history)
}

fn without_failures(history: &DayHistory) -> serde_json::Value {
    let mut history = serde_json::to_value(history).unwrap();
    history.as_object_mut().unwrap().remove("failed").unwrap();
    history
}

/// All computers that a configuration can have, while a refresh of one of them
/// waits for an answer that never comes.
fn stored() -> Vec<Measured> {
    vec![stored_day(), stored_projects()]
}

fn stored_day() -> Measured {
    let two = Two::new();
    two.pair();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let config = fs::read_to_string(two.ssh("config")).unwrap();
    let own = format!("Host desk\nHostName 127.0.0.1\nPort {port}\nProxyCommand none\n\n");
    fs::write(two.ssh("config"), own + &config).unwrap();
    let store = two.desk.store();
    let now = clock();
    let mut targets = String::new();
    let mut expected = Vec::new();
    for number in 0..101 {
        let (name, file) = match number {
            0 => (None, "this-computer".into()),
            100 => (Some("laptop".to_owned()), "targets/laptop".to_owned()),
            _ => {
                let name = format!("computer-{number:02}");
                targets += &format!(
                    "[targets.{name}]\nplatform = \"linux-x86_64\"\ntransport = \"ssh\"\n\
                     ssh = \"example\"\nfleet = \"/opt/fleet\"\n\n"
                );
                (Some(name.clone()), format!("targets/{name}"))
            }
        };
        let (known, history) = invented(number, now);
        if name.is_some() {
            // The same day again, so the answer does not change.
            let data = |bytes: Vec<u8>| {
                let document: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                document["data"].clone()
            };
            let own = serde_json::json!({"now_ms": now, "day": data(encode(&history).unwrap()),
                "averages": data(encode(&Averages::empty(now)).unwrap())});
            // All count, because the others have no pairing here that says something else.
            let pairing = two.pairing().unwrap().id;
            let theirs = serde_json::json!({"schema": "fleet.their-history",
                "version": {"major": 1, "minor": 0},
                "data": {"pairing": pairing, "asked": {"asked_ms": now, "question": "a".repeat(64)}, "read_ms": now, "own": own,
                    "error": null}});
            let path = format!("theirs/{file}.json");
            store.replace(&path, theirs.to_string().as_bytes()).unwrap();
        }
        for (folder, bytes) in [("status", encode(&known)), ("history", encode(&history))] {
            let path = format!("{folder}/{file}.json");
            store.replace(&path, &bytes.unwrap()).unwrap();
        }
        expected.push((name, known, history));
    }
    let profiles = "[profiles.work]";
    two.configure(&[(profiles, &format!("{targets}{profiles}"))]);
    let check = |answer: &Ended| {
        let all: Overview = answer.answer();
        assert_eq!(all.computers.len(), expected.len());
        for (one, (name, known, history)) in all.computers.iter().zip(&expected) {
            assert_eq!(one.target.as_ref().map(|id| id.as_str()), name.as_deref());
            assert_eq!((&one.error, &one.history_error), (&None, &None));
            let (day, history) = (one.history.as_ref().unwrap(), history.moved_to(all.now_ms));
            if name.as_deref() != Some("laptop") {
                assert_eq!(one.cpu.reading, known.cpu);
                assert_eq!(one.memory.reading, known.memory);
                assert_eq!(one.disk.reading, known.disk);
                assert_eq!(*day, history);
                continue;
            }
            // To this one the refresh that waits adds a failure in the end, so the
            // failures are not compared.
            assert_eq!(one.cpu.reading.last_good, known.cpu.last_good);
            assert_eq!(one.memory.reading.last_good, known.memory.last_good);
            assert_eq!(one.disk.reading.last_good, known.disk.last_good);
            assert_eq!(without_failures(day), without_failures(&history));
        }
    };
    let mut waiting: Option<(Child, TcpStream)> = None;
    let times = warm(MANY, || {
        loop {
            let (refresh, _) = waiting.get_or_insert_with(|| {
                let mut refresh =
                    command(&two.desk, &["status", "--target", "laptop", "--refresh"]);
                let refresh = refresh.stdout(Stdio::null()).spawn().unwrap();
                (refresh, silent.accept().unwrap().0)
            });
            let answer = fleet(&two.desk, &["status", "--all", "--json"]);
            check(&answer);
            if refresh.try_wait().unwrap().is_none() {
                return answer.micros;
            }
            // It gave up in the meantime, so this one does not count.
            waiting = None;
        }
    });
    let (mut refresh, _connection) = waiting.unwrap();
    assert_eq!(refresh.wait().unwrap().code(), Some(1));
    ("B8.status", times, String::new())
}

const LIST: &str = "projects/this-computer.json";

fn look(world: &World) -> Command {
    command(world, &["projects", "--refresh", "--json"])
}

/// Stores a list with as many checkouts as fit in one document, and as many
/// preferences as there can be. Gives that list, also as it is stored.
fn full_list(world: &World) -> (Shown, Vec<u8>) {
    fs::remove_file(world.path("fleet.toml")).unwrap();
    repository::repository(&world.path("private/Projects/shop"));
    let seen: Projects = repository::printed(&look(world).output().unwrap());
    let seen = repository::large(&seen);
    let bytes = encode(&seen).unwrap();
    let preferences = repository::many_preferences(&seen);
    let store = world.store();
    store.replace(LIST, &bytes).unwrap();
    let file = "projects/preferences.json";
    store.replace(file, &encode(&preferences).unwrap()).unwrap();
    (Shown::new(seen, Ok(preferences.of(None).clone())), bytes)
}

fn check_list(expected: &Shown, answer: &Ended) {
    let shown: Shown = answer.answer();
    assert_eq!(shown.projects, expected.projects);
    assert_eq!(shown.preferences, expected.preferences);
}

/// While another process looks and waits for a project that gives no answer.
fn stored_projects() -> Measured {
    let world = World::new();
    let shop = world.path("private/Projects/shop");
    let (seen, bytes) = full_list(&world);
    repository::make_slow(&shop);
    let mut waiting: Option<Child> = None;
    let times = warm(MANY, || {
        loop {
            let refresh = waiting.get_or_insert_with(|| {
                world.store().replace(LIST, &bytes).unwrap();
                look(&world).stdout(Stdio::null()).spawn().unwrap()
            });
            let answer = fleet(&world, &["projects", "--json"]);
            // It is ready after some time, and then stores what it saw itself.
            if refresh.try_wait().unwrap().is_none() {
                check_list(&seen, &answer);
                return answer.micros;
            }
            waiting = None;
        }
    });
    repository::let_go(&shop, &mut waiting.unwrap());
    let note = format!(", {}", show(Bytes, bytes.len() as u64));
    ("B8.projects", times, note)
}

/// Into how many steps the time of one whole run is divided.
const STEPS: u32 = 40;

/// Kills `apply` later and later, each time for two other skills, until one ends
/// before the kill. Then it starts with an early kill again. Every unfinished run
/// is settled, and that is measured. It stops after a complete round, so that
/// late moments count as much as early ones.
fn recovery() -> Vec<Measured> {
    let world = set_m();
    let mut attempts = ["codex", "claude"]
        .into_iter()
        .flat_map(|product| (1..132).step_by(2).map(move |number| (product, number)));
    // Starts a run and says yes. Gives the plan and the running program.
    let mut start = || {
        let (product, number) = attempts.next().expect("enough interrupted runs");
        let skill = format!("skill:example/{}", numbered(number));
        let expected = trees(&world, &[numbered(number), numbered(number + 1)]);
        let folder = world.path(if product == "codex" {
            "skills"
        } else {
            "skills-b"
        });
        let answer = fleet(&world, &about("plan", product, &skill));
        let plan = planned(&answer, &folder, &expected);
        let others = installed(&world, &folder);
        let args = ["apply", plan.run.as_str(), "--json"];
        let terminal = Terminal::start(command(&world, &args));
        assert!(terminal.wait(), "no question");
        terminal.answer("yes\n");
        (plan, others, terminal)
    };
    let (_, _, whole) = start();
    let started = Instant::now();
    assert_eq!(whole.end().exit, Some(0));
    let whole = started.elapsed();

    let mut times = Vec::new();
    let mut states = BTreeMap::<String, usize>::new();
    let mut step = 0;
    while times.len() < FEW || step > 0 {
        let (plan, others, mut terminal) = start();
        thread::sleep(whole * step / STEPS);
        // An error if it has ended already.
        let _ = terminal.child.kill();
        let is_late = terminal.end().signal.is_none();
        step = if is_late { 0 } else { step + 1 };
        let mut report = inspect(&world, &plan.run);
        if let Some(state) = report.state.filter(|state| !state.is_final()) {
            *states.entry(format!("{state:?}")).or_default() += 1;
            let answer = fleet(&world, &["reconcile", plan.run.as_str(), "--json"]);
            report = answer.answer();
            times.push(answer.micros);
        }
        all_or_none(&world, &report, &plan, others);
    }
    let states = states
        .iter()
        .map(|(state, count)| format!("{count} {state}"));
    let note = format!("; killed at: {}", states.collect::<Vec<_>>().join(", "));
    vec![("recovery", times, note)]
}

fn inspect(world: &World, run: &RunId) -> RunReport {
    let answer = fleet(world, &["inspect", run.as_str(), "--json"]);
    let report: RunReport = decode(&answer.text).unwrap();
    let is_open = report.state.is_some_and(|state| !state.is_final());
    assert_eq!(answer.exit, Some(if is_open { 6 } else { 0 }));
    report
}

/// What is in this skills folder and in the one with the records of owners.
fn installed(world: &World, folder: &Path) -> Marks {
    let owners = world.root().join("owners");
    let mut all = Marks::new();
    for folder in [folder, &owners].into_iter().filter(|f| f.exists()) {
        all.extend(marks(folder));
        all.remove(folder);
    }
    // An interrupted write, which `docs/storage.md` allows here.
    let half = owners.join(".tmp-");
    let half = half.to_str().unwrap();
    all.retain(|path, _| !path.to_str().unwrap().starts_with(half));
    all
}

/// All links of the plan have to be there now, or none. What was in the folder
/// before has to be as it was, with its owners, and there is nothing else.
fn all_or_none(world: &World, report: &RunReport, plan: &Plan, others: Marks) {
    let now = match report.state {
        Some(RunState::Committed) => Now::AsAfter,
        None | Some(RunState::RolledBack | RunState::Abandoned) => Now::AsBefore,
        _ => panic!("{report:?}"),
    };
    assert_eq!(report.links.len(), 2);
    assert!(report.links.iter().all(|link| link.now == Some(now)));
    assert_eq!(report.temporary, Some(Vec::new()));
    let folder = Path::new(&plan.body.folder.path);
    let mut found = installed(world, folder);
    for change in &plan.body.changes {
        let link = folder.join(change.name.as_str());
        let tree = change.after.as_ref().filter(|_| now == Now::AsAfter);
        let release = tree.map(|tree| Path::new(&plan.body.releases).join(tree.hex()));
        assert_eq!(fs::read_link(&link).ok(), release);
        found.remove(&link);
        let name = Digest::of(link.to_str().unwrap().as_bytes());
        let record = format!("owners/{}.json", name.hex());
        let record = world.root().join(record);
        let is_owned = found.remove(&record).is_some();
        assert!(is_owned || now == Now::AsBefore, "no owner of {link:?}");
    }
    assert_eq!(found, others);
}
