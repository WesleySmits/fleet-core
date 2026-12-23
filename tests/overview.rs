//! All computers of the owner at once, some of which are in trouble, over the real
//! `ssh`.

#[allow(dead_code)]
#[path = "support/route.rs"]
mod route;
#[allow(dead_code)]
mod support;
#[allow(dead_code)]
#[path = "support/talk.rs"]
mod talk;
#[allow(dead_code)]
#[path = "support/terminal.rs"]
mod terminal;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::Stdio;
use std::sync::{PoisonError, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use fleet::contract::{MAX_MESSAGE_BYTES, decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::model::*;
use fleet::overview::{self, Computer, Overview};
use fleet::remote;
use fleet::status::{self, Status};
use fleet::version::platform;
use route::*;
use talk::*;
use world::*;

#[test]
fn other_process() {
    perform();
}

const STORED: [&str; 3] = ["status", "--all", "--json"];
const REFRESH: [&str; 4] = ["status", "--all", "--refresh", "--json"];
const REFRESH_TEXT: [&str; 3] = ["status", "--all", "--refresh"];

/// A controller `desk` with `laptop`, which works, and others that are added.
struct Many {
    two: Two,
    targets: String,
}

impl Many {
    fn new() -> Self {
        let two = Two::new();
        two.pair();
        let targets = format!(
            "[targets.desk]\nplatform = \"{}\"\ntransport = \"local\"\n\n",
            platform()
        );
        let many = Self { two, targets };
        many.configure();
        many
    }

    fn configure(&self) {
        let profiles = "[profiles.work]";
        let more = format!("{}{profiles}", self.targets);
        self.two.configure(&[(profiles, &more)]);
    }

    /// A target behind this host, which is paired unless a test undoes that.
    fn add(&mut self, name: &str, host: &str) {
        self.add_with(name, host, "fleet");
        let mut paired = self.two.paired().unwrap();
        paired.enrolment.target.id = name.parse().unwrap();
        self.write(&format!("paired/{name}.json"), &encode(&paired).unwrap());
    }

    fn add_with(&mut self, name: &str, host: &str, fleet: &str) {
        self.targets += &format!(
            "[targets.{name}]\nplatform = \"{}\"\ntransport = \"ssh\"\nssh = \"{host}\"\n\
             fleet = \"{}\"\nssh_config = \"{}\"\nprofiles = [\"work\"]\n\
             [targets.{name}.products.codex]\nskills = \"{}\"\n\n",
            platform(),
            self.two.ssh(fleet).display(),
            self.two.ssh("config").display(),
            self.two.laptop.path("skills").display()
        );
        self.configure();
    }

    /// The same, where `ssh` finds this address.
    fn add_at(&mut self, name: &str, address: SocketAddr) {
        let path = self.two.ssh("config");
        let old = fs::read_to_string(&path).unwrap();
        let (host, port) = (address.ip(), address.port());
        let own = format!("Host {name}\nHostName {host}\nPort {port}\nProxyCommand none\n\n");
        fs::write(path, own + &old).unwrap();
        self.add(name, name);
    }

    /// A complete installation behind the same `sshd`, which stops saying anything
    /// when it has to measure.
    fn add_halfway(&mut self, name: &str) -> World {
        let world = World::new();
        fs::remove_dir(world.path("skills")).unwrap();
        fs::create_dir(world.path("skills")).unwrap();
        let (folder, helper) = (self.two.ssh(""), format!("fleet-{name}"));
        let line = format!(
            "FLEET_HOME={} TEST_WORKER=2 exec {} --skip {}",
            world.root().display(),
            test_program(),
            folder.display()
        );
        self.two.script(&helper, &line);
        self.add_with(name, "desk", &helper);
        let skills = |world: &World| world.path("skills").to_str().unwrap().to_owned();
        let (theirs, ours) = (skills(&self.two.laptop), skills(&world));
        let at = self.targets.rfind(&theirs).unwrap();
        self.targets.replace_range(at..at + theirs.len(), &ours);
        self.configure();
        let offer = offered_as(&world, name, "alice");
        self.two.hide(offer.code.shown());
        let (root, id) = (self.two.desk.root(), name.parse().unwrap());
        remote::accept(&root, &self.two.desired(), &id, &offer.code, LIMIT).unwrap();
        world
    }

    fn write(&self, path: &str, bytes: &[u8]) {
        self.two.desk.store().replace(path, bytes).unwrap();
    }

    fn ask(&self, args: &[&str]) -> (Option<i32>, Overview) {
        let out = self.two.fleet(&self.two.desk, args);
        let overview = decode(&out.stdout).unwrap_or_else(|e| panic!("{e} {out:?}"));
        (out.status.code(), overview)
    }
}

/// Values from long ago.
fn old_values() -> Vec<u8> {
    let mut known = Observation::NEVER;
    let attempt = Attempt {
        at_ms: 1000,
        cpu: BasisPoints::try_from(1234),
        memory: Usage::new(4 << 30, 16 << 30),
        disk: Usage::new(100 << 30, 400 << 30),
    };
    known.record(attempt, 1000);
    encode(&known).unwrap()
}

fn status_file(name: &str) -> String {
    format!("status/targets/{name}.json")
}

fn local() -> TcpListener {
    TcpListener::bind("127.0.0.1:0").unwrap()
}

/// An address on this computer where a connection is not refused and never made
/// either. What it returns besides has to stay.
fn nowhere() -> (SocketAddr, Vec<TcpStream>, TcpListener) {
    let listener = local();
    if cfg!(target_os = "macos") {
        // This belongs to the loopback network, but not to anybody on it.
        return ("127.0.0.2:9".parse().unwrap(), Vec::new(), listener);
    }
    // Linux says nothing if as many connections wait there already as fit.
    rustix::net::listen(&listener, 1).unwrap();
    let address = listener.local_addr().unwrap();
    let mut waiting = Vec::new();
    loop {
        match TcpStream::connect_timeout(&address, Duration::from_millis(300)) {
            Ok(stream) => waiting.push(stream),
            Err(e) if e.kind() == ErrorKind::TimedOut => return (address, waiting, listener),
            Err(e) => panic!("{e}"),
        }
        assert!(waiting.len() < 200, "it never fills up");
    }
}

fn named<'a>(overview: &'a Overview, name: &str) -> &'a Computer {
    let is_it = |c: &&Computer| c.target.as_ref().is_some_and(|id| id.as_str() == name);
    overview.computers.iter().find(is_it).unwrap()
}

