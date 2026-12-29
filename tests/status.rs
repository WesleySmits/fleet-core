use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::model::{Attempt, BasisPoints, Millis, Observation, Reading, Usage};
use fleet::status::{self, Status};
use fleet::store::Store;
use tempfile::TempDir;

const FILE: &str = "status/this-computer.json";

struct Home {
    scratch: TempDir,
}

impl Home {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        Self { scratch }
    }

    fn root(&self) -> PathBuf {
        self.scratch.path().join("fleet")
    }

    fn file(&self) -> PathBuf {
        self.root().join(FILE)
    }

    fn store(&self) -> Store {
        Store::open(&self.root()).unwrap()
    }

    /// The real program. Only the two variables decide which files it uses.
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
        command
            .arg("status")
            .args(args)
            .env_clear()
            .env("HOME", self.scratch.path())
            .env("FLEET_HOME", self.root())
            .current_dir("/");
        command
    }

    fn fleet(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Puts something else in the place of the stored file.
    fn write(&self, contents: &[u8]) {
        self.store().replace(FILE, contents).unwrap();
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

fn works(at_ms: Millis, cpu: u16) -> Attempt {
    Attempt {
        at_ms,
        cpu: BasisPoints::try_from(cpu),
        memory: Usage::new(4 << 30, 16 << 30),
        disk: Usage::new(100 << 30, 400 << 30),
    }
}

fn broken(at_ms: Millis) -> Attempt {
    let error = || Error::new(ErrorCode::Internal, "the sensor is broken");
    Attempt {
        at_ms,
        cpu: Err(error()),
        memory: Err(error()),
        disk: Err(error()),
    }
}

/// Measures with `attempt`, one millisecond before the clock is read again.
fn refresh(store: &Store, attempt: Attempt) -> Status {
    let now = attempt.at_ms + 1;
    status::refresh(store, None, || attempt, || now)
        .unwrap()
        .status
}

fn cpu(status: &Status) -> Option<(u16, Millis)> {
    let good = status.cpu.reading.last_good.as_ref()?;
    Some((good.value.into(), good.measured_at_ms))
}

fn cpu_failed_at(status: &Status) -> Option<Millis> {
    Some(status.cpu.reading.failure.as_ref()?.failed_at_ms)
}

#[test]
fn without_a_measurement_it_says_so_and_makes_nothing() {
    let home = Home::new();
    let out = home.fleet(&[]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("fleet status --refresh"));

    let out = home.fleet(&["--json"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(decode::<Status>(&out.stdout).unwrap().is_empty());
    assert_eq!(fs::read_dir(home.scratch.path()).unwrap().count(), 0);
}

#[test]
fn refresh_measures_this_computer_and_status_repeats_it() {
    let home = Home::new();
    let out = home.fleet(&["--refresh", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stdout(&out));
    let measured: Status = decode(&out.stdout).unwrap();
    assert!(!measured.has_failure() && !measured.is_empty());
    let memory = measured.memory.reading.last_good.as_ref().unwrap().value;
    assert!(memory.used_bytes() > 0 && memory.total_bytes() >= 1 << 30);

    let before = fs::read(home.file()).unwrap();
    let out = home.fleet(&["--json"]);
    assert_eq!(out.status.code(), Some(0));
    let repeated: Status = decode(&out.stdout).unwrap();
    assert_eq!(repeated.cpu.reading, measured.cpu.reading);
    assert_eq!(repeated.memory.reading, measured.memory.reading);
    assert_eq!(repeated.disk.reading, measured.disk.reading);
    assert!(repeated.cpu.age_ms >= measured.cpu.age_ms);

    let text = stdout(&home.fleet(&[]));
    for name in ["CPU: ", "Memory: ", "Disk: "] {
        assert!(text.contains(name), "{text}");
    }
    assert_eq!(fs::read(home.file()).unwrap(), before);
}

#[test]
fn one_failure_does_not_hide_the_other_values() {
    let home = Home::new();
    // Without HOME nobody knows which disk to look at.
    let refresh = |args: &[&str]| home.command(args).env_remove("HOME").output().unwrap();
    let out = refresh(&["--refresh"]);
    assert_eq!(out.status.code(), Some(1));
    let text = stdout(&out);
    assert!(
        text.contains("Disk: no value\n") && text.contains("HOME"),
        "{text}"
    );
    assert!(
        text.contains("CPU: ") && text.contains("Memory: "),
        "{text}"
    );
    assert_eq!(text.matches("failed").count(), 1, "{text}");

    // Showing what is stored is not a failure.
    let out = home.fleet(&[]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout(&out).matches("failed").count(), 1);
}

#[test]
fn a_failed_measurement_keeps_the_stored_value_and_its_time() {
    let home = Home::new();
    let store = home.store();
    refresh(&store, works(1000, 1234));

    let shown = refresh(&store, broken(2000));
    let stored = status::stored(&home.store(), None, || 2001).unwrap();
    assert_eq!(shown, stored);
    assert_eq!(cpu(&stored), Some((1234, 1000)));
    assert_eq!(cpu_failed_at(&stored), Some(2000));
    assert_eq!(stored.cpu.age_ms, Some(1001));
    assert_eq!(
        stored.memory.reading.last_good.unwrap().measured_at_ms,
        1000
    );
    assert_eq!(stored.disk.reading.last_good.unwrap().measured_at_ms, 1000);

    let text = stdout(&home.fleet(&[]));
    assert!(text.contains("CPU: 12.3% in use"), "{text}");
    assert!(
        text.contains("Memory: 4.0 of 16.0 GiB (25.0%) in use"),
        "{text}"
    );
    assert_eq!(text.matches("This value is old").count(), 3, "{text}");
    assert_eq!(text.matches("the sensor is broken").count(), 3, "{text}");

    let stored = refresh(&store, works(3000, 50));
    assert_eq!(
        (cpu(&stored), stored.has_failure()),
        (Some((50, 3000)), false)
    );
}

#[test]
fn a_slow_older_attempt_does_not_replace_a_newer_one() {
    let home = Home::new();
    let (slow, fast) = (home.store(), home.store());
    let measure = || {
        // Another process measures and stores in the meantime. It would wait
        // forever if this one already held the lock.
        refresh(&fast, works(2000, 22));
        works(1000, 11)
    };
    let shown = status::refresh(&slow, None, measure, || 2500)
        .unwrap()
        .status;
    assert_eq!(cpu(&shown), Some((22, 2000)));
    assert_eq!(
        cpu(&status::stored(&slow, None, || 2500).unwrap()),
        Some((22, 2000))
    );

    let failing = || {
        refresh(&fast, works(4000, 44));
        broken(3000)
    };
    let shown = status::refresh(&slow, None, failing, || 4500)
        .unwrap()
        .status;
    assert_eq!(
        (cpu(&shown), cpu_failed_at(&shown)),
        (Some((44, 4000)), None)
    );
}

#[test]
fn simultaneous_refreshes_lose_nothing() {
    let home = Home::new();
    let last = 40;
    std::thread::scope(|scope| {
        for first in 1..=4 {
            let store = home.store();
            scope.spawn(move || {
                for at in (first..=last).step_by(4) {
                    let attempt = if at == last {
                        broken(at)
                    } else {
                        works(at, at as u16)
                    };
                    status::refresh(&store, None, || attempt, || 100).unwrap();
                }
            });
        }
    });
    let stored = status::stored(&home.store(), None, || 100).unwrap();
    assert_eq!(
        (cpu(&stored), cpu_failed_at(&stored)),
        (Some((39, 39)), Some(40))
    );
}

#[test]
fn a_clock_that_was_set_back_gives_no_age_and_no_blockade() {
    let home = Home::new();
    let future = 1 << 50;
    refresh(&home.store(), works(future, 1));
    let out = home.fleet(&[]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("the clock was set back"));

    let out = home.fleet(&["--refresh", "--json"]);
    let status: Status = decode(&out.stdout).unwrap();
    assert!(cpu(&status).unwrap().1 < future);
    assert!(status.cpu.age_ms.is_some());
}

/// A valid document with one part replaced.
fn altered(from: &str, to: &str) -> Vec<u8> {
    let mut known = Observation {
        cpu: Reading::NEVER,
        memory: Reading::NEVER,
        disk: Reading::NEVER,
    };
    known.record(works(1000, 1234), 1000);
    let text = String::from_utf8(encode(&known).unwrap()).unwrap();
    assert!(text.contains(from), "{text}");
    text.replacen(from, to, 1).into_bytes()
}

#[test]
fn a_damaged_file_is_reported_and_replaced_only_by_a_new_measurement() {
    let too_large = vec![b' '; 2 * 1024 * 1024];
    let damaged = [
        (vec![], ErrorCode::InvalidMessage),
        (b"{\"data\":".to_vec(), ErrorCode::InvalidMessage),
        (altered("1234", "10001"), ErrorCode::InvalidMessage),
        // More memory in use than there is.
        (
            altered("\"used_bytes\":", "\"used_bytes\":9"),
            ErrorCode::InvalidMessage,
        ),
        (
            altered("fleet.observation", "fleet.other"),
            ErrorCode::UnexpectedSchema,
        ),
        (too_large, ErrorCode::MessageTooLarge),
    ];
    for (contents, code) in damaged {
        let home = Home::new();
        home.write(b"");
        fs::write(home.file(), &contents).unwrap();

        let out = home.fleet(&[]);
        assert_eq!(out.status.code(), Some(3), "{code}");
        assert!(out.stdout.is_empty());
        assert!(
            stderr(&out).contains("fleet status --refresh"),
            "{}",
            stderr(&out)
        );
        let Failure { error, .. } = decode(&home.fleet(&["--json"]).stdout).unwrap();
        assert_eq!(error.code, code);
        assert_eq!(fs::read(home.file()).unwrap(), contents);

        let status = refresh(&home.store(), works(2000, 7));
        assert_eq!(status.lost.as_ref().unwrap().code, code);
        assert_eq!(cpu(&status), Some((7, 2000)));
        assert_eq!(
            cpu(&status::stored(&home.store(), None, || 2001).unwrap()),
            Some((7, 2000))
        );
    }
}

#[test]
fn a_refresh_says_in_text_that_damaged_values_are_gone() {
    let home = Home::new();
    home.write(b"nonsense");
    let out = home.fleet(&["--refresh"]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(
        text.starts_with("The values from before are gone: "),
        "{text}"
    );
    assert!(text.contains("CPU: "), "{text}");
}

#[test]
fn a_file_from_a_newer_version_is_never_overwritten() {
    for newer in [
        altered(r#""major":1"#, r#""major":2"#),
        // A newer minor version, with a field that this program does not know.
        String::from_utf8(altered(r#""minor":0"#, r#""minor":1"#))
            .unwrap()
            .replacen(r#""data":{"#, r#""data":{"battery":null,"#, 1)
            .into_bytes(),
        altered(
            r#""version":{"major":1,"minor":0}"#,
            r#""signature":null,"version":{"major":1,"minor":1}"#,
        ),
    ] {
        let home = Home::new();
        home.write(&newer);
        for args in [&["--json"][..], &["--refresh", "--json"]] {
            let out = home.fleet(args);
            assert_eq!(out.status.code(), Some(3));
            let Failure { error, .. } = decode(&out.stdout).unwrap();
            assert_eq!(error.code, ErrorCode::UnsupportedVersion);
        }
        assert_eq!(fs::read(home.file()).unwrap(), newer);
    }
}

#[test]
fn a_file_that_cannot_be_read_now_is_not_called_damaged() {
    let home = Home::new();
    let good = altered("1234", "1235");
    home.write(&good);
    let chmod = |mode| {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        fs::set_permissions(home.file(), mode).unwrap();
    };
    chmod(0o000);
    for args in [&[][..], &["--refresh"]] {
        assert_eq!(home.fleet(args).status.code(), Some(1));
    }
    chmod(0o600);
    assert_eq!(fs::read(home.file()).unwrap(), good);
}

#[test]
fn the_clock_is_read_after_the_file_and_under_the_lock() {
    let home = Home::new();
    let (one, other) = (home.store(), home.store());
    let clock = || {
        assert_eq!(
            other.try_lock("status").err().unwrap().code,
            ErrorCode::Busy
        );
        1000
    };
    status::refresh(&one, None, || works(1000, 1), clock).unwrap();
    let clock = || {
        refresh(&other, works(2000, 2));
        1500
    };
    assert_eq!(
        cpu(&status::stored(&one, None, clock).unwrap()),
        Some((1, 1000))
    );
}

#[test]
fn an_unsafe_state_folder_is_refused_without_a_change() {
    let home = Home::new();
    let elsewhere = home.scratch.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, home.root()).unwrap();
    for args in [&[][..], &["--refresh"]] {
        assert_eq!(home.fleet(args).status.code(), Some(5));
    }
    assert!(is_empty(&elsewhere));
}

fn is_empty(folder: &Path) -> bool {
    fs::read_dir(folder).unwrap().next().is_none()
}

#[test]
fn unknown_options_are_refused() {
    let home = Home::new();
    for args in [&["--refresh", "--refresh"][..], &["--now"], &["desk"]] {
        assert_eq!(home.fleet(args).status.code(), Some(2), "{args:?}");
    }
    assert!(is_empty(home.scratch.path()));
}
