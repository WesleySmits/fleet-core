//! All computers of the owner at once, some of which are in trouble, over the real
//! `ssh`.

#[allow(dead_code)]
#[path = "support/many.rs"]
mod many;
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
use fleet::status::{self, FromThere, Status};
use fleet::version::platform;
use many::*;
use route::*;
use world::*;

#[test]
fn other_process() {
    perform();
}

const STORED: [&str; 3] = ["status", "--all", "--json"];
const REFRESH: [&str; 4] = ["status", "--all", "--refresh", "--json"];
const REFRESH_TEXT: [&str; 3] = ["status", "--all", "--refresh"];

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
    for name in [
        "silent", "deaf", "refused", "halfway", "unpaired", "moved", "newer",
    ] {
        many.write(&status_file(name), &old_values());
    }
    many.add("unpaired", "desk");
    many.two
        .desk
        .store()
        .remove("paired/unpaired.json")
        .unwrap();
    // The pairing is with another one than the configuration has now.
    many.add_with("moved", "desk", "fleet");
    let laptop = encode(&many.two.paired().unwrap()).unwrap();
    many.write("paired/moved.json", &laptop);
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
        "damaged", "deaf", "halfway", "laptop", "moved", "newer", "refused", "silent", "unpaired",
    ];
    assert_eq!(names, [&["desk"][..], &others].concat());
    for name in ["desk", "laptop"] {
        let one = named(&all, name);
        assert!(one.is_measured() && one.cpu.is_current, "{one:?}");
        assert!(measured_at(one).unwrap() >= before);
        assert_eq!(one.is_here, name == "desk");
    }
    // Storing the outcomes of this many takes a little of the time.
    let late = "within 4.3 s";
    for (name, says) in [
        ("silent", late),
        ("deaf", late),
        ("halfway", late),
        ("refused", "Connection refused"),
    ] {
        let one = named(&all, name);
        assert!(failure(one).contains(says), "{one:?}");
        assert_eq!(measured_at(one), Some(1000));
        assert!(!one.cpu.is_current && !one.memory.is_current && !one.disk.is_current);
    }
    let damaged = named(&all, "damaged");
    assert!(failure(damaged).contains(late));
    let lost = damaged.lost.as_ref().unwrap();
    assert_eq!(lost.code, ErrorCode::InvalidMessage);
    let refused = |name, code| {
        let one = named(&all, name);
        assert_eq!(one.error.as_ref().unwrap().code, code, "{one:?}");
        assert_eq!(one.cpu.reading.failure, None);
        assert!(!one.is_local, "it has to be paired again");
        measured_at(one)
    };
    assert_eq!(refused("unpaired", ErrorCode::NotPaired), Some(1000));
    assert_eq!(refused("moved", ErrorCode::WrongTarget), Some(1000));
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
fn a_hundred_silent_computers_do_not_wait_for_each_other() {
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
            assert!(failure(one).contains("within 2.1 s"), "{one:?}");
        } else {
            assert!(one.is_measured(), "{one:?}");
        }
    }
    // One after the other would take five minutes. How fast it really is depends on
    // what else this computer does, and `benches/limits.rs` watches the limit.
    assert!(took < Duration::from_secs(30), "{took:?}");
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
        "broken", "clock", "damaged", "failed", "newer", "no-day", "partly", "slept", "unknown",
    ]);
    // Nothing says which of the two is this one, so it is the first.
    let config = world.path("fleet.toml");
    let text = fs::read_to_string(&config).unwrap();
    let other = format!(
        "[targets.tablet]\nplatform = \"{}\"\ntransport = \"local\"\n\n[profiles.work]",
        platform()
    );
    fs::write(&config, text.replace("[profiles.work]", &other)).unwrap();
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
    // Only its history is damaged.
    keep(&world, Some("no-day"), attempt(NOW - 1000, 500));
    store.replace("history/targets/no-day.json", b"{").unwrap();
    let newer = String::from_utf8(old_values()).unwrap();
    let newer = newer.replace("\"major\":1", "\"major\":2");
    store
        .replace(&status_file("newer"), newer.as_bytes())
        .unwrap();
    world
}

/// Compares with a document in `tests/client`. Clients read these fields, so a
/// change of one that is there needs another major version. Texts are for people
/// and may change, so they are left out.
fn is_promised(name: &str, document: &[u8]) {
    fn without_texts(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                for (name, value) in fields {
                    match name.as_str() {
                        "message" => *value = "for people".into(),
                        _ => without_texts(value),
                    }
                }
            }
            serde_json::Value::Array(all) => all.iter_mut().for_each(without_texts),
            _ => {}
        }
    }
    let path = format!("{}/tests/client/{name}.json", env!("CARGO_MANIFEST_DIR"));
    let mut now = serde_json::from_slice(document).unwrap();
    without_texts(&mut now);
    let promised = fs::read(&path).unwrap_or_default();
    let promised: serde_json::Value = serde_json::from_slice(&promised).unwrap_or_default();
    let shown = serde_json::to_string_pretty(&now).unwrap();
    assert!(
        now == promised,
        "{path} promises something else than:\n{shown}"
    );
}

