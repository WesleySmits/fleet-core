//! `fleet services`: what works in the background, and stopping containers, on this
//! computer and on another one. A script
//! stands for `docker`. It gives the same answers for a folder with one file for each
//! container. One test uses the real one, if that is there.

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
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use fleet::contract::{decode, encode};
use fleet::error::ErrorCode;
use fleet::failure::{Action, Began, Failure};
use fleet::measure::clock;
use fleet::model::*;
use fleet::operations::{Operations, State};
use fleet::services::{ContainerState, Containers, Services};
use fleet::worker::{Reply, Request};
use route::{Two, perform};
use talk::*;
use terminal::*;
use world::*;

#[test]
fn other_process() {
    perform();
}

/// Answers like Docker 29. `fail` makes one action go wrong, `later` runs before one.
const DOCKER: &str = r#"#!/bin/sh
state=$HOME/docker
echo "$*" >>"$state/calls"
[ "$1" = context ] && { printf '"%s"\n' "${DOCKER_HOST:-$(cat "$state/endpoint")}"; exit 0; }
[ "$1 $2" = "--host $(cat "$state/endpoint")" ] || exit 9
[ "$DOCKER_CONFIG" = /var/empty ] || exit 9
shift 2
[ -e "$state/later-$1" ] && . "$state/later-$1"
[ -e "$state/fail-$1" ] && { echo "$1 went wrong" >&2; exit 1; }
case $1 in
info) printf '"%s"\n' "$(cat "$state/engine")"
    [ -s "$state/engine" ] || { echo "failed to connect" >&2; exit 1; } ;;
ps) cd "$state/all" && for id in *; do
        case "$*" in *"id=$id" | *--quiet) [ -e "$id" ] && echo "$id" ;; esac
    done ;;
inspect) shift 5; cd "$state/all"; cat "$@" || exit 1 ;;
stop) id=$4; file=$state/all/$id
    [ -e "$state/sleep" ] && sleep "$(cat "$state/sleep")"
    if grep -q ',true,true,' "$file"; then rm "$file"; else
        sed 's/,true,\(false,"[a-z-]*",[a-z0-9]*\]\)/,false,\1/' "$file" >"$file.new" &&
            mv "$file.new" "$file"
    fi ;;
esac
exit 0
"#;

/// The Docker of this computer.
struct Docker(PathBuf);

fn id(first: &str) -> String {
    first.repeat(64 / first.len())
}

impl Docker {
    fn new(world: &World) -> Self {
        let home = world.path("private");
        let bin = home.join(".docker/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("docker"), DOCKER).unwrap();
        chmod(&bin.join("docker"), 0o755);
        let docker = Self(home.join("docker"));
        fs::create_dir_all(docker.0.join("all")).unwrap();
        docker.set("endpoint", "unix:///run/docker.sock");
        docker.set("engine", "engine-1");
        docker.add("ab", "web", "true,false,\"no\",null");
        docker.add("cd", "db", "true,false,\"always\",90");
        docker.add("ef", "temporary", "true,true,\"no\",null");
        docker.add("01", "old", "false,false,\"no\",null");
        docker
    }

    fn set(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text).unwrap();
    }

    fn add(&self, first: &str, name: &str, how: &str) {
        let id = id(first);
        let status = if how.starts_with("true") {
            "running"
        } else {
            "exited"
        };
        let ports = r#"{"80/tcp":[{"HostIp":"127.0.0.1","HostPort":"8080"}],"90/tcp":null}"#;
        let line =
            format!("[\"{id}\",\"/{name}\",\"example/{name}:1\",\"{status}\",{ports},{how}]\n");
        self.set(&format!("all/{id}"), &line);
    }

    /// The ones that run, by name.
    fn running(&self) -> Vec<String> {
        let files = fs::read_dir(self.0.join("all")).unwrap();
        let lines = files.map(|file| fs::read_to_string(file.unwrap().path()).unwrap());
        let lines = lines.filter(|line| line.contains("},true"));
        let mut names: Vec<_> = lines
            .map(|line| line.split('"').nth(3).unwrap()[1..].to_owned())
            .collect();
        names.sort();
        names
    }

    fn stops(&self) -> usize {
        let calls = fs::read_to_string(self.0.join("calls")).unwrap_or_default();
        calls.lines().filter(|line| line.contains(" stop ")).count()
    }
}

const ALL: [&str; 3] = ["db", "temporary", "web"];

fn stop<'a>(more: &[&'a str]) -> Vec<&'a str> {
    [&["services", "stop"], more].concat()
}

fn report(out: &Output) -> OperationReport {
    let report: OperationReport = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    report.check(&report.operation).unwrap();
    report
}

fn error(out: &Output) -> ErrorCode {
    decode::<Failure>(&out.stdout).unwrap().error.code
}

#[test]
fn it_stops_exactly_what_was_named() {
    let world = World::new();
    let docker = Docker::new(&world);
    let out = world.fleet(&stop(&["web", "old", "web", "--json"]));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let done = report(&out);
    assert_eq!(done.outcome, Outcome::Done);
    let states: Vec<_> = done.course.unwrap().steps.iter().map(|s| s.state).collect();
    assert_eq!(states, [StepState::Done, StepState::Already]);
    assert_eq!(
        (docker.running(), docker.stops()),
        (vec!["db".into(), "temporary".into()], 1)
    );

    let run = done.operation.run.as_str();
    for command in ["inspect", "reconcile"] {
        let text = stdout(&world.fleet(&[command, &run[..8]]));
        assert!(text.contains("Stop the container \"web\": done"), "{text}");
        assert!(text.contains("docker start abababababab"), "{text}");
    }
    // The commands for skills know nothing about it.
    for command in ["apply", "rollback"] {
        assert_eq!(world.error(&[command, run]).0, ErrorCode::UnknownRun);
    }
    // By its ID, and with its own patience.
    let text = stdout(&world.fleet(&stop(&[&id("cd")[..12]])));
    assert!(text.contains("done, and read back"), "{text}");
    let calls = fs::read_to_string(docker.0.join("calls")).unwrap();
    assert!(
        calls.contains(&format!("stop -t 90 {}", id("cd"))),
        "{calls}"
    );
}

