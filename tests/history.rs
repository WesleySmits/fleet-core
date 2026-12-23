//! The history of a day, stored next to the last values. What a history does with
//! attempts and time is tested in `src/model/history.rs`.

#[allow(dead_code)]
mod support;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::model::{Attempt, BasisPoints, DayHistory, Millis, TargetId, Usage};
use fleet::status::{self, Refreshed, Status};
use fleet::store::Store;
use serde_json::Value;
use support::{code, empty_store, job, process};

const FILE: &str = "history/this-computer.json";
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

/// The real program, in the state folder of a test.
fn fleet(root: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
    let command = command.arg("status").args(args).env_clear();
    let command = command.env("HOME", root).env("FLEET_HOME", root);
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
}

/// The most that the file of one computer can hold.
const MOST: usize = 2600;

#[test]
fn the_file_has_a_fixed_most_size() {
    let mut history = DayHistory::empty(NOW);
    let mut sizes = BTreeSet::new();
    for number in 0..10_000 {
        let now = NOW + number * STEP / 40;
        let mut attempt = works(now, 10_000);
        attempt.memory = Usage::new(1, 1);
        attempt.disk = Usage::new(1, 1);
        history.record(&attempt, now);
        sizes.insert(encode(&history).unwrap().len());
    }
    assert!(*sizes.last().unwrap() <= MOST, "{:?}", sizes.last());
    assert_eq!(cpu(&history).len(), 96);
}

#[cfg(feature = "crash-test")]
mod crash {
    use super::*;

    #[test]
    fn a_refresh_that_is_killed_leaves_values_and_history_old_or_new() {
        let (old, new) = (vec![1], vec![1, 2]);
        support::interrupt_at_every_point(
            "once",
            // Two files. Each one is flushed itself, and so are its folder and the
            // one above it.
            10,
            6,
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
            command.env("HOME", &root).env("FLEET_HOME", &root);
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
        for number in 0..10_000 {
            let at = NOW + number * STEP / 40;
            let attempt = match number % 3 {
                0 => broken(at),
                _ => works(at, 10_000),
            };
            assert_eq!(refresh(&store, attempt).history_error, None);
        }
        assert!(fs::metadata(root.join(FILE)).unwrap().len() <= MOST as u64);
        let files = |folder: &str| fs::read_dir(root.join(folder)).unwrap().count();
        assert_eq!([files("history"), files("status")], [1, 1]);
    }
}
