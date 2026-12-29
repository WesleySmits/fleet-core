//! `fleet computer`: what this computer is, and what another one says it is.
//! Also what holds for every question that is asked the same way.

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
use std::time::{Duration, Instant};

use fleet::computer::Computer;
use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::failure::Failure;
use fleet::look::{PACE, Progress, Question, Seen};
use fleet::measure::clock;
use fleet::model::SourceState;
use fleet::pair;
use fleet::worker::{Client, Reply, Request, serve, telling};
use route::{Two, id, perform, with_worker};
use talk::*;
use world::*;

const THERE: [&str; 4] = ["computer", "--target", "laptop", "--json"];

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

/// Everything that does not differ from one moment to the next.
fn facts(bytes: &[u8]) -> Computer {
    let mut computer: Computer = decode(bytes).unwrap();
    assert!(clock() - computer.now_ms < 60_000);
    for at in [computer.system.read_at_ms(), computer.hardware.read_at_ms()] {
        assert!(at <= computer.now_ms);
    }
    let (system, hardware) = (computer.system.data(), computer.hardware.data());
    computer = Computer {
        now_ms: 0,
        system: fleet::model::Source::new(0, system.unwrap().clone(), Default::default()),
        hardware: fleet::model::Source::new(0, hardware.unwrap().clone(), Default::default()),
    };
    computer
}

#[test]
fn it_says_what_this_computer_is_and_stores_nothing() {
    let world = World::new();
    let before = snapshot(&world.path(""));
    let (text, json) = world.both(&["computer"]);
    assert_eq!(json.status.code(), Some(0), "{json:?}");
    let computer: Computer = decode(&json.stdout).unwrap();
    assert_eq!(computer.system.state(), SourceState::Complete);
    // A virtual Linux computer often does not say its model.
    if cfg!(target_os = "macos") {
        assert_eq!(computer.hardware.state(), SourceState::Complete, "{text}");
    }
    #[cfg(target_os = "macos")]
    {
        let version = route::run("/usr/bin/sw_vers", &["-productVersion"]);
        let version = String::from_utf8(version).unwrap();
        let name = computer.system.data().unwrap().name.clone().unwrap();
        assert_eq!(name, format!("macOS {}", version.trim()));
    }
    let hardware = computer.hardware.data().unwrap();
    assert!(hardware.memory_bytes.unwrap() >= 1 << 29);
    assert!(hardware.logical_cores.unwrap() >= 1);
    assert!(computer.system.data().unwrap().started_at_ms.unwrap() <= computer.now_ms);
    for name in ["Computer ", "System ", "Started ", "Cores ", "Memory "] {
        assert!(text.contains(name), "{name}: {text}");
    }
    assert_eq!(snapshot(&world.path("")), before);
}

#[test]
fn a_target_has_to_be_in_the_configuration() {
    let world = World::new();
    world.install("other");
    let code = |args: &[&str]| {
        let out = world.fleet(&[args, &["--json"]].concat());
        assert!(!out.status.success());
        decode::<Failure>(&out.stdout).unwrap().error.code
    };
    assert_eq!(code(&["computer", "--config", "/x"]), ErrorCode::Usage);
    assert_eq!(code(&["computer", "laptop"]), ErrorCode::Usage);
    assert_eq!(
        code(&["computer", "--target", "laptop"]),
        ErrorCode::InvalidValue
    );
    let (text, _) = world.both(&["computer", "--target", "desk"]);
    assert!(text.starts_with("Target: desk\nComputer "), "{text}");
}

#[test]
fn another_computer_answers_the_same_over_ssh_and_neither_stores_it() {
    let two = Two::new();
    let out = two.fleet(&two.desk, &THERE);
    assert!(!out.status.success(), "{out:?}");
    two.pair();
    let before = (two.desk.state(), two.laptop.state());

    let out = two.fleet(&two.desk, &THERE);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let here = two.laptop.fleet(&["computer", "--json"]);
    assert_eq!(facts(&out.stdout), facts(&here.stdout));
    let text = stdout(&two.fleet(&two.desk, &THERE[..3]));
    assert!(text.starts_with("Target: laptop\nComputer "), "{text}");
    assert_eq!((two.desk.state(), two.laptop.state()), before);

    // No answer is not an empty answer.
    fs::rename(two.ssh("proxy"), two.ssh("away")).unwrap();
    let out = two.fleet(&two.desk, &THERE);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let Failure { error, .. } = decode(&out.stdout).unwrap();
    assert_eq!(error.code, ErrorCode::NotReachable);
}

fn looking() -> Vec<u8> {
    request(&Request::Look {
        question: Question::Computer,
    })
}