/// Its journal says that it began, so no command may say that nobody knows it.
#[test]
fn an_operation_without_its_plan_is_damaged_and_not_unknown() {
    let world = World::new();
    let _docker = Docker::new(&world);
    let run = report(&world.fleet(&stop(&["web", "--json"])))
        .operation
        .run;
    let plan = format!("operations/plans/{run}.json");
    fs::remove_file(world.root().join(plan)).unwrap();
    for command in ["inspect", "reconcile"] {
        let (code, _) = world.error(&[command, run.as_str()]);
        assert_eq!(code, ErrorCode::DamagedPlan, "{command}");
    }
}

#[test]
fn review_never_stops_a_container_and_binds_the_answer() {
    let world = World::new();
    let docker = Docker::new(&world);
    let out = world.fleet(&stop(&["web", "--review", "--json"]));
    assert!(out.status.success(), "{out:?}");
    let review: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(review["schema"], "fleet.operation-review");
    let data = &review["data"];
    assert!(data["question"].as_str().unwrap().contains("web"));
    let code = data["approval_code"].as_str().unwrap();
    for args in [
        vec!["web", "--review", "--yes", code, "--json"],
        vec!["web", "--yes", code, "--review", "--json"],
        vec!["web", "--review"],
        vec!["db", "--yes", code, "--json"],
    ] {
        assert!(!world.fleet(&stop(&args)).status.success());
    }
    assert_eq!(docker.stops(), 0);
    let done = world.fleet(&stop(&["web", "--yes", code, "--json"]));
    assert_eq!(report(&done).outcome, Outcome::Done);
    assert_eq!(docker.stops(), 1);
}

/// The other computer has the last word.
#[test]
fn a_review_of_another_computer_is_for_what_is_there() {
    let two = Two::new();
    two.pair();
    let docker = Docker::new(&two.laptop);
    let ask = |names: &[&str], more: &[&str]| {
        let args = [names, &["--target", "laptop", "--json"], more].concat();
        two.fleet(&two.desk, &stop(&args))
    };
    let read = |out: &Output| serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap();
    let out = ask(&["web"], &["--review"]);
    assert_eq!(out.status.code(), Some(0));
    let review = read(&out);
    let promised = include_bytes!("client/operation-review.json");
    let promised = serde_json::from_slice(promised).unwrap();
    assert_eq!(shape(&review), shape(&promised));

    // Nothing can be approved if one of them cannot be found.
    let out = ask(&["web", "none"], &["--review"]);
    let data = &read(&out)["data"];
    assert_eq!(data["proposal"]["refused"][0]["what"], "none");
    assert!(data["question"].is_null() && data["approval_code"].is_null());
    assert_eq!(
        out.status.code(),
        Some(ErrorCode::InvalidValue.exit_code().into())
    );

    let yes = review["data"]["approval_code"].as_str().unwrap();
    docker.set("engine", "engine-2");
    let changed = ask(&["web"], &["--yes", yes]);
    assert_eq!(changed.status.code(), Some(4), "{changed:?}");
    assert_eq!(docker.stops(), 0);
    docker.set("engine", "engine-1");
    let done = ask(&["web"], &["--yes", yes]);
    assert_eq!(report(&done).outcome, Outcome::Done);
    assert_eq!(docker.running(), ["db", "temporary"]);
}

/// The names of all fields, without the values.
fn shape(value: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(all) => all.iter().map(|(k, v)| (k.clone(), shape(v))).collect(),
        Value::Array(all) => all.iter().map(shape).collect(),
        _ => Value::Null,
    }
}

