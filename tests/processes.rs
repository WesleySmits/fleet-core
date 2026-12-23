//! `fleet processes`, here and on another computer.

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

use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Output};

use fleet::contract::{decode, encode};
use fleet::error::ErrorCode;
use fleet::measure::clock;
use fleet::model::SourceState;
use fleet::processes::{List, Process, Processes};
use route::{Two, perform};
use world::*;

#[test]
fn other_process() {
    perform();
}

fn list(out: &Output) -> List {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let seen: Processes = decode(&out.stdout).unwrap();
    assert!(clock() - seen.now_ms < 60_000);
    // A container of the tests can hide some.
    assert_ne!(seen.processes.state(), SourceState::Failed);
    seen.processes.data().unwrap().clone()
}

fn find(list: &List, pid: u32) -> Option<&Process> {
    list.processes.iter().find(|process| process.pid == pid)
}

/// A process that ends with the test.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn it_shows_a_process_and_never_its_arguments() {
    let mut program = Command::new("/bin/sh");
    program
        .arg0("password-in-name")
        .args(["-c", "while :; do :; done", "password-in-argument"])
        .env("SECRET", "password-in-environment");
    let began = clock();
    let running = Running(program.spawn().unwrap());
    let pid = running.0.id();
    std::thread::sleep(std::time::Duration::from_millis(1500));

    let world = World::new();
    let before = snapshot(&world.path(""));
    let out = world.fleet(&["processes", "--json"]);
    let found = list(&out);
    let process = find(&found, pid).unwrap();
    assert_eq!(process.parent, std::process::id());
    assert_eq!(process.uid, rustix::process::getuid().as_raw());
    assert!(process.cpu_permille.unwrap() > 100, "{process:?}");
    assert!(process.memory_bytes > 100_000, "{process:?}");
    let started = process.started_at_ms.unwrap();
    assert!(started.abs_diff(began) < 5_000, "{started} {began}");
    assert!(
        ["sh", "bash", "dash"].contains(&&*process.name),
        "{process:?}"
    );

    let all = stdout(&world.fleet(&["processes", "--all"]));
    assert!(all.contains(&format!("{pid}  ")), "{all}");
    let text = stdout(&world.fleet(&["processes", "--by", "memory"]));
    assert!(text.lines().count() <= 24, "{text}");
    for shown in [&String::from_utf8(out.stdout).unwrap(), &all, &text] {
        for secret in ["in-name", "in-argument", "in-environment"] {
            assert!(!shown.contains(&format!("password-{secret}")), "{secret}");
        }
    }
    assert_eq!(snapshot(&world.path("")), before);

    drop(running);
    assert_eq!(
        find(&list(&world.fleet(&["processes", "--json"])), pid),
        None
    );
}

#[test]
fn a_process_with_a_strange_name_hides_no_other_one() {
    let world = World::new();
    let program = world.path("two\nlines");
    // Another program copies it. A test beside this one that starts a program could hold a
    // copy of our own open for writing, and Linux starts no program that is being written.
    let copied = Command::new("cp").arg("/bin/sleep").arg(&program).status();
    assert!(copied.unwrap().success());
    let running = Running(Command::new(&program).arg("60").spawn().unwrap());
    let list = list(&world.fleet(&["processes", "--json"]));
    assert!(find(&list, running.0.id()).is_some());
    assert!(find(&list, std::process::id()).is_some());
}

#[test]
fn it_only_sorts_by_what_it_knows() {
    let world = World::new();
    for args in [
        &["processes", "--by", "name"][..],
        &["processes", "--by", "cpu", "--by", "memory"],
        &["processes", "sh"],
    ] {
        assert_eq!(world.error(args).0, ErrorCode::Usage, "{args:?}");
    }
}

/// Both computers of this test are the same one, so it shows this test too.
#[test]
fn another_computer_shows_its_own_processes() {
    let two = Two::new();
    two.pair();
    let there = ["processes", "--target", "laptop", "--json"];
    let found = list(&two.fleet(&two.desk, &there));
    assert!(find(&found, std::process::id()).is_some());
    let text = stdout(&two.fleet(&two.desk, &there[..3]));
    assert!(text.starts_with("Target: laptop\n    PID"), "{text}");
}

/// Each field that a client can count on is there, and no other one.
#[test]
fn clients_can_rely_on_this_document() {
    let promised = include_bytes!("client/processes.json");
    let processes: Processes = decode(promised).unwrap();
    let [now, promised] = [&encode(&processes).unwrap()[..], promised]
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap());
    assert_eq!(now, promised);
}