#[test]
fn clients_can_rely_on_these_documents() {
    let world = all_cases();
    is_promised("overview-stored", &encode(&stored(&world)).unwrap());
    let failed = "failed".parse().unwrap();
    let one = status::stored(&world.store(), Some(&failed), || NOW).unwrap();
    is_promised("status", &encode(&one).unwrap());

    let id = "average".parse().unwrap();
    for (ago, value) in [(20 * 60_000, 9000), (90_000, 500), (0, 1500)] {
        let one = attempt(NOW - ago, value);
        status::refresh(&world.store(), Some(&id), || one, || NOW).unwrap();
    }
    keep(&world, Some("average"), no_answer(NOW, "it is off"));
    let mut one = status::detailed(&world.store(), Some(&id), || NOW).unwrap();
    assert_eq!(one.from_there, None);
    one.from_there = Some(FromThere {
        read_ms: Some(NOW - 60_000),
        since_ms: Some(NOW - 5 * HOUR),
        error: Some(Error::new(ErrorCode::NotReachable, "it is off")),
        failures: vec![Failed {
            first_ms: NOW - 5 * HOUR,
            last_ms: NOW - 5 * HOUR,
            cpu: true,
            memory: false,
            disk: false,
            error: Error::new(ErrorCode::Internal, "the sensor is broken"),
        }],
    });
    one.slept = vec![Slept {
        from_ms: NOW - 4 * HOUR,
        until_ms: NOW - HOUR,
        slept_ms: 2 * HOUR,
    }];
    is_promised("status-history", &encode(&one).unwrap());

    // None of the others is paired, and all that was known here is damaged.
    let world = with_others(&["laptop"]);
    keep(&world, Some("laptop"), attempt(NOW - 5 * HOUR, 500));
    for folder in ["status", "history"] {
        let file = format!("{folder}/this-computer.json");
        world.store().replace(&file, b"{").unwrap();
    }
    let all = refreshed(&world, attempt(NOW - 100, 1234));
    is_promised("overview-refreshed", &encode(&all).unwrap());

    fs::remove_file(world.path("fleet.toml")).unwrap();
    let out = world.fleet(&STORED);
    assert_eq!(out.status.code(), Some(3));
    let folder = world.path("").display().to_string();
    let text = stdout(&out).replace(&folder, "/Users/example/");
    is_promised("no-configuration", text.as_bytes());

    let out = world.fleet(&["status", "--all", "--target", "x", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    is_promised("error", &out.stdout);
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
    let start = format!("  CPU     5.0%{}OLD  ", " ".repeat(30));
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
    assert!(all.computers[0].cpu.is_current && all.computers[0].cpu.age_ms.is_some());
}

/// Who is who: the names, which one is here, and the code of the error.
fn who(all: &Overview) -> Vec<(Option<&str>, bool, Option<ErrorCode>)> {
    let one = |c: &'_ Computer| c.error.as_ref().map(|e| e.code);
    let all = all.computers.iter();
    // The tests that ask this have only local targets.
    all.inspect(|c| assert_eq!(c.is_local, c.target.is_some()))
        .map(|c| (c.target.as_ref().map(TargetId::as_str), c.is_here, one(c)))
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

/// A client asks once more after an error like these, and then a person has to look.
#[test]
fn what_no_refresh_repairs_stays_an_error() {
    let world = with_others(&[]);
    keep(&world, None, attempt(NOW, 1));
    let file = world.root().join("status/this-computer.json");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    let unsafe_storage = [(Some("desk"), true, Some(ErrorCode::UnsafeStorage))];
    for all in [
        stored(&world),
        refreshed(&world, attempt(NOW, 2)),
        stored(&world),
    ] {
        assert_eq!(who(&all), unsafe_storage);
        let says = all.computers[0].error.as_ref().unwrap().to_string();
        assert!(says.contains("status/this-computer.json"), "{says}");
        assert!(!all.computers[0].cpu.is_current);
    }

    // Nobody can tell now whether `desk` is this one.
    fs::remove_dir(&file).unwrap();
    let identity = world.root().join("identity.json");
    world.store().replace("identity.json", b"{").unwrap();
    let apart = [
        (None, true, None),
        (Some("desk"), false, Some(ErrorCode::InvalidMessage)),
    ];
    for all in [
        stored(&world),
        refreshed(&world, attempt(NOW, 2)),
        stored(&world),
    ] {
        assert_eq!(who(&all), apart);
        let says = all.computers[1].error.as_ref().unwrap().to_string();
        assert!(says.contains("identity.json"), "{says}");
    }
    assert_eq!(fs::read(identity).unwrap(), b"{");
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