#[test]
fn a_dry_run_shows_everything_and_stops_nothing() {
    let world = World::new();
    let docker = Docker::new(&world);
    let (text, json) = world.both(&stop(&["db", "temporary", "--dry-run"]));
    assert_eq!(json.status.code(), Some(0));
    let proposal: Proposal = decode(&json.stdout).unwrap();
    let operation = proposal.operation.unwrap();
    assert_eq!(operation.body.recovery, Recovery::Irreversible);
    for part in [
        "Stop the container \"db\"",
        &id("cd"),
        "example/db:1",
        "90 seconds",
        "starts it again",
        "removes it",
        "CANNOT BE UNDONE",
        "Nothing was changed",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert_eq!(
        (docker.running(), docker.stops()),
        (ALL.map(String::from).into(), 0)
    );
}

#[test]
fn if_one_name_is_wrong_nothing_is_stopped() {
    let world = World::new();
    let docker = Docker::new(&world);
    docker.add("ba", &id("ab")[..12], "true,false,\"no\",null");
    for (name, code) in [
        ("gone", ErrorCode::InvalidValue),
        ("we", ErrorCode::InvalidValue),
        ("ababababab", ErrorCode::InvalidValue),
        ("\u{1b}[2J", ErrorCode::InvalidValue),
        (&id("ab")[..12], ErrorCode::NameConflict),
    ] {
        let (text, json) = world.both(&stop(&["db", name]));
        let proposal: Proposal = decode(&json.stdout).unwrap();
        assert_eq!(proposal.refused.len(), 1, "{name}");
        assert_eq!(proposal.refused[0].error.code, code, "{name}");
        assert_eq!(json.status.code(), Some(code.exit_code().into()));
        assert!(
            !text.contains('\u{1b}') && text.contains("Not possible"),
            "{text}"
        );
    }
    assert_eq!(docker.stops(), 0);
    assert_eq!(world.error(&stop(&[])).0, ErrorCode::Usage);
}

/// Something changes after the plan was made, just before the container is stopped.
#[test]
fn a_container_or_docker_that_changed_is_left_alone() {
    let (web, other) = (id("ab"), id("ba"));
    let again = format!("sed 's/{web}/{other}/' \"$state/all/{web}\" >\"$state/all/{other}\"");
    for (name, change, code) in [
        // Made again with the same name, as `docker compose up` does.
        (
            "ID",
            format!("{again}; rm -f \"$state/all/{web}\""),
            ErrorCode::OutdatedPlan,
        ),
        (
            "engine",
            "echo engine-2 >\"$state/engine\"".into(),
            ErrorCode::OutdatedPlan,
        ),
        (
            "no engine",
            ": >\"$state/engine\"".into(),
            ErrorCode::NotReachable,
        ),
        (
            "endpoint",
            "echo unix:///run/other.sock >\"$state/endpoint\"".into(),
            ErrorCode::OutdatedPlan,
        ),
        (
            "other computer",
            "echo tcp://192.0.2.1:2375 >\"$state/endpoint\"".into(),
            ErrorCode::WrongTarget,
        ),
        (
            "removed when it stops",
            format!(
                "sed -i.old 's/true,false/true,true/' \"$state/all/{web}\"; rm \"$state/all/{web}.old\""
            ),
            ErrorCode::OutdatedPlan,
        ),
    ] {
        let world = World::new();
        let docker = Docker::new(&world);
        // The first inspection makes the plan.
        let line = format!(
            "trap 'if [ -e \"$state/planned\" ]; then :; else : >\"$state/planned\"; {change}; fi' EXIT\n"
        );
        docker.set("later-inspect", &line);
        let out = world.fleet(&stop(&["web", "--json"]));
        let done = report(&out);
        assert_eq!(done.outcome, Outcome::NotDone, "{name}: {done:?}");
        let step = &done.course.as_ref().unwrap().steps[0];
        assert_eq!(step.state, StepState::Blocked, "{name}");
        assert_eq!(step.error.as_ref().unwrap().code, code, "{name}");
        assert_eq!(out.status.code(), Some(code.exit_code().into()), "{name}");
        assert_eq!(docker.stops(), 0, "{name}");
    }
}

#[test]
fn no_docker_is_told_apart_from_a_docker_that_does_not_answer() {
    let world = World::new();
    let docker = Docker::new(&world);
    let code = || world.error(&stop(&["web"])).0;
    docker.set("engine", "");
    assert_eq!(code(), ErrorCode::NotReachable);
    docker.set("engine", "engine-1");
    docker.set("endpoint", "ssh://alice@desk.example.com");
    assert_eq!(code(), ErrorCode::WrongTarget);
    docker.set("endpoint", "unix:///run/docker.sock");
    docker.set("fail-ps", "");
    assert_eq!(code(), ErrorCode::Internal);
    assert_eq!(docker.stops(), 0);
}

#[test]
fn what_docker_says_is_not_what_counts() {
    let world = World::new();
    let docker = Docker::new(&world);
    // It did not do it, and nobody can tell yet that it never will.
    docker.set("fail-stop", "");
    let out = world.fleet(&stop(&["web", "--json"]));
    let done = report(&out);
    assert_eq!(
        (done.outcome, out.status.code()),
        (Outcome::Unknown, Some(6))
    );
    assert!(
        done.error()
            .unwrap()
            .to_string()
            .contains("stop went wrong")
    );
    let run = done.operation.run.as_str();
    let text = stdout(&world.fleet(&["reconcile", run]));
    assert!(text.contains("unknown"), "{text}");
    // Then it did.
    docker.add("ab", "web", "false,false,\"no\",null");
    let out = world.fleet(&["reconcile", run, "--json"]);
    assert_eq!(
        (report(&out).outcome, out.status.code()),
        (Outcome::Done, Some(0))
    );

    // It says that it did it, and it did not.
    fs::remove_file(docker.0.join("fail-stop")).unwrap();
    docker.set("later-stop", "exit 0\n");
    let out = world.fleet(&stop(&["db", "--json"]));
    assert_eq!(
        (report(&out).outcome, out.status.code()),
        (Outcome::NotDone, Some(1))
    );
}

#[test]
fn what_cannot_be_undone_needs_a_person_who_types_yes() {
    let world = World::new();
    let docker = Docker::new(&world);
    let args = stop(&["temporary", "web"]);
    assert_eq!(world.error(&args).0, ErrorCode::ApprovalRequired);
    let done = answered(world.command(&args), "no\n");
    assert_eq!(done.exit, Some(4), "{}", done.text());
    let screen = done.screen.clone();
    for part in ["THIS CANNOT BE UNDONE", &id("ef"), "Docker removes it"] {
        assert!(screen.contains(part), "{part}: {screen}");
    }
    assert_eq!(
        (docker.running(), docker.stops()),
        (ALL.map(String::from).into(), 0)
    );
    let done = answered(world.command(&args), "yes\n");
    assert_eq!(done.exit, Some(0), "{}", done.text());
    assert_eq!(docker.running(), ["db"]);
}

/// A container that can be started again needs no yes. One that is given is checked.
#[test]
fn an_old_yes_does_not_count_for_a_list_that_needs_none() {
    let world = World::new();
    let docker = Docker::new(&world);
    let yes = code_in(&world.fleet(&stop(&["temporary", "--json"])));
    let out = world.fleet(&stop(&["web", "--json", "--yes", &yes]));
    assert_eq!(error(&out), ErrorCode::NotApproved);
    assert_eq!(docker.stops(), 0);
    let out = world.fleet(&stop(&["web", "--json", "--yes", &code_in(&out)]));
    assert_eq!(report(&out).outcome, Outcome::Done);
}

/// Another computer can get the same name, and have the same containers.
#[test]
fn a_yes_is_for_one_installation_of_fleet() {
    let world = World::new();
    let docker = Docker::new(&world);
    let ask = || {
        let out = world.fleet(&stop(&["temporary", "--json"]));
        let shown = String::from_utf8(out.stderr.clone()).unwrap();
        assert!(shown.starts_with("Computer: "), "{shown}");
        (code_in(&out), shown)
    };
    let first = ask();
    assert_eq!(ask(), first);
    let named = |number: u8| {
        let identity = Identity {
            target: "desk".parse().unwrap(),
            owner: "alice".parse().unwrap(),
            instance: InstanceId::from_random([number; 16]),
        };
        let path = world.root().join("identity.json");
        fs::write(path, encode(&identity).unwrap()).unwrap();
        ask()
    };
    let (one, other) = (named(1), named(2));
    assert!(one.1.starts_with("Computer: desk, which is this one\n"));
    assert_eq!(one.1, other.1);
    assert!(one.0 != other.0 && one.0 != first.0);

    // Without a question nobody needs to know which one it is.
    fs::write(world.root().join("identity.json"), "damaged").unwrap();
    let out = world.fleet(&stop(&["temporary", "--dry-run", "--json"]));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let asked = world.error(&stop(&["temporary"]));
    assert_eq!(asked.0, ErrorCode::InvalidMessage);
    assert_eq!(docker.stops(), 0);
    let out = world.fleet(&stop(&["web", "--json"]));
    assert_eq!(report(&out).outcome, Outcome::Done);
}

#[test]
fn another_computer_stops_its_own_containers() {
    let two = Two::new();
    two.pair();
    let (here, there) = (Docker::new(&two.desk), Docker::new(&two.laptop));
    let args = stop(&["web", "--target", "laptop", "--json"]);
    // Longer than Fleet waits between two signs of life.
    there.set("sleep", "3");
    let out = two.fleet(&two.desk, &args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let done = report(&out);
    assert_eq!(done.outcome, Outcome::Done);
    assert_eq!(
        (there.running(), here.stops()),
        (vec!["db".into(), "temporary".into()], 0)
    );
    let run = done.operation.run.as_str();
    for command in ["inspect", "reconcile"] {
        let out = two.fleet(&two.desk, &[command, run, "--json"]);
        assert_eq!(report(&out), done, "{out:?}");
    }
    // Refused there, or gone for good there: nothing is stopped.
    for (names, code) in [
        (&["db", "gone"][..], ErrorCode::InvalidValue),
        (&["temporary"], ErrorCode::ApprovalRequired),
    ] {
        let args = stop(&[names, &["--target", "laptop", "--json"]].concat());
        let out = two.fleet(&two.desk, &args);
        assert_eq!(out.status.code(), Some(code.exit_code().into()), "{out:?}");
    }
    assert_eq!(there.stops(), 1);
    // This computer knows how each of them ended.
    let all = listed(&two);
    assert!(all.operations.is_empty() && all.older.is_empty(), "{all:?}");

    // An older Fleet did not write that down.
    let answer = two
        .desk
        .root()
        .join(format!("operations/answers/{run}.json"));
    let known = fs::read_to_string(&answer).unwrap();
    fs::remove_file(&answer).unwrap();
    let all = listed(&two);
    assert!(all.operations.is_empty() && all.older == [done.operation.run.clone()]);
    let text = stdout(&two.fleet(&two.desk, &["operations"]));
    assert!(text.contains("older Fleet") && text.contains(run), "{text}");
    let reconciled = || two.fleet(&two.desk, &["reconcile", run, "--json"]);
    assert_eq!(report(&reconciled()), done);
    assert!(listed(&two).older.is_empty());

    // A damaged one says so, until somebody asks again. So does one about another operation.
    for damaged in ["{}", &known.replace(run, &"0".repeat(32))] {
        fs::write(&answer, damaged).unwrap();
        let open = listed(&two).operations.remove(0);
        assert_eq!(open.state, State::Unreadable);
        assert!(open.error.is_some() && open.steps.len() == 1);
        assert_eq!(report(&reconciled()), done);
        assert!(listed(&two).operations.is_empty());
    }

    // Never told how it ended. Without its plan it is not one that did not begin.
    let waiting = known.replace("\"done\"", "null");
    assert_ne!(waiting, known);
    fs::write(&answer, &waiting).unwrap();
    let file = |folder| {
        two.laptop
            .root()
            .join(format!("operations/{folder}/{run}.json"))
    };
    let journal = fs::read(file("courses")).unwrap();
    // Without its journal it looks there as if it never began. Here it is known that it did.
    for heard in ["done", "unknown"] {
        fs::remove_file(file("courses")).unwrap();
        let heard = known.replace("\"done\"", &format!("\"{heard}\""));
        fs::write(&answer, &heard).unwrap();
        let before = listed(&two).operations;
        for _ in 0..2 {
            assert_eq!(error(&reconciled()), ErrorCode::OutcomeUnknown);
            assert_eq!(fs::read_to_string(&answer).unwrap(), heard);
            assert_eq!(listed(&two).operations, before);
        }
    }
    assert_eq!(listed(&two).operations[0].state, State::Unknown);
    fs::write(file("courses"), journal).unwrap();
    fs::write(&answer, &waiting).unwrap();
    fs::remove_file(file("plans")).unwrap();
    assert_eq!(error(&reconciled()), ErrorCode::DamagedPlan);
    assert_eq!(listed(&two).operations[0].state, State::NoAnswer);
    fs::remove_file(file("courses")).unwrap();
    // With nothing left there nobody can tell whether it began, whatever was heard before.
    for heard in [&waiting, &known.replace("\"done\"", "\"unknown\"")] {
        fs::write(&answer, heard).unwrap();
        let before = listed(&two);
        assert_eq!(before.operations.len(), 1);
        for _ in 0..2 {
            assert_eq!(error(&reconciled()), ErrorCode::OutcomeUnknown);
            assert_eq!(listed(&two).operations, before.operations);
        }
    }
    let sent = two.desk.root().join(format!("operations/sent/{run}.json"));
    let whole = fs::read(&sent).unwrap();
    fs::write(&sent, "{}").unwrap();
    let open = listed(&two).operations.remove(0);
    assert!(open.state == State::Unreadable && open.steps.is_empty());
    // Its end is known here, so it is not in the list, and stays known.
    fs::write(&sent, whole).unwrap();
    fs::write(&answer, &known).unwrap();
    assert_eq!(error(&reconciled()), ErrorCode::UnknownRun);
    assert_eq!(fs::read_to_string(&answer).unwrap(), known);
    assert!(listed(&two).operations.is_empty());
}

/// What the controller says about operations of which it does not know the end. Asking
/// changes nothing, on neither computer.
fn listed(two: &Two) -> Operations {
    let before = two.both();
    let out = two.fleet(&two.desk, &["operations", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(two.both(), before);
    decode(&out.stdout).unwrap()
}

/// The connection is lost while Docker is busy.
#[test]
fn a_lost_answer_is_unknown_and_can_be_asked_for_later() {
    let two = Two::new();
    two.pair();
    let docker = Docker::new(&two.laptop);
    let line = format!("kill -9 $(cat '{}')\n", two.ssh("pid").display());
    docker.set("later-stop", &line);
    let args = stop(&["web", "--target", "laptop", "--json"]);
    let out = two.fleet(&two.desk, &args);
    assert_eq!(
        (error(&out), out.status.code()),
        (ErrorCode::OutcomeUnknown, Some(6)),
        "{out:?}"
    );
    let Failure { error, action } = decode(&out.stdout).unwrap();
    let (began, can_repeat) = (Began::Unknown, false);
    assert_eq!(action, Some(Action { began, can_repeat }));
    let text = error.to_string();
    let run = text.split("fleet reconcile ").nth(1).unwrap();
    let run = run.split('\'').next().unwrap();
    fs::remove_file(docker.0.join("later-stop")).unwrap();
    // Whoever lost that message too finds the same ID.
    two.is_quiet();
    let open = listed(&two).operations.remove(0);
    assert_eq!((open.run.as_str(), open.state), (run, State::NoAnswer));
    assert_eq!(open.target.unwrap().as_str(), "laptop");
    assert!(open.at_ms.is_some() && open.steps[0].state.is_none());
    let text = stdout(&two.fleet(&two.desk, &["operations"]));
    assert!(
        text.contains(run) && text.contains("did not hear") && text.contains("web"),
        "{text}"
    );
    let mut last = None;
    for _ in 0..50 {
        let out = two.fleet(&two.desk, &["reconcile", run, "--json"]);
        if out.status.success() {
            last = Some(report(&out).outcome);
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    assert_eq!(last, Some(Outcome::Done));
    assert_eq!(docker.stops(), 1);
    assert!(listed(&two).operations.is_empty());
}

/// Fleet here is killed at every point. What happened there is never without an ID here, so
/// nobody has to guess, and nothing is done twice.
#[cfg(feature = "crash-test")]
#[test]
fn crash_test_a_controller_that_is_killed_anywhere_can_find_what_it_started() {
    let two = Two::new();
    two.pair();
    let docker = Docker::new(&two.laptop);
    let args = stop(&["web", "--target", "laptop", "--json"]);
    // How many of them this computer knows to be done.
    let ends = || {
        let store = two.desk.store();
        let names = store.list("operations/answers").unwrap_or_default();
        let read = |name: &String| store.read(&format!("operations/answers/{name}"));
        let all = names.iter().map(|name| read(name).unwrap().unwrap());
        all.filter(|bytes| String::from_utf8_lossy(bytes).contains("\"done\""))
            .count()
    };
    let (mut lost, mut at) = (0, 0);
    loop {
        at += 1;
        docker.add("ab", "web", "true,false,\"no\",null");
        let before = docker.stops();
        let mut command = two.desk.command(&args);
        let out = command.env("FLEET_CRASH_AT", at.to_string()).output();
        two.is_quiet();
        let stops = docker.stops() - before;
        let open = listed(&two).operations;
        if out.unwrap().status.success() {
            assert_eq!((stops, open.len()), (1, 0));
            break;
        }
        // Or it is written down how that one ended, and only nobody was told.
        let is_told = stops > open.len();
        assert_eq!(ends() - before, usize::from(is_told), "{at}: {open:?}");
        assert!(open.len() <= 1, "{at}: {open:?}");
        for open in &open {
            assert_eq!(open.state, State::NoAnswer);
            let out = two.fleet(&two.desk, &["reconcile", open.run.as_str(), "--json"]);
            let outcomes = [Outcome::NotDone, Outcome::Done];
            assert_eq!(report(&out).outcome, outcomes[stops], "{at}: {out:?}");
            assert_eq!(docker.stops() - before, stops);
            assert!(listed(&two).operations.is_empty());
            lost += stops;
        }
        assert!(at < 100);
    }
    assert!(
        lost > 0,
        "it was never killed after the other computer was asked"
    );
}

#[test]
fn only_a_paired_controller_with_the_right_approval_stops_something() {
    let world = World::new();
    let docker = Docker::new(&world);
    let known = paired(&world);
    let wish = Wish::StopContainers {
        containers: vec!["temporary".into()],
    };
    let propose = request(&Request::ProposeOperation {
        wish: Box::new(wish.clone()),
    });
    // Not after hello alone.
    let (mut child, mut input, mut output) = {
        let mut child = worker(&world).spawn().unwrap();
        let (input, output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
        (child, input, output)
    };
    use std::io::Write as _;
    input
        .write_all(&[hello(), propose.clone()].concat())
        .unwrap();
    next(&mut output);
    let refused = answers(&next(&mut output)).remove(0);
    assert!(matches!(refused, Reply::Error(e) if e.code == ErrorCode::NotPaired));
    drop(input);
    child.wait().unwrap();

    let mut child = worker(&world).spawn().unwrap();
    let (mut input, mut output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    opened(&mut input, &mut output, &known);
    input.write_all(&propose).unwrap();
    let Reply::Proposed(proposal) = answers(&next(&mut output)).remove(0) else {
        panic!()
    };
    let operation = proposal.operation.unwrap();
    // It is gone for good, and no person said so.
    let approval = Approval::new(&operation, clock());
    input
        .write_all(&request(&Request::Operate { approval }))
        .unwrap();
    let mut reply = answers(&next(&mut output)).remove(0);
    while matches!(reply, Reply::Progress(_)) {
        reply = answers(&next(&mut output)).remove(0);
    }
    assert!(matches!(reply, Reply::Error(e) if e.code == ErrorCode::ApprovalRequired));
    drop(input);
    child.wait().unwrap();
    assert_eq!(docker.stops(), 0);
}

/// Something that the real Docker does, or `None` if there is none here.
fn docker(args: &[&str]) -> Option<String> {
    let home = std::env::var_os("HOME")?;
    let places = [
        Path::new(&home).join(".docker/bin/docker"),
        "/usr/local/bin/docker".into(),
        "/usr/bin/docker".into(),
    ];
    let program = places.into_iter().find(|place| place.exists())?;
    let out = Command::new(program).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    out.status.success().then_some(text)
}

/// With containers of its own. Run it with `--ignored` where Docker runs. It needs the
/// image `TEST_IMAGE`, and gets nothing from the network.
#[test]
#[ignore = "needs Docker and an image"]
fn the_real_docker_stops_a_container_of_this_test() {
    let image = std::env::var("TEST_IMAGE").expect("TEST_IMAGE");
    let name = |kind: &str| format!("fleet-test-{kind}-{}", std::process::id());
    let start = |name: &str, more: &[&str], command: &[&str]| {
        let args = [
            &["run", "-d", "--pull", "never", "--name", name][..],
            more,
            &[&image],
            command,
        ];
        docker(&args.concat()).unwrap_or_else(|| panic!("cannot start {name}"))
    };
    struct Gone(Vec<String>);
    impl Drop for Gone {
        fn drop(&mut self) {
            for name in &self.0 {
                docker(&["rm", "-f", name]);
            }
        }
    }
    let (quick, stubborn, other) = (name("quick"), name("stubborn"), name("other"));
    let _gone = Gone(vec![quick.clone(), stubborn.clone(), other.clone()]);
    let quick_id = start(&quick, &["--init"], &["sleep", "300"]);
    start(
        &stubborn,
        &["--stop-timeout", "2"],
        &["sh", "-c", "trap '' TERM; while :; do sleep 1; done"],
    );
    start(&other, &["--init"], &["sleep", "300"]);
    let world = World::new();
    let fleet = |args: &[&str]| {
        let mut command = world.command(args);
        command.env("HOME", std::env::var_os("HOME").unwrap());
        command.output().unwrap()
    };
    let out = fleet(&stop(&[&quick, &stubborn, "--json"]));
    assert_eq!(
        (report(&out).outcome, out.status.code()),
        (Outcome::Done, Some(0))
    );
    let running = docker(&["ps", "--format", "{{.Names}}"]).unwrap();
    assert!(running.contains(&other) && !running.contains(&quick) && !running.contains(&stubborn));
    // The same name for another container is another container.
    let out = fleet(&stop(&[&quick, "--dry-run", "--json"]));
    let old: Proposal = decode(&out.stdout).unwrap();
    docker(&["rm", &quick]).unwrap();
    assert_ne!(start(&quick, &["--init"], &["sleep", "300"]), quick_id);
    let Task::StopContainer(task) = &old.operation.unwrap().body.steps[0] else {
        panic!()
    };
    assert_eq!(task.id, quick_id);
    let out = fleet(&stop(&[&quick_id, "--json"]));
    let refused: Proposal = decode(&out.stdout).unwrap();
    assert_eq!(refused.refused.len(), 1);
}

#[test]
fn an_offer_says_what_can_be_stopped_and_only_if_that_is_wanted() {
    let world = World::new();
    let args = ["pair", "offer", "--target", "desk", "--owner", "alice"];
    let done = answered(world.command(&args), "no\n");
    assert!(!done.screen.contains("container"), "{}", done.screen);
    let args = [&args[..], &["--allow-changes"]].concat();
    let done = answered(world.command(&args), "no\n");
    assert!(done.screen.contains("stop the Docker containers"));
    assert!(done.screen.contains("CANNOT BE UNDONE"), "{}", done.screen);
}

/// What the worker says first to this controller.
fn asked(world: &World, paired: &Paired, question: &Request) -> Reply {
    use std::io::Write as _;
    let mut child = worker(world).spawn().unwrap();
    let (mut input, mut output) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
    opened(&mut input, &mut output, paired);
    input.write_all(&request(question)).unwrap();
    let reply = answers(&next(&mut output)).remove(0);
    drop(input);
    child.wait().unwrap();
    reply
}

#[test]
fn a_pairing_from_before_this_existed_stops_nothing() {
    let two = Two::new();
    two.pair();
    let docker = Docker::new(&two.laptop);
    let file = two.laptop.root().join("pairing.json");
    let text = fs::read_to_string(&file).unwrap();
    let old = text.replace(
        r#""changes":["stop-containers","delete-snapshots","thin-snapshots","clean-folders","remove-worktrees","save-worktrees","restore-worktrees","update-tools"],"#,
        "",
    );
    assert_ne!(old, text);
    fs::write(&file, old).unwrap();

    let args = stop(&["web", "--target", "laptop", "--json"]);
    let out = two.fleet(&two.desk, &args);
    assert_eq!(error(&out), ErrorCode::NotPermitted, "{out:?}");
    let run = report(&two.laptop.fleet(&stop(&["old", "--json"]))).operation;
    // One that was made there does not help either.
    let paired = two.paired().unwrap();
    let approval = Approval::new(&run, clock());
    let reply = asked(&two.laptop, &paired, &Request::Operate { approval });
    assert!(matches!(reply, Reply::Error(e) if e.code == ErrorCode::NotPermitted));
    // It cannot take back what the owner planned either.
    let ready = two.laptop.fleet(&stop(&["db", "--dry-run", "--json"]));
    let proposal: Proposal = decode(&ready.stdout).unwrap();
    let run = proposal.operation.unwrap().run;
    let reply = asked(&two.laptop, &paired, &Request::SettleOperation { run });
    assert!(matches!(reply, Reply::Error(e) if e.code == ErrorCode::NotPermitted));
    assert_eq!(docker.running(), ALL);
    let looks = two.fleet(&two.desk, &["computer", "--target", "laptop"]);
    assert!(looks.status.success(), "{looks:?}");
}

#[test]
fn a_pairing_taken_back_during_the_last_look_stops_the_step() {
    let two = Two::new();
    two.pair();
    let docker = Docker::new(&two.laptop);
    let line = format!(
        "if [ -e \"$state/planned\" ]; then FLEET_HOME='{}' '{}' pair revoke >/dev/null 2>&1; \
         else : >\"$state/planned\"; fi\n",
        two.laptop.root().display(),
        env!("CARGO_BIN_EXE_fleet")
    );
    docker.set("later-inspect", &line);
    let out = two.fleet(&two.desk, &stop(&["web", "--target", "laptop", "--json"]));
    assert!(two.pairing().is_none(), "{out:?}");
    assert_eq!(docker.stops(), 0, "{out:?}");
    // And who may not ask any more gets no report either.
    let Failure { error, action } = decode(&out.stdout).unwrap();
    assert_eq!(error.code, ErrorCode::NotPaired, "{out:?}");
    let (began, can_repeat) = (Began::No, true);
    assert_eq!(action, Some(Action { began, can_repeat }));
}

#[test]
fn the_docker_that_the_environment_chooses_counts() {
    let world = World::new();
    let docker = Docker::new(&world);
    let mut command = world.command(&stop(&["web", "--json"]));
    let out = command.env("DOCKER_HOST", "tcp://192.0.2.1:2375").output();
    assert_eq!(error(&out.unwrap()), ErrorCode::WrongTarget);
    // And it says which one it is.
    let mut command = world.command(&stop(&["web", "--dry-run"]));
    let out = command.env("DOCKER_HOST", "unix:///other/docker.sock");
    // The stand-in only listens at the usual place.
    assert!(!out.output().unwrap().status.success());
    let out = world.fleet(&stop(&["web", "--dry-run"]));
    assert!(stdout(&out).contains("Docker: unix:///run/docker.sock"));
    assert_eq!(docker.stops(), 0);
}

#[test]
fn an_id_that_is_none_goes_nowhere() {
    let two = Two::new();
    two.pair();
    let docker = Docker::new(&two.laptop);
    let bad = format!("\u{1b}[2J{}", "a".repeat(60));
    let file = docker.0.join("all").join(id("ab"));
    let line = fs::read_to_string(&file).unwrap();
    let escaped = format!("\\u001b[2J{}", "a".repeat(60));
    docker.set(&format!("all/{bad}"), &line.replace(&id("ab"), &escaped));
    fs::remove_file(file).unwrap();
    let out = two.fleet(&two.desk, &stop(&["web", "--target", "laptop"]));
    let text = stdout(&out) + &stderr(&out);
    assert!(
        !out.status.success() && !text.contains('\u{1b}'),
        "{text:?}"
    );
    assert_eq!(docker.stops(), 0);
}

#[test]
fn what_cannot_be_undone_is_in_view_at_the_question() {
    let world = World::new();
    let docker = Docker::new(&world);
    let names: Vec<_> = (20..32).map(|n| format!("extra-{n}")).collect();
    for (n, name) in (20..32).zip(&names) {
        docker.add(&n.to_string(), name, "true,false,\"no\",null");
    }
    let mut args = vec!["temporary"];
    args.extend(names.iter().map(String::as_str));
    let done = answered(world.command(&stop(&args)), "no\n");
    let before = done.screen.split(QUESTION).next().unwrap();
    let lines: Vec<_> = before.lines().collect();
    let view = lines[lines.len().saturating_sub(12)..].join("\n");
    assert!(
        view.contains("temporary") && view.contains(&id("ef")),
        "{view}"
    );
    assert_eq!(docker.stops(), 0);
}

#[test]
fn another_restart_policy_blocks() {
    let world = World::new();
    let docker = Docker::new(&world);
    let file = format!("\"$state/all/{}\"", id("ab"));
    let line = format!(
        "if [ -e \"$state/planned\" ]; then \
         sed 's/\"no\"/\"unless-stopped\"/' {file} >\"$state/new\"; cp \"$state/new\" {file}; fi\n\
         : >\"$state/planned\"\n"
    );
    docker.set("later-inspect", &line);
    let out = world.fleet(&stop(&["web", "--json"]));
    assert_eq!(docker.stops(), 0, "{out:?}");
    assert_eq!(report(&out).error().unwrap().code, ErrorCode::OutdatedPlan);
}

#[test]
fn one_that_goes_away_during_the_look_holds_up_nobody() {
    let world = World::new();
    let docker = Docker::new(&world);
    let line = format!("rm -f \"$state/all/{}\"\n", id("01"));
    docker.set("later-inspect", &line);
    let out = world.fleet(&stop(&["web", "--json"]));
    assert_eq!(report(&out).outcome, Outcome::Done);
    // One that Docker says nothing about while it is still there is another matter.
    docker.add("aa", "web", "true,false,\"no\",null");
    docker.set("later-inspect", "echo broken >&2; exit 1\n");
    assert_eq!(
        error(&world.fleet(&stop(&["web", "--json"]))),
        ErrorCode::Internal
    );
    // Also if it says that all went well.
    docker.set("later-inspect", "exit 0\n");
    let out = world.fleet(&stop(&["web", "--json"]));
    assert_eq!(error(&out), ErrorCode::Internal);
    assert_eq!(docker.stops(), 1);
}

#[test]
fn a_docker_that_hangs_is_not_reachable() {
    let world = World::new();
    let docker = Docker::new(&world);
    docker.set("later-info", "sleep 8\n");
    let out = world.fleet(&stop(&["web", "--json"]));
    assert_eq!(error(&out), ErrorCode::NotReachable);
    assert_eq!(docker.stops(), 0);
}

fn services(out: &Output) -> Services {
    decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"))
}

fn names(containers: &Containers) -> Vec<&str> {
    let all = containers.containers.iter();
    all.map(|container| &*container.name).collect()
}

#[test]
fn it_shows_what_runs_and_changes_nothing() {
    let world = World::new();
    let docker = Docker::new(&world);
    let (text, json) = world.both(&["services"]);
    assert_eq!(json.status.code(), Some(0), "{json:?}");
    let seen = services(&json);
    let found = seen.docker.data().unwrap();
    assert_eq!(names(found), ["db", "temporary", "web", "old"]);
    let (db, old) = (&found.containers[0], &found.containers[3]);
    assert_eq!((db.is_running, old.is_running), (true, false));
    assert_eq!(
        (&*db.id, &*db.image, &*db.restart),
        (&*id("cd"), "example/db:1", "always")
    );
    let [port] = &db.ports[..] else {
        panic!("{db:?}")
    };
    assert_eq!(
        (port.port, port.is_local, &*port.inside),
        (8080, true, "80/tcp")
    );

    assert!(text.contains("127.0.0.1:8080"), "{text}");
    assert!(!text.contains("example/old:1"), "{text}");
    assert!(text.contains("1 more do not run"), "{text}");
    let all = stdout(&world.fleet(&["services", "--all"]));
    assert!(all.contains("example/old:1"), "{all}");
    assert_eq!(docker.stops(), 0);
    let calls = fs::read_to_string(docker.0.join("calls")).unwrap();
    for word in [
        ".Config.Env",
        ".Config.Cmd",
        ".Args",
        ".Config.Entrypoint",
        "{{json .}}",
    ] {
        assert!(!calls.contains(word), "{word}: {calls}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn it_knows_the_services_of_the_computer() {
    let seen = services(&World::new().fleet(&["services", "--json"]));
    let system = seen.system.data().unwrap();
    assert!(system.services.len() > 50);
    let logging = system.services.iter().find(|s| s.name == "com.apple.logd");
    let logging = logging.unwrap();
    let pid = logging.pid.unwrap().to_string();
    let name = route::run("/bin/ps", &["-o", "ucomm=", "-p", &pid]);
    assert_eq!(String::from_utf8(name).unwrap().trim(), "logd");
}

#[test]
fn a_docker_that_is_not_there_is_not_one_without_containers() {
    let world = World::new();
    let docker = Docker::new(&world);
    let look = |code, state, why: Option<ErrorCode>| {
        let (text, json) = world.both(&["services"]);
        assert_eq!(json.status.code(), Some(code), "{json:?}");
        let docker = services(&json).docker;
        assert_eq!(docker.state(), state);
        let first = docker.problems().first().map(|p| p.error.code);
        assert_eq!(first, why, "{text}");
        assert_eq!(docker.data().is_some(), why.is_none());
        text
    };
    for id in ["ab", "cd", "ef", "01"].map(id) {
        fs::remove_file(docker.0.join("all").join(id)).unwrap();
    }
    let text = look(0, SourceState::Complete, None);
    assert!(text.contains("(nothing)"), "{text}");

    docker.set("engine", "");
    let text = look(1, SourceState::Failed, Some(ErrorCode::NotReachable));
    assert!(text.contains("Docker: could not be read"), "{text}");

    docker.set("endpoint", "ssh://laptop.example");
    look(0, SourceState::Absent, Some(ErrorCode::WrongTarget));
}

/// Another computer waits half a minute for all of it.
#[test]
fn a_slow_docker_does_not_hide_the_others() {
    let two = Two::new();
    two.pair();
    let docker = Docker::new(&two.laptop);
    docker.set("later-info", "sleep 3\n");
    docker.set("later-ps", "sleep 5\n");
    docker.set("later-inspect", "sleep 5\n");
    let began = Instant::now();
    let out = two.fleet(&two.desk, &["services", "--target", "laptop", "--json"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let seen = services(&out);
    assert_eq!(seen.docker.problems()[0].error.code, ErrorCode::TimedOut);
    assert_ne!(seen.system.state(), SourceState::Failed);
    assert!(began.elapsed() < Duration::from_secs(20));
}

/// Looking needs no permission to change something.
#[test]
fn another_computer_shows_its_own_services() {
    let two = Two::new();
    two.pair();
    Docker::new(&two.laptop);
    let out = two.fleet(&two.desk, &["services", "--target", "laptop", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let there = services(&out);
    assert_eq!(
        names(there.docker.data().unwrap()),
        ["db", "temporary", "web", "old"]
    );
    let text = stdout(&two.fleet(&two.desk, &["services", "--target", "laptop"]));
    assert!(text.starts_with("Target: laptop\nDocker"), "{text}");
}

/// Each field that a client can count on is there, and no other one.
#[test]
fn clients_can_rely_on_this_document() {
    let promised = include_bytes!("client/services.json");
    let services: Services = decode(promised).unwrap();
    let [now, promised] = [&encode(&services).unwrap()[..], promised]
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap());
    assert_eq!(now, promised);
}

/// A target that was not updated yet is still read, and it says nothing about timers.
#[test]
fn a_document_from_before_the_timers_and_states_is_still_read() {
    let mut old: serde_json::Value =
        serde_json::from_slice(include_bytes!("client/services.json")).unwrap();
    old["version"]["minor"] = 0.into();
    old["data"].as_object_mut().unwrap().remove("timers");
    for one in old["data"]["docker"]["data"]["containers"]
        .as_array_mut()
        .unwrap()
    {
        one.as_object_mut().unwrap().remove("state").unwrap();
    }
    let services: Services = decode(old.to_string().as_bytes()).unwrap();
    assert_eq!(services.timers, None);

    let reply = serde_json::json!({
        "schema": "fleet.reply",
        "version": {"major": 1, "minor": 3},
        "data": {"seen": {"services": old["data"]}},
    });
    let reply: Reply = decode(reply.to_string().as_bytes()).unwrap();
    let seen = Reply::Seen(Box::new(fleet::look::Seen::Services(services.clone())));
    assert_eq!(reply, seen);
    // And what is not known is left out, not written as `null`.
    let now = String::from_utf8(encode(&services).unwrap()).unwrap();
    assert!(!now.contains("timers"), "{now}");
    // The state of a container is worked out here, also for an older Fleet there.
    let judged = services.judged();
    let docker = judged.docker.data().unwrap();
    let states: Vec<_> = docker.containers.iter().map(|one| one.state).collect();
    let expected = [ContainerState::Running, ContainerState::Restarting];
    assert_eq!(states, expected.map(Some));
}

/// Docker calls one that is paused or starts again and again running.
#[test]
fn a_container_that_does_not_really_run_says_so_here_and_there() {
    use ContainerState::{Failed, Paused, Restarting, Running, Stopped, Unknown};
    let two = Two::new();
    two.pair();
    let docker = Docker::new(&two.laptop);
    let all = [
        ("running", true, Running),
        ("paused", true, Paused),
        ("restarting", true, Restarting),
        ("created", false, Stopped),
        ("exited", false, Stopped),
        ("removing", false, Stopped),
        ("dead", false, Failed),
        ("something-new", true, Unknown),
    ];
    let expected = all.map(|(status, is_running, state)| {
        let at = all.iter().position(|(other, ..)| *other == status);
        let id = id(&at.unwrap().to_string());
        let how = format!("{is_running},false,\"no\",null");
        let line = format!("[\"{id}\",\"/{status}\",\"example\",\"{status}\",null,{how}]\n");
        docker.set(&format!("all/{id}"), &line);
        (status.to_owned(), is_running, Some(state))
    });
    let read = |world, args: &[&str]| {
        let out = two.fleet(world, args);
        let services: Services = decode(&out.stdout).unwrap();
        let mut found: Vec<_> = services
            .docker
            .data()
            .unwrap()
            .containers
            .iter()
            .filter(|one| one.image == "example")
            .map(|one| (one.name.clone(), one.is_running, one.state))
            .collect();
        found.sort_by_key(|(name, ..)| all.iter().position(|(status, ..)| status == name));
        found
    };
    assert_eq!(read(&two.laptop, &["services", "--json"]), expected);
    let there = ["services", "--target", "laptop", "--json"];
    assert_eq!(read(&two.desk, &there), expected);
}

#[cfg(target_os = "macos")]
#[test]
fn a_mac_has_no_word_about_timers() {
    let (text, json) = World::new().both(&["services", "--all"]);
    assert!(services(&json).timers.is_none());
    assert!(!text.contains("Timers of"), "{text}");
}

/// It only reads, and compares with what `systemctl` says for people.
#[cfg(target_os = "linux")]
#[test]
fn it_knows_the_timers_of_the_computer() {
    let (text, json) = World::new().both(&["services", "--all"]);
    let seen = services(&json);
    let timers = seen.timers.unwrap();
    assert_eq!(timers.user.state(), seen.user.state(), "{timers:?}");
    if !Path::new("/run/systemd/system").exists() {
        assert_eq!(timers.system.state(), SourceState::Absent);
        assert!(text.contains("Timers of the computer: not on"), "{text}");
        return;
    }
    let units = timers.system.data().unwrap();
    let args = [
        "list-units",
        "--all",
        "--type=timer",
        "--plain",
        "--no-legend",
    ];
    let there = String::from_utf8(route::run("/usr/bin/systemctl", &args)).unwrap();
    let there = there.lines().map(|line| line.split_whitespace());
    let mut there: Vec<_> = there
        .map(|mut words| [words.next().unwrap(), words.next().unwrap()])
        .filter(|[_, load]| *load == "loaded")
        .map(|[name, _]| name.strip_suffix(".timer").unwrap())
        .collect();
    let mut found: Vec<_> = units.timers.iter().map(|timer| &*timer.name).collect();
    there.sort();
    found.sort();
    assert_eq!(found, there);
    assert!(text.contains("Timers of the computer "), "{text}");
}
