//! The history of a day and its averages, stored next to the last values. What they do
//! with attempts and time is tested in `src/model`.

#[allow(dead_code)]
mod support;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::measure::clock;
use fleet::model::{
    Attempt, Averages, BasisPoints, DayHistory, Millis, Observation, TargetId, Usage,
};
use fleet::overview::{Computer, Overview};
use fleet::status::{self, Refreshed, Status, StatusHistory};
use fleet::store::Store;
use serde_json::Value;
use support::{code, empty_store, job, process};

const FILE: &str = "history/this-computer.json";
const AVERAGES: &str = "averages/this-computer.json";
#[cfg(feature = "crash-test")]
const GAPS: &str = "gaps/this-computer.json";
const STEP: Millis = 15 * 60 * 1000;
const NOW: Millis = 2_000_000 * STEP + 1000;

fn works(at_ms: Millis, cpu: u16) -> Attempt {
    Attempt {
        at_ms,
        cpu: BasisPoints::try_from(cpu),
        memory: Usage::new(4 << 30, 16 << 30),
        disk: Usage::new(100 << 30, 400 << 30),
    }
}

fn broken(at_ms: Millis) -> Attempt {
    let error = Error::new(ErrorCode::Internal, "the sensor is broken");
    Attempt {
        at_ms,
        cpu: Err(error.clone()),
        memory: Err(error.clone()),
        disk: Err(error),
    }
}

fn refresh(store: &Store, attempt: Attempt) -> Refreshed {
    let now = attempt.at_ms.max(NOW);
    status::refresh(store, None, || attempt, || now).unwrap()
}

fn stored(store: &Store) -> DayHistory {
    status::history(store, None).unwrap().moved_to(NOW)
}

/// The values of the processor in it, from old to new.
fn cpu(history: &DayHistory) -> Vec<u64> {
    let json = serde_json::to_value(history).unwrap();
    let values = json["cpu"].as_array().unwrap().iter();
    values.filter_map(Value::as_u64).collect()
}

fn detailed(store: &Store) -> StatusHistory {
    status::detailed(store, None, || NOW).unwrap()
}

/// The average of the processor over the whole day, and of how many.
fn average(detailed: &StatusHistory) -> Option<(u16, u64)> {
    let (average, count) = detailed.day.cpu.average()?;
    Some((average.into(), count))
}

/// The highest value of the processor in the whole day, and its moment.
fn highest(detailed: &StatusHistory) -> Option<(u16, Option<Millis>)> {
    let (highest, at) = detailed.day.cpu.highest()?;
    Some((highest.into(), at))
}

/// What a Fleet does that only knows the day.
fn refresh_by_older(store: &Store, attempt: Attempt) {
    let mut day = status::history(store, None).unwrap();
    day.record(&attempt, NOW);
    store.replace(FILE, &encode(&day).unwrap()).unwrap();
}

/// The real program, in the state folder of a test.
fn fleet(root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
    let command = command.arg("status").args(args).env_clear();
    let command = command.env("HOME", root).env("FLEET_HOME", root);
    #[cfg(feature = "crash-test")]
    {
        if fleet::crash::skips_flushes() {
            command.env("FLEET_NO_FLUSH", "1");
        }
        if fleet::crash::fast_measure() {
            command.env("FLEET_FAST_MEASURE", "1");
        }
    }
    command.current_dir("/").output().unwrap()
}