fn measured_at(computer: &Computer) -> Option<Millis> {
    Some(computer.cpu.reading.last_good.as_ref()?.measured_at_ms)
}

/// The error of the last attempt, which is the same for all three values.
fn failure(computer: &Computer) -> String {
    let of = |failure: &Option<Failure>| failure.as_ref().unwrap().error.clone();
    let error = of(&computer.cpu.reading.failure);
    assert_eq!(of(&computer.memory.reading.failure), error);
    assert_eq!(of(&computer.disk.reading.failure), error);
    assert_eq!(error.code, ErrorCode::NotReachable, "{error}");
    assert_eq!(computer.error, None);
    error.to_string()
}

const MOST: Duration = Duration::from_secs(5);

/// A hundred `ssh` at once would disturb whatever else measures time here.
static CROWD: RwLock<()> = RwLock::new(());

fn together() -> RwLockReadGuard<'static, ()> {
    CROWD.read().unwrap_or_else(PoisonError::into_inner)
}

#[test]
fn trouble_with_one_computer_never_holds_up_the_others() {
    let _together = together();
    let mut many = Many::new();
    let (silent, nowhere) = (local(), nowhere());
    let refused = local().local_addr().unwrap();
    many.add_at("silent", silent.local_addr().unwrap());
    many.add_at("deaf", nowhere.0);
    many.add_at("refused", refused);
    let _halfway = many.add_halfway("halfway");
    for name in ["silent", "deaf", "refused", "halfway", "unpaired", "newer"] {
        many.write(&status_file(name), &old_values());
    }
    many.add("unpaired", "desk");
    many.two
        .desk
        .store()
        .remove("paired/unpaired.json")
        .unwrap();
    many.add_at("damaged", silent.local_addr().unwrap());
    many.write(&status_file("damaged"), b"{");
    many.add_at("newer", silent.local_addr().unwrap());
    let newer = String::from_utf8(old_values()).unwrap();
    let newer = newer.replace("\"major\":1", "\"major\":2");
    many.write(&status_file("newer"), newer.as_bytes());

    let before = fleet::measure::clock();
    let started = Instant::now();
    let mut child = many.two.desk.command(&REFRESH);
    let child = child.stdout(Stdio::piped()).spawn().unwrap();
    // Another process sees what works, long before the end.
    let seen = loop {
        let (exit, now) = many.ask(&STORED);
        assert_eq!(exit, Some(0));
        let is_new = |name| measured_at(named(&now, name)).is_some_and(|at| at >= before);
        if is_new("desk") && is_new("laptop") {
            break started.elapsed();
        }
        assert!(started.elapsed() < MOST);
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = child.wait_with_output().unwrap();
    let took = started.elapsed();
    assert!(took < MOST, "{took:?}");
    assert!(
        seen + Duration::from_millis(500) < took,
        "{seen:?} {took:?}"
    );
    many.two.is_quiet();

    assert_eq!(out.status.code(), Some(1));
    let all: Overview = decode(&out.stdout).unwrap();
    let names = all.computers.iter().map(|c| c.target.as_ref().unwrap());
    let names: Vec<_> = names.map(TargetId::as_str).collect();
    let others = [
        "damaged", "deaf", "halfway", "laptop", "newer", "refused", "silent", "unpaired",
    ];
    assert_eq!(names, [&["desk"][..], &others].concat());
    for name in ["desk", "laptop"] {
        let one = named(&all, name);
        assert!(one.is_measured() && !one.cpu.is_old, "{one:?}");
        assert!(measured_at(one).unwrap() >= before);
        assert_eq!(one.is_here, name == "desk");
    }
    // Storing the outcomes of this many takes a little of the time.
    let late = "within 4.4 s";
    for (name, says) in [
        ("silent", late),
        ("deaf", late),
        ("halfway", late),
        ("refused", "Connection refused"),
    ] {
        let one = named(&all, name);
        assert!(failure(one).contains(says), "{one:?}");
        assert_eq!(measured_at(one), Some(1000));
        assert!(one.cpu.is_old && one.memory.is_old && one.disk.is_old);
    }
    let damaged = named(&all, "damaged");
    assert!(failure(damaged).contains(late));
    let lost = damaged.lost.as_ref().unwrap();
    assert_eq!(lost.code, ErrorCode::InvalidMessage);
    let refused = |name, code| {
        let one = named(&all, name);
        assert_eq!(one.error.as_ref().unwrap().code, code, "{one:?}");
        assert_eq!(one.cpu.reading.failure, None);
        measured_at(one)
    };
    assert_eq!(refused("unpaired", ErrorCode::NotPaired), Some(1000));
    assert_eq!(refused("newer", ErrorCode::UnsupportedVersion), None);
    let file = many.two.desk.root().join(status_file("newer"));
    assert_eq!(fs::read_to_string(file).unwrap(), newer);
}

/// A person sees what works at once, and not only when the last one has given up.
#[test]
fn the_text_comes_for_each_computer_when_it_is_known() {
    let _together = together();
    let mut many = Many::new();
    let silent = local();
    many.add_at("abroad", silent.local_addr().unwrap());
    let started = Instant::now();
    let mut child = many.two.desk.command(&REFRESH_TEXT);
    let mut child = child.stdout(Stdio::piped()).spawn().unwrap();
    let lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let lines: Vec<_> = lines.map(|l| (l.unwrap(), started.elapsed())).collect();
    assert_eq!(child.wait().unwrap().code(), Some(1));
    let at = |start: &str| {
        lines
            .iter()
            .position(|(l, _)| l.starts_with(start))
            .unwrap()
    };
    let (desk, laptop, abroad) = (at("desk (this computer)"), at("laptop"), at("abroad"));
    assert!(desk < abroad && laptop < abroad, "{lines:#?}");
    for early in [desk, laptop] {
        let (text, when) = &lines[early + 4];
        assert!(text.starts_with("  measured ") && text.ends_with(" s ago"));
        assert!(
            *when + Duration::from_secs(1) < lines[abroad].1,
            "{lines:#?}"
        );
    }
    let cpu = &lines[abroad + 1].0;
    assert!(
        cpu.starts_with("  CPU     - ") && cpu.ends_with("·x"),
        "{cpu}"
    );
    let last = &lines[abroad + 4].0;
    let says = "  The last attempt, ";
    assert!(
        last.starts_with(says) && last.contains("within 4.5 s"),
        "{last}"
    );
    // Three blocks, and what the characters mean.
    assert_eq!(lines.len(), 16);
    assert!(lines[15].0.starts_with("Last 24 hours"));
}

/// As many as the configuration can have, with as few open files as a Mac gives.
#[test]
fn a_hundred_silent_computers_take_no_longer_than_one() {
    let _alone = CROWD.write().unwrap_or_else(PoisonError::into_inner);
    let mut many = Many::new();
    let silent = local();
    many.add_at("silent-00", silent.local_addr().unwrap());
    let one = many.targets.clone();
    let one = &one[one.find("[targets.silent-00]").unwrap()..];
    let known = fs::read(many.two.desk.root().join("paired/silent-00.json")).unwrap();
    let known = String::from_utf8(known).unwrap();
    for number in 1..98 {
        let name = format!("silent-{number:02}");
        many.targets += &one.replace("targets.silent-00", &format!("targets.{name}"));
        let paired = known.replace("silent-00", &name);
        many.write(&format!("paired/{name}.json"), paired.as_bytes());
    }
    many.configure();
    let mut command = std::process::Command::new("/bin/sh");
    let program = env!("CARGO_BIN_EXE_fleet");
    command.args(["-c", "ulimit -S -n 256; exec \"$0\" \"$@\"", program]);
    command.args(REFRESH).env_clear();
    let usual = many.two.desk.command(&[]);
    command.envs(usual.get_envs().filter_map(|(n, v)| Some((n, v?))));
    let started = Instant::now();
    let out = command.output().unwrap();
    let took = started.elapsed();
    let all: Overview = decode(&out.stdout).unwrap_or_else(|e| panic!("{e} {out:?}"));
    assert_eq!(all.computers.len(), 100);
    for one in &all.computers {
        let name = one.target.as_ref().unwrap().as_str();
        if name.starts_with("silent-") {
            // Less than for a few, because storing a hundred outcomes takes time.
            assert!(failure(one).contains("within 3.1 s"), "{one:?}");
        } else {
            assert!(one.is_measured(), "{one:?}");
        }
    }
    assert!(took < MOST, "{took:?}");
}

/// `--target` alone has the same limit, and tells the real one.
#[test]
fn one_silent_computer_is_given_up_in_time() {
    let _together = together();
    let mut many = Many::new();
    let silent = local();
    many.add_at("silent", silent.local_addr().unwrap());
    let started = Instant::now();
    let args = ["status", "--target", "silent", "--refresh", "--json"];
    let out = many.two.fleet(&many.two.desk, &args);
    assert!(started.elapsed() < MOST);
    assert_eq!(out.status.code(), Some(1));
    let status: Status = decode(&out.stdout).unwrap();
    let error = status.disk.reading.failure.unwrap().error.to_string();
    assert!(
        error.contains("silent gave no answer within 4.5 s"),
        "{error}"
    );
}

// Without a connection

const NOW: Millis = 1_790_000_000_000;
const HOUR: Millis = 3_600_000;

/// This computer and these others, none of which is paired.
fn with_others(names: &[&str]) -> World {
    let world = World::new();
    let others = names.iter().map(|name| {
        format!(
            "[targets.{name}]\nplatform = \"linux-x86_64\"\ntransport = \"ssh\"\n\
             ssh = \"{name}\"\nfleet = \"/opt/fleet\"\n\n"
        )
    });
    let more = others.collect::<String>() + "[profiles.work]";
    world.configure(&[("[profiles.work]", &more)]);
    world
}

fn attempt(at_ms: Millis, cpu: u16) -> Attempt {
    Attempt {
        at_ms,
        cpu: BasisPoints::try_from(cpu),
        memory: Usage::new(4 << 30, 16 << 30),
        disk: Usage::new(100 << 30, 400 << 30),
    }
}

fn no_answer(at_ms: Millis, message: &str) -> Attempt {
    let error = Error::new(ErrorCode::NotReachable, message);
    Attempt {
        at_ms,
        cpu: Err(error.clone()),
        memory: Err(error.clone()),
        disk: Err(error),
    }
}

/// Stores this attempt. `None` is this computer.
fn keep(world: &World, name: Option<&str>, attempt: Attempt) {
    let id: Option<TargetId> = name.map(|name| name.parse().unwrap());
    let now = attempt.at_ms;
    status::refresh(&world.store(), id.as_ref(), || attempt, || now).unwrap();
}

fn stored(world: &World) -> Overview {
    let desired = world.checked().desired.expect("no problems");
    overview::stored(&world.root(), &desired, || NOW).unwrap()
}

fn refreshed(world: &World, attempt: Attempt) -> Overview {
    let desired = world.checked().desired.expect("no problems");
    let (root, mut seen) = (world.root(), Vec::new());
    let see = |computer: &Computer| seen.push(computer.clone());
    let all = overview::refresh(&root, &desired, MOST, || attempt, || NOW, see).unwrap();
    // Whoever watches gets the same, in another order.
    seen.sort_by_key(|c| (!c.is_here, c.target.clone()));
    assert_eq!(seen, all.computers);
    all
}

/// Every case that a client has to tell apart, without a connection.
fn all_cases() -> World {
    let world = with_others(&[
        "broken", "clock", "damaged", "failed", "newer", "partly", "slept", "unknown",
    ]);
    keep(&world, None, attempt(NOW - 900, 1234));
    keep(&world, Some("slept"), attempt(NOW - 5 * HOUR, 500));
    // Old only because the last attempt failed.
    keep(&world, Some("failed"), attempt(NOW - 5000, 500));
    let says = "no connection with failed";
    keep(&world, Some("failed"), no_answer(NOW - 3000, says));
    keep(&world, Some("broken"), no_answer(NOW - 3000, says));
    keep(&world, Some("clock"), attempt(NOW + HOUR, 500));
    let partly = Attempt {
        disk: Err(Error::new(ErrorCode::Internal, "HOME is not set")),
        ..attempt(NOW - 1000, 500)
    };
    keep(&world, Some("partly"), partly);
    let store = world.store();
    store.replace(&status_file("damaged"), b"{").unwrap();
    let newer = String::from_utf8(old_values()).unwrap();
    let newer = newer.replace("\"major\":1", "\"major\":2");
    store
        .replace(&status_file("newer"), newer.as_bytes())
        .unwrap();
    world
}

#[test]
fn the_text_shows_what_is_old_and_why() {
    let world = all_cases();
    let out = world.fleet(&STORED[..2]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    // By now everything is from long ago, or from the future.
    let last = "Run 'fleet status --all --refresh' to measure now.\n";
    assert!(text.ends_with(last), "{text}");
    let block = |name: &str| {
        let start = text.find(&format!("\n{name}\n")).unwrap() + 1;
        let lines = text[start..].lines().skip(1);
        lines.take_while(|l| l.starts_with(' ')).collect::<Vec<_>>()
    };
    assert_eq!(block("unknown"), ["  not measured yet"]);
    assert!(block("damaged")[0].starts_with("  error: cannot use the stored"));
    assert_eq!((block("damaged").len(), block("newer").len()), (1, 1));
    let slept = block("slept");
    let start = format!("  CPU     5.0%{}OLD  ", " ".repeat(24));
    assert!(slept[0].starts_with(&start), "{slept:?}");
    assert!(slept[1].starts_with("  Memory  4.0 of 16.0 GiB (25.0%) "));
    assert!(slept[3].starts_with("  measured ") && slept[3].ends_with(" ago"));
    let failed = block("failed");
    assert_eq!(failed.len(), 4);
    let says = "failed: no connection with failed";
    assert!(failed[3].contains(" ago. The last attempt, ") && failed[3].ends_with(says));
    let broken = block("broken");
    assert!(broken[0].starts_with("  CPU     -  "));
    assert!(broken[3].starts_with("  The last attempt, ") && broken[3].ends_with(says));
    // One value has another story than the other two, so each tells its own.
    let partly = block("partly");
    assert_eq!(partly.len(), 6);
    assert!(partly[0].contains(" OLD ") && partly[1].starts_with("    measured "));
    assert!(partly[4].starts_with("  Disk    -  "));
    assert!(partly[5].ends_with("failed: HOME is not set"), "{partly:?}");
}

#[test]
fn a_clock_that_was_set_back_leaves_no_age() {
    let world = with_others(&[]);
    let later = fleet::measure::clock() + HOUR;
    keep(&world, None, attempt(later, 500));
    let text = stdout(&world.fleet(&STORED[..2]));
    assert!(
        text.contains(" OLD ") && text.contains("the clock was set back"),
        "{text}"
    );
    let out = world.fleet(&REFRESH);
    assert_eq!(out.status.code(), Some(0));
    let all: Overview = decode(&out.stdout).unwrap();
    assert!(!all.computers[0].cpu.is_old && all.computers[0].cpu.age_ms.is_some());
}

/// Who is who: the names, which one is here, and the code of the error.
fn who(all: &Overview) -> Vec<(Option<&str>, bool, Option<ErrorCode>)> {
    let one = |c: &'_ Computer| c.error.as_ref().map(|e| e.code);
    let all = all.computers.iter();
    all.map(|c| (c.target.as_ref().map(TargetId::as_str), c.is_here, one(c)))
        .collect()
}

#[test]
fn this_computer_is_always_there_and_only_once() {
    let wrong = Some(ErrorCode::WrongTarget);
    // The configuration says nothing about this computer.
    let world = World::new();
    let own = |name: &str| {
        let platform = platform();
        format!("[targets.{name}]\nplatform = \"{platform}\"\ntransport = \"local\"\n")
    };
    let text = |targets: &str| format!("schema = 1\nowner = \"alice\"\n{targets}");
    let write = |world: &World, targets: &str| {
        fs::write(world.path("fleet.toml"), text(targets)).unwrap();
    };
    write(&world, "");
    assert!(!world.root().exists());
    assert_eq!(who(&stored(&world)), [(None, true, None)]);
    assert!(!world.root().exists(), "it only reads");
    let all = refreshed(&world, attempt(NOW, 1));
    assert_eq!(who(&all), [(None, true, None)]);
    assert!(all.computers[0].is_measured());

    // Two could be this one, and nothing says which.
    write(&world, &(own("desk") + &own("tablet")));
    let both = [(Some("desk"), true, None), (Some("tablet"), false, wrong)];
    let all = stored(&world);
    assert_eq!(who(&all), both);
    let says = all.computers[1].error.as_ref().unwrap().to_string();
    assert!(says.contains("desk and tablet both"), "{says}");
    // The other one is never measured, and never shown with values of this one.
    keep(&world, Some("tablet"), attempt(NOW, 9));
    let all = refreshed(&world, attempt(NOW, 2));
    assert_eq!(who(&all), both);
    assert_eq!(all.computers[1].cpu.reading, Reading::NEVER);

    // From now on it is known.
    write(&world, &own("tablet"));
    world
        .store()
        .create("identity.json", &encode(&identity()).unwrap())
        .unwrap();
    let all = stored(&world);
    assert_eq!(
        who(&all),
        [(None, true, None), (Some("tablet"), false, wrong)]
    );
    write(&world, &(own("abacus") + &own("desk") + &own("tablet")));
    let three = [
        (Some("desk"), true, None),
        (Some("abacus"), false, wrong),
        (Some("tablet"), false, wrong),
    ];
    assert_eq!(who(&refreshed(&world, attempt(NOW, 3))), three);
    let out = world.fleet(&REFRESH);
    assert_eq!(out.status.code(), Some(1), "two were not measured");
}

#[test]
fn the_command_line_and_the_configuration_are_checked_first() {
    let world = with_others(&["laptop"]);
    for args in [
        &["status", "--all", "--all"][..],
        &["status", "--all", "--target", "laptop"],
        &["status", "--all", "laptop"],
    ] {
        assert_eq!(world.error(args), (ErrorCode::Usage, Some(2)));
    }
    let config = world.path("fleet.toml");
    let elsewhere = [
        "status",
        "--all",
        "--json",
        "--config",
        config.to_str().unwrap(),
    ];
    let out = world
        .command(&elsewhere)
        .env_remove("FLEET_CONFIG")
        .output()
        .unwrap();
    assert_eq!(decode::<Overview>(&out.stdout).unwrap().computers.len(), 2);
    assert!(!world.root().exists());

    fs::write(&config, "schema = 1\n").unwrap();
    for args in [&STORED[..], &REFRESH] {
        let out = world.fleet(args);
        assert_eq!(out.status.code(), Some(3));
        let report: fleet::config::Report = decode(&out.stdout).unwrap();
        assert!(report.problem_count > 0);
    }
    assert!(!world.root().exists(), "nothing was measured");

    // This is not about one of the computers.
    let world = with_others(&["laptop"]);
    drop(world.store());
    chmod(&world.root(), 0o755);
    assert_eq!(
        world.error(&STORED[..2]),
        (ErrorCode::UnsafeStorage, Some(5))
    );
}

/// All that the configuration can have and this one, each with the longest errors
/// that there can be.
#[test]
fn a_hundred_computers_in_trouble_fit_in_one_document() {
    let names: Vec<_> = (0..100).map(|number| format!("target-{number}")).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let world = with_others(&names);
    let config = world.path("fleet.toml");
    let text = fs::read_to_string(&config).unwrap();
    let (start, rest) = text.split_once("[targets.desk]").unwrap();
    let others = &rest[rest.find("[targets.").unwrap()..];
    let others = &others[others.find("[targets.target-0]").unwrap()..];
    fs::write(&config, format!("{start}{others}")).unwrap();
    // These make the folders. The rest is written here, which is much faster.
    keep(&world, None, attempt(NOW, 7));
    keep(&world, Some(names[0]), attempt(NOW, 7));
    // No character takes more bytes in a document than the one of four.
    for (long, is_whole) in [("x", true), ("\"", true), ("\u{1d11e}", false)] {
        let text = long.repeat(990);
        let mut known = Observation::NEVER;
        known.record(attempt(NOW - HOUR, 7), NOW);
        known.record(no_answer(NOW - 10, &text), NOW);
        let known = encode(&known).unwrap();
        let files = names.iter().map(|name| status_file(name));
        for file in files.chain(["status/this-computer.json".to_owned()]) {
            fs::write(world.root().join(file), &known).unwrap();
        }
        let all = stored(&world);
        let bytes = encode(&all).unwrap();
        assert!(bytes.len() <= MAX_MESSAGE_BYTES);
        assert_eq!(decode::<Overview>(&bytes).unwrap(), all);
        assert_eq!(all.computers.len(), 101);
        for one in &all.computers {
            let says = failure(one);
            assert_eq!(says == text, is_whole, "{says}");
            assert!(is_whole || says.ends_with("…") && says.chars().count() == 300);
            assert_eq!(measured_at(one), Some(NOW - HOUR));
        }
    }
}
