//! The measurement of `benches/limits.rs` has to be able to fail. Here it gets
//! programs that are too slow or wrong. Nothing here says how fast Fleet is.

include!("../benches/limits.rs");

/// The measurement, in a process of its own, for the tests below.
#[test]
fn other_process() {
    // The connection of `ssh` is this program again, also for a measurement.
    route::perform();
    if let Ok(row) = std::env::var("TEST_LIMITS") {
        std::process::exit(run(["--bench".into(), row].into_iter()));
    }
}

/// Measures one row of a program that this script makes of the real one.
fn measured(row: &str, script: &str) -> (Option<i32>, String) {
    let world = World::new();
    let wrapper = world.path("wrapper");
    let fleet = env!("CARGO_BIN_EXE_fleet");
    fs::write(&wrapper, format!("#!/bin/sh\nfleet='{fleet}'\n{script}\n")).unwrap();
    world::chmod(&wrapper, 0o755);
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["other_process", "--exact", "--nocapture"])
        .env("TEST_LIMITS", row)
        .env("FLEET_PROGRAM", &wrapper)
        .output()
        .unwrap();
    let text = world::stdout(&out) + &world::stderr(&out);
    (out.status.code(), text)
}

#[test]
fn a_slow_program_breaks_the_limit_by_name() {
    // Only one in ten is slow, and that is enough.
    let script = "calls=\"$HOME/calls\"; echo >>\"$calls\"
        case $(/usr/bin/wc -l <\"$calls\") in *0) /bin/sleep 0.08;; esac
        exec \"$fleet\" \"$@\"";
    let (exit, text) = measured("B1", script);
    assert_eq!(exit, Some(1), "{text}");
    let line = text.lines().find(|line| line.starts_with("BROKEN"));
    let line = line.unwrap_or_else(|| panic!("{text}"));
    assert!(
        line.starts_with("BROKEN B1, stored status: P95 is "),
        "{line}"
    );
    assert!(line.ends_with(" ms, allowed is 75.0 ms"), "{line}");
    assert!(!text.contains("B2"), "{text}");
}

/// This program has to be refused for this row, however fast it is.
fn is_refused(row: &str, script: &str, why: &str) {
    let (exit, text) = measured(row, script);
    assert_eq!(exit, Some(1), "{script}: {text}");
    assert!(text.contains(why), "{script}: {text}");
    let line = format!("BROKEN {row}: wrong, see the message above");
    assert!(text.contains(&line), "{script}: {text}");
}

#[test]
fn a_wrong_answer_is_never_fast() {
    // Another number than was measured.
    let status = r#"case $* in 'status --json') "$fleet" "$@" | /usr/bin/sed 's/used_bytes":[0-9]*/used_bytes":1/';;
        *) exec "$fleet" "$@";; esac"#;
    is_refused("B1", status, "assertion");
    is_refused("B2", "echo '{}'", "expected a fleet.plan-answer");
    let both = r#""$fleet" "$@" | /usr/bin/sed 's/"is_here":true/"is_here":false/'"#;
    is_refused("B5", both, "is_here: false");
    // Other contents than the lock file has.
    let plan = r#""$fleet" "$@" | /usr/bin/sed 's/"after":"sha256:..../"after":"sha256:0000/g'"#;
    is_refused("B2", plan, "assertion");
}

#[test]
fn a_process_that_stays_is_found() {
    let left = "a process was left";
    is_refused("B1", r#"/bin/sleep 3 & exec "$fleet" "$@""#, left);
    // In a process group of its own.
    let apart = r#"case $1 in left) /bin/sleep 9; exit;; esac
        set -m; "$0" left </dev/null >/dev/null 2>&1 &
        exec "$fleet" "$@""#;
    is_refused("B1", apart, left);
}

#[test]
fn a_change_too_many_is_found() {
    let first = r#""$fleet" "$@"; exit=$?"#;
    let new_file = format!(r#"{first}; : >"$HOME/../skills/new"; exit $exit"#);
    is_refused("B2", &new_file, "assertion");
    // Only after a recovery. The kill has to reach the real program.
    let recovery = format!(r#"[ $1 = reconcile ] || exec "$fleet" "$@"; {new_file}"#);
    is_refused("recovery", &recovery, "assertion");
    // An owner record is written again.
    let owners = format!(r#"{first}; /usr/bin/touch "$FLEET_HOME"/owners/*; exit $exit"#);
    is_refused("B3", &owners, "assertion");
}

/// A value of a history is missing, a computer has the name of another one, or the
/// disk of the first or of the last computer has another value.
#[test]
fn a_history_that_is_not_whole_is_found() {
    for change in [
        r#"s/\("disk":{[^[]*"used_bytes":\)[0-9]*/\17/"#,
        r#"s/\(.*"disk":{[^[]*"used_bytes":\)[0-9]*/\17/"#,
        r#"s/"cpu":\[[0-9]*,/"cpu":[null,/"#,
        r#"s/computer-57/computer-58/"#,
    ] {
        let script = format!(
            r#"case $* in 'status --all --json') "$fleet" "$@" | /usr/bin/sed '{change}';;
            *) exec "$fleet" "$@";; esac"#
        );
        is_refused("B8", &script, "assertion");
    }
}

/// Reaching a limit is allowed, and one more is not. The number is which value,
/// from small to large, decides.
#[test]
fn every_limit_is_the_promised_one() {
    let (ms, kib) = (1000, 1024);
    for (row, runs, number, allowed) in [
        ("B1", 100, 95, 75 * ms),
        ("B2", 100, 50, 102 * ms),
        ("B2", 100, 95, 200 * ms),
        ("B3.run", 100, 95, 250 * ms),
        ("B3.select", 100, 95, 250 * ms),
        ("B3.large", 100, 95, 250 * ms),
        ("B4.time", 30, 29, 2000 * ms),
        ("B4.bytes", 30, 30, 128 * kib),
        ("B4.connections", 30, 30, 1),
        ("B5.fresh", 30, 29, 2500 * ms),
        ("B5.healthy", 10, 10, 2500 * ms),
        ("B5.silent", 10, 10, 5000 * ms),
        ("B7.status", 100, 100, 64 * kib * kib),
        ("B7.plan", 100, 100, 64 * kib * kib),
        ("B7.projects", 100, 100, 64 * kib * kib),
        ("B8.status", 100, 95, 150 * ms),
        ("B8.projects", 100, 95, 150 * ms),
        ("recovery", 30, 29, 1000 * ms),
    ] {
        let broken = |small: usize, value| {
            let mut values = vec![0; small];
            values.resize(runs, value);
            let mut broken = Vec::new();
            judge((row, values, String::new()), &mut broken);
            broken.len()
        };
        assert_eq!(broken(number - 1, allowed), 0, "{row}");
        assert_eq!(broken(number - 1, allowed + 1), 1, "{row}");
        assert_eq!(broken(number, allowed + 1), 0, "{row}");
    }
}