fn text(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn every_refresh_adds_to_the_history_and_nothing_else_does() {
    let (_scratch, root, store) = empty_store();
    assert_eq!(stored(&store), DayHistory::empty(NOW));
    assert!(!root.join("history").exists());

    let first = refresh(&store, works(NOW - STEP, 1234));
    assert_eq!(first.history.unwrap(), stored(&store));
    refresh(&store, broken(NOW));
    refresh(&store, works(NOW, 50));
    assert_eq!(cpu(&stored(&store)), [1234, 50]);
    let json = serde_json::to_value(stored(&store)).unwrap();
    assert_eq!(json["memory"][95], 2500);
    assert_eq!(json["disk"][94], 2500);
    assert_eq!(
        [&json["failed"][94], &json["failed"][95]],
        [&Value::from(false), &Value::from(true)]
    );

    // Only looking, also with the real program, writes nothing.
    let before = support::snapshot(&root);
    assert_eq!(fleet(&root, &["--json"]).status.code(), Some(0));
    status::history(&store, None).unwrap();
    assert_eq!(support::snapshot(&root), before);
}

#[test]
fn each_computer_has_a_history_of_its_own() {
    let (_scratch, _, store) = empty_store();
    // This is also how the file of this computer is called.
    let ids: [TargetId; 2] = ["this-computer", "laptop"].map(|id| id.parse().unwrap());
    refresh(&store, works(NOW, 1));
    for (id, value) in ids.iter().zip([2, 3]) {
        status::refresh(&store, Some(id), || works(NOW, value), || NOW).unwrap();
    }
    assert_eq!(cpu(&stored(&store)), [1]);
    for (id, value) in ids.iter().zip([2, 3]) {
        let history = status::history(&store, Some(id)).unwrap();
        assert_eq!(cpu(&history), [value]);
    }
}

#[test]
fn a_damaged_history_is_replaced_once_and_hides_no_value() {
    let good = String::from_utf8(encode(&DayHistory::empty(NOW)).unwrap()).unwrap();
    for (contents, expected) in [
        ("nonsense".to_owned(), ErrorCode::InvalidMessage),
        (" ".repeat(2 << 20), ErrorCode::MessageTooLarge),
        (
            good.replace("fleet.history", "fleet.other"),
            ErrorCode::UnexpectedSchema,
        ),
        // One step less, and a day that starts within a step.
        (good.replacen("null,", "", 1), ErrorCode::InvalidMessage),
        (
            good.replace("000,\"step_ms", "001,\"step_ms"),
            ErrorCode::InvalidMessage,
        ),
    ] {
        assert_ne!(contents, good);
        let (_scratch, root, store) = empty_store();
        refresh(&store, works(NOW, 1234));
        fs::write(root.join(FILE), &contents).unwrap();

        let error = status::history(&store, None).unwrap_err();
        assert_eq!(error.code, expected);
        assert!(error.to_string().contains("fleet status --refresh"));
        // Plain `fleet status` does not even look.
        let out = fleet(&root, &["--json"]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(decode::<Status>(&out.stdout).unwrap().lost, None);
        assert_eq!(fs::read(root.join(FILE)).unwrap(), contents.as_bytes());

        let refreshed = refresh(&store, broken(NOW));
        // The values from before are not lost.
        assert_eq!(refreshed.status.lost, None);
        let error = refreshed.history_error.expect("a message");
        assert_eq!(error.code, expected);
        let says = "the history of the last day was damaged and starts again: ";
        assert!(error.to_string().starts_with(says), "{error}");
        assert!(error.to_string().contains(FILE), "{error}");
        let good = refreshed.status.cpu.reading.last_good.unwrap();
        assert_eq!(u16::from(good.value), 1234);
        assert_eq!(stored(&store), refreshed.history.unwrap());
        assert_eq!(refresh(&store, works(NOW, 7)).history_error, None);
        assert_eq!(cpu(&stored(&store)), [7]);
    }
}

#[test]
fn values_and_history_that_were_both_damaged_are_told_apart() {
    let (_scratch, root, store) = empty_store();
    refresh(&store, works(NOW, 1));
    let values = "status/this-computer.json";
    let damage = || {
        for file in [FILE, values] {
            fs::write(root.join(file), "nonsense").unwrap();
        }
    };
    damage();
    let refreshed = refresh(&store, works(NOW, 2));
    let (lost, error) = (refreshed.status.lost, refreshed.history_error);
    let (lost, error) = (lost.unwrap().to_string(), error.unwrap().to_string());
    assert!(lost.contains(values) && !lost.contains(FILE), "{lost}");
    assert!(error.contains(FILE) && !error.contains(values), "{error}");

    damage();
    let text = text(&fleet(&root, &["--refresh"]));
    let lines = [
        "The values from before are gone: ",
        "The history of the last day was damaged and starts again: ",
    ];
    for line in lines {
        assert_eq!(text.matches(line).count(), 1, "{text}");
    }
}

#[test]
fn averages_and_moments_of_one_computer_are_shown() {
    let (_scratch, root, store) = empty_store();
    let now = clock();
    let other = id(1);
    for (ago, value) in [(3 * STEP, 9000), (2, 1000), (1, 2000)] {
        let attempt = works(now - ago, value);
        status::refresh(&store, None, || attempt, || now).unwrap();
    }
    status::refresh(&store, Some(&other), || works(now, 7), || now).unwrap();
    let before = support::snapshot(&root);
    let out = fleet(&root, &["--history", "--json"]);
    assert_eq!(out.status.code(), Some(0));
    let all: StatusHistory = decode(&out.stdout).unwrap();
    assert_eq!(average(&all), Some((4000, 3)));
    assert_eq!(highest(&all), Some((9000, Some(now - 3 * STEP))));
    assert_eq!(all.since_ms, Some(now - 3 * STEP));
    let (hour, count) = all.hour.cpu.average().unwrap();
    assert_eq!((u16::from(hour), count), (4000, 3));
    let one = status::detailed(&store, Some(&other), || now).unwrap();
    assert_eq!(average(&one), Some((7, 1)));

    let shown = text(&fleet(&root, &["--history"]));
    let line = "  CPU     average 40.0% of 3, highest 90.0% 45 min ago\n";
    assert_eq!(shown.matches(line).count(), 2, "{shown}");
    assert_eq!(support::snapshot(&root), before);

    // Nothing is there yet, and it stays so.
    let nowhere = root.join("nowhere");
    let shown = text(&fleet(&nowhere, &["--history"]));
    assert_eq!(shown.matches("no value").count(), 6, "{shown}");
    assert!(!nowhere.exists());
    for args in [["--history", "--all"], ["--history", "--refresh"]] {
        assert_eq!(fleet(&root, &args).status.code(), Some(2));
    }
}

/// An older version neither reads nor removes the averages, and refuses a day with one
/// field more.
#[test]
fn an_older_version_can_add_to_the_same_day() {
    let (_scratch, root, store) = empty_store();
    refresh_by_older(&store, works(NOW - 4 * STEP, 8000));
    let shown = detailed(&store);
    assert_eq!((average(&shown), shown.since_ms), (None, None));
    assert_eq!(highest(&shown), Some((8000, None)));

    let refreshed = refresh(&store, works(NOW - 1, 1000));
    assert_eq!(refreshed.history_error, None);
    assert_eq!(cpu(&refreshed.history.unwrap()), [8000, 1000]);
    let averages = fs::read(root.join(AVERAGES)).unwrap();
    refresh_by_older(&store, works(NOW, 9000));
    assert_eq!(fs::read(root.join(AVERAGES)).unwrap(), averages);
    refresh(&store, works(NOW, 3000));
    let shown = detailed(&store);
    assert_eq!(average(&shown), Some((2000, 2)));
    assert_eq!(highest(&shown), Some((9000, None)));
    assert_eq!(shown.since_ms, Some(NOW - 1));

    // This is all that it knows of a day.
    let day: Value = serde_json::from_slice(&fs::read(root.join(FILE)).unwrap()).unwrap();
    let version = serde_json::json!({"major": 1, "minor": 0});
    let fields: Vec<_> = day["data"].as_object().unwrap().keys().collect();
    assert_eq!(day["version"], version);
    let known = ["cpu", "disk", "failed", "memory", "start_ms", "step_ms"];
    assert_eq!(fields, known);

    // It paired with another computer, and forgot only what it knows.
    fs::remove_file(root.join(FILE)).unwrap();
    assert_eq!(highest(&detailed(&store)), None);
    refresh_by_older(&store, works(NOW, 500));
    assert_eq!(average(&detailed(&store)), None);
    assert_eq!(refresh(&store, works(NOW, 700)).history_error, None);
    assert_eq!(average(&detailed(&store)), Some((700, 1)));
}

#[test]
fn damaged_averages_start_again_and_newer_ones_are_left_alone() {
    let (_scratch, root, store) = empty_store();
    refresh(&store, works(NOW - STEP, 1234));
    let good = fs::read_to_string(root.join(AVERAGES)).unwrap();
    let wrong = good.replace("\"sum\":[0,", "\"sum\":[1,");
    assert_ne!(good, wrong);
    for contents in ["nonsense", &wrong] {
        fs::write(root.join(AVERAGES), contents).unwrap();
        let error = status::detailed(&store, None, || NOW).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidMessage);
        assert!(error.to_string().contains("fleet status --refresh"));
        assert_eq!(fleet(&root, &["--history"]).status.code(), Some(3));

        let refreshed = refresh(&store, works(NOW, 50));
        assert_eq!(refreshed.status.lost, None);
        let error = refreshed.history_error.expect("a message").to_string();
        let says = "the file with averages of the last day was damaged and starts again: ";
        assert!(error.starts_with(says), "{error}");
        assert_eq!(cpu(&refreshed.history.unwrap()), [1234, 50]);
        assert_eq!(average(&detailed(&store)), Some((50, 1)));
        assert_eq!(refresh(&store, works(NOW, 40)).history_error, None);
    }

    let newer = good.replace(r#""major":1"#, r#""major":2"#);
    fs::write(root.join(AVERAGES), &newer).unwrap();
    let refreshed = refresh(&store, works(NOW, 9000));
    let error = refreshed.history_error.unwrap();
    assert_eq!(error.code, ErrorCode::UnsupportedVersion);
    assert_eq!(cpu(&refreshed.history.unwrap()), [1234, 9000]);
    assert_eq!(fs::read_to_string(root.join(AVERAGES)).unwrap(), newer);

    // Damage of the day leaves nothing to compare the averages with.
    fs::write(root.join(AVERAGES), &good).unwrap();
    fs::write(root.join(FILE), "nonsense").unwrap();
    assert!(status::detailed(&store, None, || NOW).is_err());
    let error = refresh(&store, works(NOW, 10)).history_error.unwrap();
    assert!(
        error
            .to_string()
            .contains("history of the last day was damaged")
    );
    assert_eq!(average(&detailed(&store)), Some((10, 1)));
}

#[test]
fn why_a_value_is_missing_stays_known_after_the_next_success() {
    let (_scratch, root, store) = empty_store();
    let (now, other) = (clock(), id(1));
    let silent = Error::new(ErrorCode::NotReachable, "it is off");
    for (ago, error) in [(3 * STEP, Some(&silent)), (2, Some(&silent)), (1, None)] {
        let mut attempt = works(now - ago, 1000);
        if let Some(error) = error {
            (attempt.cpu, attempt.disk) = (Err(error.clone()), Err(error.clone()));
        }
        status::refresh(&store, Some(&other), || attempt, || now).unwrap();
    }
    let known = status::stored(&store, Some(&other), || now).unwrap();
    assert!(!known.has_failure());
    let all = status::detailed(&store, Some(&other), || now).unwrap();
    let times: Vec<_> = all.failures.iter().map(|one| now - one.first_ms).collect();
    assert_eq!(times, [3 * STEP, 2]);
    let last = all.failures.last().unwrap();
    assert_eq!((last.cpu, last.memory, last.disk), (true, false, true));
    assert_eq!(last.error, silent);
    // This computer has none, and does not get those of another one.
    refresh(&store, works(NOW, 1));
    assert_eq!(detailed(&store).failures, []);

    status::refresh(&store, None, || broken(now - 3 * STEP), || now).unwrap();
    status::refresh(&store, None, || broken(now), || now).unwrap();
    let shown = text(&fleet(&root, &["--history"]));
    let says = "Failed measurements\n  CPU, memory, disk, first 45 min ago, last ";
    assert!(shown.contains(says), "{shown}");
    assert!(shown.contains(" s ago: the sensor is broken\n"), "{shown}");
}

#[test]
fn a_damaged_file_with_reasons_starts_again_at_any_attempt() {
    let (_scratch, root, store) = empty_store();
    let other = id(1);
    let file = "gaps/targets/t01.json";
    let refresh = |attempt: Attempt| {
        let now = attempt.at_ms;
        status::refresh(&store, Some(&other), || attempt, || now).unwrap()
    };
    // Nothing is missing, so nothing has to be stored.
    refresh(works(NOW, 1));
    assert!(!root.join(file).exists());
    refresh(broken(NOW + 1));
    let good = fs::read_to_string(root.join(file)).unwrap();
    assert_eq!(refresh(works(NOW + 2, 1)).history_error, None);
    assert_eq!(fs::read_to_string(root.join(file)).unwrap(), good);

    fs::write(root.join(file), "nonsense").unwrap();
    let error = status::detailed(&store, Some(&other), || NOW + 2).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidMessage);
    let error = refresh(works(NOW + 3, 1)).history_error.unwrap();
    let says = "the file with what failed in the last day was damaged and starts again: ";
    assert!(error.to_string().starts_with(says), "{error}");
    assert_eq!(refresh(works(NOW + 4, 1)).history_error, None);
    let shown = status::detailed(&store, Some(&other), || NOW + 4).unwrap();
    assert_eq!(shown.failures, []);

    let newer = good.replace(r#""major":1"#, r#""major":2"#);
    fs::write(root.join(file), &newer).unwrap();
    let error = refresh(broken(NOW + 5)).history_error.unwrap();
    assert_eq!(error.code, ErrorCode::UnsupportedVersion);
    assert_eq!(fs::read_to_string(root.join(file)).unwrap(), newer);

    // An older version paired again under this name, and forgot only what it knows.
    fs::write(root.join(file), &good).unwrap();
    fs::remove_file(root.join("history/targets/t01.json")).unwrap();
    fs::remove_file(root.join("averages/targets/t01.json")).unwrap();
    let shown = status::detailed(&store, Some(&other), || NOW + 6).unwrap();
    assert_eq!(shown.failures, []);
    // The new computer fails in the same quarter, and that brings back nothing of the old one.
    refresh(broken(NOW + 7));
    let shown = status::detailed(&store, Some(&other), || NOW + 8).unwrap();
    let times: Vec<_> = shown.failures.iter().map(|one| one.first_ms).collect();
    assert_eq!(times, [NOW + 7]);
    fs::write(root.join(file), &good).unwrap();
    let shown = status::detailed(&store, Some(&other), || NOW + 8).unwrap();
    assert_eq!(shown.failures, []);
}

const UNKEPT: &str = "The history of the last day did not get this measurement: ";

#[test]
fn a_history_of_a_newer_version_is_left_alone() {
    let (_scratch, root, store) = empty_store();
    let good = String::from_utf8(encode(&DayHistory::empty(NOW)).unwrap()).unwrap();
    let newer = good.replace(r#""major":1"#, r#""major":2"#);
    store.replace(FILE, newer.as_bytes()).unwrap();
    assert_eq!(
        code(status::history(&store, None)),
        ErrorCode::UnsupportedVersion
    );

    let refreshed = refresh(&store, works(NOW, 1234));
    assert_eq!(refreshed.history, None);
    let error = refreshed.history_error.unwrap();
    assert_eq!(error.code, ErrorCode::UnsupportedVersion);
    assert_eq!(refreshed.status.lost, None);
    let known = status::stored(&store, None, || NOW).unwrap();
    assert_eq!(known, refreshed.status);
    assert!(!known.is_empty() && !known.has_failure());

    let out = fleet(&root, &["--refresh"]);
    assert_eq!(out.status.code(), Some(0));
    let text = text(&out);
    assert!(text.contains("CPU: "), "{text}");
    assert!(text.contains(UNKEPT), "{text}");
    assert_eq!(fs::read(root.join(FILE)).unwrap(), newer.as_bytes());
}

#[test]
fn a_history_that_cannot_be_written_keeps_no_value_from_being_stored() {
    let (_scratch, root, store) = empty_store();
    fs::write(root.join("history"), "in the way").unwrap();
    let refreshed = refresh(&store, works(NOW, 1234));
    assert_eq!(refreshed.history, None);
    let error = refreshed.history_error.unwrap();
    assert_eq!(error.code, ErrorCode::UnsafeStorage);
    let known = status::stored(&store, None, || NOW).unwrap();
    assert_eq!(known, refreshed.status);
    assert!(!known.is_empty());
}

/// `fleet status --all` with this many other computers, `t00` and up. None of them
/// has a name that `ssh` could find, or a pairing.
fn overview(root: &Path, others: usize, args: &[&str]) -> Output {
    let mut text = "schema = 1\nowner = \"alice\"\n".to_owned();
    for number in 0..others {
        text += &format!(
            "\n[targets.t{number:02}]\nplatform = \"linux-x86_64\"\ntransport = \"ssh\"\n\
             ssh = \"example\"\nfleet = \"/opt/fleet\"\n"
        );
    }
    let path = root.parent().unwrap().join("fleet.toml");
    fs::write(&path, text).unwrap();
    fs::write(path.with_file_name("fleet.lock"), "schema = 1\n").unwrap();
    let all = ["--all", "--config", path.to_str().unwrap()];
    fleet(root, &[&all, args].concat())
}

fn id(number: usize) -> TargetId {
    format!("t{number:02}").parse().unwrap()
}

/// The history of this computer in the document, as other programs see it.
fn shown(computer: &Computer) -> Value {
    serde_json::to_value(computer).unwrap()["history"].clone()
}

#[test]
fn all_computers_are_shown_with_their_last_day() {
    let (_scratch, root, store) = empty_store();
    let now = clock();
    let attempt = |number: usize, attempt: Attempt| {
        status::refresh(&store, Some(&id(number)), || attempt, clock).unwrap();
    };
    attempt(0, broken(now));
    attempt(1, works(now - 5 * 4 * STEP, 9900));
    let partly = Attempt {
        cpu: broken(now).cpu,
        ..works(now, 0)
    };
    attempt(1, partly);
    // Of `t02` and of this computer nothing is known. That of `t03` is damaged, and
    // `t04` has one of a newer version.
    for (number, contents) in [(3, "{"), (4, NEWER)] {
        attempt(number, works(now, 5000));
        let file = format!("history/targets/{}.json", id(number));
        fs::write(root.join(file), contents).unwrap();
    }

    let out = overview(&root, 5, &["--json"]);
    assert_eq!(out.status.code(), Some(0));
    let all: Overview = decode(&out.stdout).unwrap();
    let [here, failed, partly, never, damaged, newer] = &all.computers[..] else {
        panic!("{all:?}")
    };
    for computer in &all.computers[..4] {
        let history = shown(computer);
        assert_eq!(history["start_ms"], (all.now_ms / STEP - 95) * STEP);
        assert_eq!((&computer.error, &computer.history_error), (&None, &None));
    }
    let has = |computer: &Computer, name: &str| {
        let history = shown(computer);
        let steps = history[name].as_array().unwrap().iter();
        steps.filter(|v| !v.is_null() && **v != false).count()
    };
    let names = ["cpu", "memory", "disk", "failed"];
    for (computer, expected) in [
        (here, [0, 0, 0, 0]),
        (never, [0, 0, 0, 0]),
        (failed, [0, 0, 0, 1]),
        (partly, [1, 2, 2, 1]),
    ] {
        assert_eq!(names.map(|name| has(computer, name)), expected);
    }
    for (computer, code) in [
        (damaged, ErrorCode::InvalidMessage),
        (newer, ErrorCode::UnsupportedVersion),
    ] {
        assert_eq!(shown(computer), Value::Null);
        assert_eq!(computer.history_error.as_ref().unwrap().code, code);
        assert_eq!(computer.error, None);
        assert!(computer.cpu.reading.last_good.is_some());
    }

    let text = text(&overview(&root, 5, &[]));
    // The characters behind the values of one computer.
    let lines = |name: &str| {
        let block = text.split(&format!("\n{name}\n")).nth(1).unwrap();
        let values = block.lines().filter(|line| !line.starts_with("    "));
        let last = |line: &str| line.rsplit(' ').next().unwrap().to_owned();
        values.take(3).map(last).collect::<Vec<_>>()
    };
    let hour = |ago: usize, then: char, now: char| {
        let dots = |count| "·".repeat(count);
        format!("{}{then}{}{now}", dots(23 - ago), dots(ago - 1))
    };
    assert_eq!(lines("t00"), vec![hour(5, '·', 'x'); 3], "{text}");
    let expected = [hour(5, '█', 'x'), hour(5, '▃', '▃'), hour(5, '▃', '▃')];
    assert_eq!(lines("t01"), expected, "{text}");
    assert!(text.contains("t02\n  not measured yet\n"), "{text}");
    assert_eq!(text.matches("Last 24 hours").count(), 1, "{text}");
    assert_eq!(
        text.matches("\n  Cannot use the stored history/").count(),
        2
    );
}

const NEWER: &str = r#"{"data":{},"schema":"fleet.history","version":{"major":2,"minor":0}}"#;

#[test]
fn the_last_day_starts_at_the_same_place_for_large_disks() {
    let (_scratch, root, store) = empty_store();
    let now = clock();
    let gib = |used: u64, total: u64| Usage::new(used << 30, total << 30);
    let large = |at| Attempt {
        memory: gib(1000, 2000),
        disk: gib(10_240, 20_480),
        ..works(at, 10_000)
    };
    // One with old values, one with new ones, and one with more than any disk has.
    let absurd = Attempt {
        disk: gib(8_000_000, 8_000_000),
        ..large(now - 4 * STEP)
    };
    for (number, attempt) in [large(now - 4 * STEP), large(now), absurd]
        .into_iter()
        .enumerate()
    {
        status::refresh(&store, Some(&id(number)), || attempt, clock).unwrap();
    }
    let text = text(&overview(&root, 3, &[]));
    let lines: Vec<_> = text.lines().filter(|line| line.contains('·')).collect();
    // The last one is what the characters mean.
    assert_eq!(lines.len(), 10, "{text}");
    for (number, line) in lines[..8].iter().enumerate() {
        let (value, day) = line.split_at(line.find(['·', '▄', '▅', '█']).unwrap());
        assert_eq!((value.len(), day.chars().count()), (49, 24), "{text}");
        let is_new = (3..6).contains(&number);
        assert_eq!(value.ends_with(" OLD  "), !is_new, "{text}");
    }
    let old = "  Disk    10240.0 of 20480.0 GiB (50.0%)    OLD  ·";
    assert!(lines[2].starts_with(old), "{text}");
    let absurd = "  Disk    8000000.0 of 8000000.0 GiB (100.0%) OLD  ·";
    assert!(lines[8].starts_with(absurd), "{text}");
}

#[test]
fn without_any_measurement_there_is_no_legend() {
    let (_scratch, root, _store) = empty_store();
    let text = text(&overview(&root, 1, &[]));
    assert!(text.contains("not measured yet") && !text.contains("Last 24 hours"));
}

#[test]
fn a_refresh_of_all_tells_what_happened_to_the_history() {
    let (_scratch, root, store) = empty_store();
    store.replace(FILE, b"nonsense").unwrap();
    let ask = || {
        let out = overview(&root, 0, &["--refresh", "--json"]);
        let mut all: Overview = decode(&out.stdout).unwrap();
        (out.status.code(), all.computers.remove(0))
    };
    let (exit, one) = ask();
    assert_eq!((exit, &one.error, &one.lost), (Some(0), &None, &None));
    let error = one.history_error.unwrap();
    assert!(error.to_string().contains("starts again: "), "{error}");
    assert!(!cpu(one.history.as_ref().unwrap()).is_empty());

    fs::write(root.join(FILE), NEWER).unwrap();
    let (exit, one) = ask();
    // Every value was measured, so this is no failure.
    assert_eq!((exit, &one.error, &one.history), (Some(0), &None, &None));
    let error = one.history_error.unwrap();
    assert_eq!(error.code, ErrorCode::UnsupportedVersion);
    assert!(one.cpu.reading.last_good.is_some() && one.cpu.is_current);
    assert_eq!(fs::read_to_string(root.join(FILE)).unwrap(), NEWER);

    let text = text(&overview(&root, 0, &["--refresh"]));
    let says = "\n  The history of the last day did not get this measurement: ";
    assert_eq!(text.matches(says).count(), 1, "{text}");
}

/// As many computers as a configuration can have, with the largest histories and
/// failures that say as much as they can.
#[test]
fn a_hundred_full_histories_with_long_errors_fit_in_one_document() {
    let (_scratch, root, store) = empty_store();
    let now = clock();
    let full = |at| Attempt {
        memory: Usage::new(1, 1),
        disk: Usage::new(1, 1),
        ..works(at, 10_000)
    };
    let mut history = DayHistory::empty(now);
    let mut known = Observation::NEVER;
    for ago in (0..96).rev() {
        history.record(&full(now - ago * STEP), now);
        known.record(full(now - ago * STEP), now);
    }
    // Four bytes for each character.
    let long = |name: &str| {
        Error::new(
            ErrorCode::NotReachable,
            name.to_owned() + &"💾".repeat(2000),
        )
    };
    known.record(
        Attempt {
            at_ms: now + 1,
            cpu: Err(long("cpu")),
            memory: Err(long("memory")),
            disk: Err(long("disk")),
        },
        now + 1,
    );
    let (values, day) = (encode(&known).unwrap(), encode(&history).unwrap());
    // The message about this one repeats the name of the field.
    let damaged = String::from_utf8(day.clone()).unwrap();
    let damaged = damaged.replacen('{', &format!(r#"{{"{}":1,"#, "💾".repeat(2000)), 1);
    store.replace("status/this-computer.json", &values).unwrap();
    store.replace(FILE, &day).unwrap();
    for number in 0..100 {
        let file = format!("targets/{}.json", id(number));
        store.replace(&format!("status/{file}"), &values).unwrap();
        let day = if number == 0 {
            damaged.as_bytes()
        } else {
            &day
        };
        store.replace(&format!("history/{file}"), day).unwrap();
    }
    let out = overview(&root, 100, &["--json"]);
    assert_eq!(out.status.code(), Some(0));
    // This also counts the bytes and the values.
    let mut all: Overview = decode(&out.stdout).unwrap();
    assert_eq!(all.computers.len(), 101);
    let is_cut = |error: &Error| {
        let message = error.to_string();
        message.ends_with("💾…") && message.chars().count() == 300
    };
    let long_day = all.computers[1].history_error.clone().unwrap();
    assert!(is_cut(&long_day), "{long_day}");
    for (number, one) in all.computers.iter().enumerate() {
        let day = (number != 1).then(|| history.moved_to(all.now_ms));
        assert_eq!(
            (&one.history, one.history_error.is_some()),
            (&day, number == 1)
        );
        assert!(day.is_none_or(|day| cpu(&day).len() >= 95));
        let failure = one.disk.reading.failure.as_ref().unwrap();
        let message = failure.error.to_string();
        assert!(message.starts_with("disk💾") && is_cut(&failure.error));
    }
    // A refresh can add two more to each: lost values, and a new history.
    for one in &mut all.computers {
        one.history = Some(history.moved_to(all.now_ms));
        let short = one.disk.reading.failure.as_ref().unwrap().error.clone();
        (one.lost, one.history_error) = (Some(short), Some(long_day.clone()));
    }
    encode(&all).unwrap();
}

/// What is shown is what is stored, and the message tells which of the two it is.
#[test]
fn a_history_that_can_only_be_read_stays_as_it_is() {
    let (_scratch, root, store) = empty_store();
    let folder = |mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        fs::set_permissions(root.join("history"), mode).unwrap();
    };
    refresh(&store, works(NOW, 1));
    folder(0o500);
    let refreshed = refresh(&store, works(NOW, 2));
    assert_eq!(refreshed.history, Some(stored(&store)));
    assert_eq!(cpu(&stored(&store)), [1]);
    let error = refreshed.history_error.unwrap().to_string();
    assert!(error.contains("did not get this measurement: "), "{error}");

    fs::write(root.join(FILE), "nonsense").unwrap();
    let refreshed = refresh(&store, works(NOW, 2));
    folder(0o700);
    assert_eq!(refreshed.history, None);
    let error = refreshed.history_error.unwrap().to_string();
    let says = "was damaged, and a new one could not be stored: ";
    assert!(error.contains(says), "{error}");
    assert_eq!(fs::read(root.join(FILE)).unwrap(), b"nonsense");
}

/// What other processes do for the tests below.
#[test]
fn other_process() {
    let Some((job, store)) = job() else { return };
    match job.split_once(' ') {
        // Every second step of the day, with the number of the step as its value.
        Some(("refresh", first)) => {
            for step in (first.parse().unwrap()..96).step_by(2) {
                let at = NOW - (95 - step) * STEP;
                assert_eq!(refresh(&store, works(at, step as u16)).history_error, None);
            }
        }
        _ => {
            assert_eq!(refresh(&store, works(NOW, 2)).history_error, None);
        }
    }
}

#[test]
fn two_processes_that_refresh_at_the_same_time_both_count() {
    let (_scratch, root, store) = empty_store();
    let both = ["refresh 0", "refresh 1"].map(|job| process(job, &root).spawn().unwrap());
    for mut one in both {
        assert!(one.wait().unwrap().success());
    }
    assert_eq!(cpu(&stored(&store)), (0..96).collect::<Vec<_>>());
    // 0 to 95, each of them once.
    assert_eq!(average(&detailed(&store)), Some((47, 96)));
}

/// Otherwise a refresh of a hundred computers takes seconds longer. Two refreshes of
/// the same one still have to wait for each other.
#[test]
fn storing_one_computer_does_not_wait_for_another() {
    let (_scratch, root, store) = empty_store();
    let other = Store::open(&root).unwrap();
    let one = Some(id(1));
    let clock = || {
        // Now the first one holds its lock.
        let busy = |name: &str| other.try_lock(name).err().map(|e| e.code);
        assert_eq!(busy(&format!("status-{}", id(1))), Some(ErrorCode::Busy));
        for target in [None, Some(id(2))] {
            status::refresh(&other, target.as_ref(), || works(NOW, 2), || NOW).unwrap();
        }
        NOW
    };
    status::refresh(&store, one.as_ref(), || works(NOW, 1), clock).unwrap();
    for (target, value) in [(one, 1), (None, 2), (Some(id(2)), 2)] {
        let history = status::history(&store, target.as_ref()).unwrap();
        assert_eq!(cpu(&history), [value]);
    }
}

/// The most that these files of one computer can hold. The reasons of one step rarely differ, so
/// that is with one for each.
const MOST: usize = 2600;
const MOST_AVERAGES: usize = 20_000;
#[cfg(feature = "crash-test")]
const MOST_GAPS: usize = 20_000;

#[test]
fn the_files_have_a_fixed_most_size() {
    let mut history = DayHistory::empty(NOW);
    let mut averages = Averages::empty(NOW);
    let (mut sizes, mut others) = (BTreeSet::new(), BTreeSet::new());
    for number in 0..10_000 {
        let now = NOW + number * STEP / 40;
        let mut attempt = works(now, 10_000);
        attempt.memory = Usage::new(1, 1);
        attempt.disk = Usage::new(1, 1);
        history.record(&attempt, now);
        sizes.insert(encode(&history).unwrap().len());
        averages.record(&attempt, now);
        // The last hour has most when every minute has something, as at the end.
        if number.is_multiple_of(100) || number >= 9_900 {
            others.insert(encode(&averages).unwrap().len());
        }
    }
    assert!(*others.last().unwrap() <= MOST_AVERAGES, "{others:?}");
    assert!(*sizes.last().unwrap() <= MOST, "{:?}", sizes.last());
    assert_eq!(cpu(&history).len(), 96);
}

#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    #[test]
    fn a_refresh_that_is_killed_leaves_values_and_history_old_or_new() {
        let (old, new) = (vec![1], vec![1, 2]);
        support::interrupt_at_every_point(
            "once",
            // Four files. Each one is flushed itself, and so are its folder and the
            // one above it.
            20,
            12,
            0,
            |store| {
                refresh(store, works(NOW - STEP, 1));
            },
            |_, store, _| {
                let known = status::stored(store, None, || NOW).unwrap();
                let value = known.cpu.reading.last_good.unwrap().value;
                let history = cpu(&stored(store));
                assert!([1, 2].contains(&u16::from(value)));
                assert!(history == old || history == new, "{history:?}");
                // The values come first.
                assert!(u16::from(value) == 2 || history == old, "{history:?}");
                // And the averages last.
                let counted = average(&detailed(store));
                assert!([Some((1, 1)), Some((1, 2))].contains(&counted));
                assert!(counted == Some((1, 1)) || history == new, "{counted:?}");
                let next = refresh(store, works(NOW, 3));
                assert_eq!((next.status.lost, next.history_error), (None, None));
                assert_eq!(cpu(&next.history.unwrap()), [1, 3]);
            },
        );
    }

    /// The new file is there, but nobody knows whether it stays.
    #[test]
    fn a_history_that_may_not_survive_says_so_and_still_tells_of_the_damage() {
        let (_scratch, root, store) = empty_store();
        refresh(&store, works(NOW, 1));
        let last_flush_fails = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
            command.args(["status", "--refresh"]).env_clear();
            command
                .env("HOME", &root)
                .env("FLEET_HOME", &root)
                .env("FLEET_NO_FLUSH", "1")
                .env("FLEET_FAST_MEASURE", "1");
            let out = command.env("FLEET_FAIL_AT", "6").output().unwrap();
            assert_eq!(out.status.code(), Some(0), "{out:?}");
            text(&out)
        };
        let said = last_flush_fails();
        assert!(said.contains("may lose this measurement: "), "{said}");
        fs::write(root.join(FILE), "nonsense").unwrap();
        let said = last_flush_fails();
        let says = "was damaged and starts again, which may not survive a loss of power: ";
        assert!(said.contains(says) && said.contains(FILE), "{said}");
        // The program used the real time.
        let history = status::history(&store, None).unwrap();
        assert_eq!(cpu(&history).len(), 1);
    }

    #[test]
    fn ten_thousand_refreshes_keep_the_file_small() {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let (_scratch, root, store) = empty_store();
        // `the_files_have_a_fixed_most_size` already runs 10,000 in-memory records;
        // 300 on-disk refreshes across >3 full day rollovers prove bounded size and cleanup.
        let (count, stride) = if std::env::var_os("FLEET_TEST_ALL").is_some() {
            (10_000, STEP / 40)
        } else {
            (300, STEP / 2)
        };
        for number in 0..count {
            let at = NOW + number * stride;
            let attempt = match number % 3 {
                0 => broken(at),
                _ => works(at, 10_000),
            };
            assert_eq!(refresh(&store, attempt).history_error, None);
        }
        assert!(fs::metadata(root.join(FILE)).unwrap().len() <= MOST as u64);
        let averages = fs::metadata(root.join(AVERAGES)).unwrap().len();
        assert!(averages <= MOST_AVERAGES as u64, "{averages}");
        let files = |folder: &str| fs::read_dir(root.join(folder)).unwrap().count();
        let gaps = fs::metadata(root.join(GAPS)).unwrap().len();
        assert!(gaps <= MOST_GAPS as u64, "{gaps}");
        assert_eq!(["history", "status", "averages", "gaps"].map(files), [1; 4]);
    }
}
