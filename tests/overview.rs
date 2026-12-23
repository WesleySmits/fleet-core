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
use std::time::{Duration, Instant};

use fleet::contract::{decode, encode};
use fleet::error::ErrorCode;
use fleet::model::*;
use fleet::overview::{Computer, Overview};
use fleet::remote;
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

#[test]
fn trouble_with_one_computer_never_holds_up_the_others() {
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
    for (name, says) in [
        ("silent", "within 4.5 s"),
        ("deaf", "within 4.5 s"),
        ("halfway", "within 4.5 s"),
        ("refused", "Connection refused"),
    ] {
        let one = named(&all, name);
        assert!(failure(one).contains(says), "{one:?}");
        assert_eq!(measured_at(one), Some(1000));
        assert!(one.cpu.is_old && one.memory.is_old && one.disk.is_old);
    }
    let damaged = named(&all, "damaged");
    assert!(failure(damaged).contains("within 4.5 s"));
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
    assert_eq!(lines[abroad + 1].0, "  CPU     -");
    let last = &lines[abroad + 4].0;
    let says = "  The last attempt, ";
    assert!(
        last.starts_with(says) && last.contains("within 4.5 s"),
        "{last}"
    );
    assert_eq!(lines.len(), 15);
}