#[test]
fn only_a_paired_controller_may_look() {
    let world = World::new();
    let known = paired(&world);
    let never = || panic!("nobody asked");
    let refused = |reply: &Reply| match reply {
        Reply::Error(e) => assert_eq!(e.code, ErrorCode::NotPaired),
        other => panic!("{other:?}"),
    };

    let mut output = Vec::new();
    let input = [hello(), looking()].concat();
    serve(&input[..], &mut output, &here(&world.root()), never).unwrap();
    refused(&answers(&output)[1]);

    let asked = looking();
    let (input, output, given) = scripted(&known, &asked[..]);
    serve(input, output, &here(&world.root()), never).unwrap();
    assert!(matches!(&answers(&given.take())[2], Reply::Seen(_)));

    pair::revoke(&world.root()).unwrap();
    let mut child = worker(&world).spawn().unwrap();
    let (output, input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let result = Client::open(output, input, &known);
    assert_eq!(result.err().unwrap().code, ErrorCode::NotPaired);
    child.wait().unwrap();
}

/// What the other side says about how far it is reaches the one that asks, and
/// is no answer.
#[test]
fn progress_comes_before_the_answer() {
    let world = World::new();
    let known = paired(&world);
    let seen = Seen::Computer(facts(&world.fleet(&["computer", "--json"]).stdout));
    let progress = |items| Progress {
        items,
        bytes: 0,
        at: Some("a\n\u{1b}[2J".into()),
    };
    let told = [
        Reply::Progress(progress(1)),
        Reply::Progress(progress(2)),
        Reply::Seen(Box::new(seen.clone())),
    ];
    let mut child = worker(&world).spawn().unwrap();
    let (output, mut input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let later: Vec<u8> = told.iter().flat_map(reply).collect();
    let greeted = GreetedBy {
        worker: output,
        frames: 2,
        now: Default::default(),
        later: &later,
    };
    let (mut client, _) = Client::open(greeted, &mut input, &known).unwrap();
    let mut heard = Vec::new();
    let answer = client.look(&Question::Computer, |p| heard.push(p.items));
    assert_eq!(answer.unwrap(), seen);
    assert_eq!(heard, [1, 2]);
    // Then there is nothing any more.
    let error = client.look(&Question::Computer, |_| {}).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidMessage);
    drop(client);
    drop(input);
    child.wait().unwrap();
}

/// The first answers of a real worker, and then these bytes.
struct GreetedBy<'a, R> {
    worker: R,
    frames: usize,
    now: std::io::Cursor<Vec<u8>>,
    later: &'a [u8],
}

impl<R: std::io::Read> std::io::Read for GreetedBy<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.now.read(buffer)?;
        if count > 0 {
            return Ok(count);
        }
        if self.frames == 0 {
            return self.later.read(buffer);
        }
        self.frames -= 1;
        self.now = std::io::Cursor::new(next(&mut self.worker));
        self.now.read(buffer)
    }
}

/// One that says nothing any more, and one that never stops saying how far it is
/// with a question that is not slow.
#[test]
fn a_computer_that_gives_no_answer_is_given_up() {
    let two = Two::new();
    two.pair();
    for job in ["2", "endless"] {
        with_worker(&two, job);
        let desired = two.desired();
        let started = Instant::now();
        let answer = fleet::remote::look(
            &two.desk.root(),
            &desired,
            &id(),
            &Question::Computer,
            Duration::from_millis(600),
            |_| {},
        );
        assert_eq!(answer.unwrap_err().code, ErrorCode::NotReachable, "{job}");
        assert!(started.elapsed() < Duration::from_secs(15), "{job}");
        two.is_quiet();
    }
}

#[test]
fn a_person_sees_how_far_it_is_and_then_only_the_answer() {
    let two = Two::new();
    two.pair();
    with_worker(&two, "chatty");
    let done = two.typed(&two.desk, &THERE[..3], "");
    let text = String::from_utf8(done.stdout).unwrap();
    assert!(text.starts_with("Target: laptop\nComputer "), "{text}");
    let lines: Vec<_> = done.screen.split("\r\u{1b}[K").collect();
    assert!(lines.len() >= 4, "{:?}", done.screen);
    assert_eq!((lines[0], *lines.last().unwrap()), ("", ""));
    for line in &lines[1..lines.len() - 1] {
        assert!(line.starts_with("7 items, 3.0 GiB  …本日本"), "{line}");
        assert!(
            line.chars()
                .map(|c| 1 + usize::from(!c.is_ascii()))
                .sum::<usize>()
                < 80
        );
        assert!(!line.contains(['\n', '\u{1b}']), "{line:?}");
    }
    // Not for a program.
    let out = two.fleet(&two.desk, &THERE);
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
}

#[test]
fn a_reader_stops_as_soon_as_nobody_listens_or_may() {
    let world = World::new();
    let known = paired(&world);
    let (root, pairing) = (world.root(), &known.enrolment.pairing);
    let mut told = Vec::new();
    {
        let mut tell = telling(&root, pairing, &mut told);
        tell(Progress::default()).unwrap();
        // Too soon to say it again.
        tell(Progress::default()).unwrap();
        std::thread::sleep(PACE);
        pair::revoke(&root).unwrap();
        let error = tell(Progress::default()).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotPaired);
    }
    assert_eq!(answers(&told), [Reply::Progress(Progress::default())]);

    let known = paired(&world);
    let (reader, mut gone) = std::io::pipe().unwrap();
    drop(reader);
    let mut tell = telling(&root, &known.enrolment.pairing, &mut gone);
    assert!(tell(Progress::default()).is_err());
}

/// The names of the fields that a client can count on.
#[test]
fn clients_can_rely_on_this_document() {
    fn names(value: &serde_json::Value) -> serde_json::Value {
        let fields = |fields: &serde_json::Map<_, _>| {
            let names = fields
                .iter()
                .map(|(name, value)| (name.clone(), names(value)));
            names.collect()
        };
        match value {
            serde_json::Value::Object(all) => serde_json::Value::Object(fields(all)),
            _ => serde_json::Value::Null,
        }
    }
    let promised = include_bytes!("client/computer.json");
    decode::<Computer>(promised).unwrap();
    let out = World::new().fleet(&["computer", "--json"]);
    let [now, promised] =
        [&out.stdout[..], promised].map(|bytes| names(&serde_json::from_slice(bytes).unwrap()));
    assert_eq!(now, promised);
}
