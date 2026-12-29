//! `fleet monitor`: that the system measures this computer by itself. Scripts stand for
//! the programs of the system, so nothing here changes what this computer starts.
#![cfg(feature = "crash-test")]

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::failure::{Began, Failure};
use fleet::monitor::{Monitor, MonitorOutcome, MonitorRun, MonitorState};
use tempfile::TempDir;

/// Remembers in its own folder what it was given. `nobody` is a user without a session,
/// and `refuses` makes the start fail. After `leaves` it fails because the user logs out in
/// the middle. With `silent` it says nothing any more about a job that it has. `elsewhere`
/// has the file of a job that something else made.
const LAUNCHCTL: &str = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 9
echo "$*" >>calls
[ ! -e nobody ] || { echo "Could not find domain for user gui" >&2; exit 112; }
case $1 in
print) [ -e loaded ] || { echo "Could not find service in domain" >&2; exit 113; }
    [ ! -e silent ] || { echo "Input/output error" >&2; exit 5; }
    echo "gui/501/fleet-core.monitor = {"; printf '\tpath = '
    cat elsewhere 2>/dev/null || echo "$HOME/Library/LaunchAgents/fleet-core.monitor.plist" ;;
enable) ;;
bootstrap) [ ! -e leaves ] || { : >nobody; echo "Could not find domain for" >&2; exit 112; }
    [ ! -e refuses ] || { echo "Bootstrap failed: 5" >&2; exit 5; }
    [ ! -e loaded ] || exit 5
    [ -f "$3" ] && : >loaded ;;
bootout) rm loaded; echo "Operation now in progress" >&2; exit 36 ;;
*) exit 9 ;;
esac
"#;

const SYSTEMCTL: &str = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 9
echo "$*" >>calls
[ "$XDG_RUNTIME_DIR" = "$PWD" ] || exit 9
[ ! -e nobody ] || { echo "Failed to connect to bus" >&2; exit 1; }
[ "$1" = --user ] || exit 9
units=$HOME/.config/systemd/user
link=$units/timers.target.wants/fleet-monitor.timer
[ ! -e silent ] || [ ! -e loaded ] || { echo "Connection timed out" >&2; exit 1; }
case $2 in
show) case $3 in *FragmentPath)
        if [ -e elsewhere ]; then echo "FragmentPath=$(cat elsewhere)"
        elif [ -f "$units/$4" ]; then echo "FragmentPath=$units/$4"
        else echo FragmentPath=; fi; exit ;; esac
    case $3 in *UnitFileState) if [ -f "$units/fleet-monitor.timer" ] && [ -L "$link" ] || [ -e enabled ]; then echo UnitFileState=enabled
        else echo UnitFileState=; fi; exit ;; esac
    if [ -e loaded ] && [ "${4##*.}" = timer ]; then echo ActiveState=active
    else echo ActiveState=inactive; fi ;;
daemon-reload) rm -f enabled ;;
enable) [ "$3 $4" = "--now fleet-monitor.timer" ] || exit 9
    [ -f "$units/fleet-monitor.service" ] && [ -f "$units/fleet-monitor.timer" ] || exit 1
    mkdir -p "${link%/*}"; ln -sf "$units/fleet-monitor.timer" "$link"
    [ ! -e refuses ] || { echo "Job failed" >&2; exit 1; }
    : >loaded ;;
stop) rm -f loaded ;;
*) exit 9 ;;
esac
"#;

const LOGINCTL: &str = "#!/bin/sh\necho Linger=no\n";

struct Home(TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir().unwrap());
        fs::create_dir(home.path("system")).unwrap();
        for (name, text) in [
            ("launchctl", LAUNCHCTL),
            ("systemctl", SYSTEMCTL),
            ("loginctl", LOGINCTL),
        ] {
            let script = home.path("system").join(name);
            fs::write(&script, text).unwrap();
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        home
    }

    /// Without links in it, as the script sees its own folder.
    fn path(&self, path: &str) -> PathBuf {
        self.0.path().canonicalize().unwrap().join(path)
    }

    fn command(&self, program: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command
            .arg("monitor")
            .args(args)
            .env_clear()
            .env("HOME", self.path(""))
            .env("FLEET_HOME", self.path("state"))
            .env("FLEET_STAND_INS", self.path("system"))
            .env("FLEET_FAST_MEASURE", "1")
            .env("FLEET_NO_FLUSH", "1")
            .current_dir("/");
        command
    }

    fn fleet(&self, args: &[&str]) -> Output {
        let program = Path::new(env!("CARGO_BIN_EXE_fleet"));
        self.command(program, args).arg("--json").output().unwrap()
    }

    /// What it says, whatever the exit code.
    fn monitor(&self, args: &[&str]) -> Monitor {
        let out = self.fleet(args);
        let monitor: Monitor =
            decode(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {out:?}"));
        let is_fine = monitor.problem.is_none();
        assert_eq!(out.status.code(), Some(i32::from(!is_fine)), "{monitor:?}");
        monitor
    }

    fn fails(&self, args: &[&str]) -> ErrorCode {
        let out = self.fleet(args);
        let Failure { error, .. } =
            decode(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {out:?}"));
        assert_ne!(out.status.code(), Some(0));
        error.code
    }

    /// Lets the system behave in another way from now on.
    fn system(&self, how: &str) {
        fs::write(self.path("system").join(how), "").unwrap();
    }

    fn is_loaded(&self) -> bool {
        self.path("system/loaded").exists()
    }

    fn files(&self) -> Vec<PathBuf> {
        let files: &[&str] = if cfg!(target_os = "macos") {
            &["Library/LaunchAgents/fleet-core.monitor.plist"]
        } else {
            &[
                ".config/systemd/user/fleet-monitor.service",
                ".config/systemd/user/fleet-monitor.timer",
            ]
        };
        files.iter().map(|file| self.path(file)).collect()
    }

    /// Nothing that would start something is left.
    fn is_clean(&self) -> bool {
        let link = ".config/systemd/user/timers.target.wants/fleet-monitor.timer";
        !self.is_loaded()
            && !self.path(link).is_symlink()
            && self.files().iter().all(|file| !file.exists())
    }
}

#[test]
fn it_goes_on_and_off_again() {
    let home = Home::new();
    assert_eq!(home.monitor(&[]).state, MonitorState::Off);
    assert!(!home.path("state").exists(), "only looking makes nothing");

    let on = home.monitor(&["start"]);
    assert_eq!(on.state, MonitorState::On);
    let program = env!("CARGO_BIN_EXE_fleet");
    assert_eq!(on.program.as_deref(), Some(program));
    assert_eq!(on.needs_login, Some(true));
    assert!(home.is_loaded());
    let text = fs::read_to_string(&home.files()[0]).unwrap();
    let state = home.path("state");
    assert!(text.contains(state.to_str().unwrap()), "{text}");

    // Again, it has nothing to do, so it does not interrupt a measurement.
    let changes = || {
        let calls = fs::read_to_string(home.path("system/calls")).unwrap();
        let asks = |line: &&str| !line.contains("print") && !line.contains("show");
        calls.lines().filter(asks).count()
    };
    let before = changes();
    assert_eq!(home.monitor(&["start"]).state, MonitorState::On);
    assert_eq!(changes(), before);

    assert_eq!(home.monitor(&["stop"]).state, MonitorState::Off);
    assert!(home.is_clean());
    assert_eq!(home.monitor(&["stop"]).state, MonitorState::Off);
}

/// Compares with documents in `tests/client`, on which other programs rely.
#[test]
fn clients_can_rely_on_these_documents() {
    let home = Home::new();
    let is_promised = |name: &str, out: &Output| {
        let mut now: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let data = now["data"].as_object_mut().unwrap();
        if name == "monitor" {
            data["now_ms"] = 1.into();
            data["last_ms"] = 1.into();
            data["program"] = "/home/example/.local/bin/fleet".into();
        }
        let path = format!("{}/tests/client/{name}.json", env!("CARGO_MANIFEST_DIR"));
        let promised = fs::read(&path).unwrap_or_default();
        let promised: serde_json::Value = serde_json::from_slice(&promised).unwrap_or_default();
        let shown = serde_json::to_string_pretty(&now).unwrap();
        assert!(now == promised, "{path} is not:\n{shown}");
    };
    home.monitor(&["start"]);
    is_promised("monitor-run", &home.fleet(&["once"]));
    is_promised("monitor", &home.fleet(&[]));
}

#[test]
fn once_measures_unless_something_else_just_did() {
    let home = Home::new();
    let once = || {
        let out = home.fleet(&["once"]);
        assert!(out.status.success(), "{out:?}");
        decode::<MonitorRun>(&out.stdout).unwrap().outcome
    };
    assert_eq!(once(), MonitorOutcome::Measured);
    assert_eq!(once(), MonitorOutcome::Recent);
    let monitor = home.monitor(&[]);
    assert!(monitor.last_ms.is_some_and(|last| last <= monitor.now_ms));
    assert_eq!(
        monitor.state,
        MonitorState::Off,
        "measuring is not starting"
    );
}

#[test]
fn a_file_that_fleet_did_not_make_stays_as_it_is() {
    for place in 0..Home::new().files().len() {
        let home = Home::new();
        let file = &home.files()[place];
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let refused = || {
            assert_eq!(home.monitor(&[]).state, MonitorState::Foreign);
            for verb in ["start", "stop"] {
                let failure: Failure = decode(&home.fleet(&[verb]).stdout).unwrap();
                assert_eq!(failure, Failure::told(failure.error.clone()), "{verb}");
                assert_eq!(home.fails(&[verb]), ErrorCode::NotManaged);
            }
        };
        fs::write(file, "mine").unwrap();
        refused();
        assert_eq!(fs::read_to_string(file).unwrap(), "mine");

        fs::remove_file(file).unwrap();
        symlink("/dev/null", file).unwrap();
        refused();
        assert!(file.is_symlink());

        // One of Fleet that somebody changed belongs to that person now.
        fs::remove_file(file).unwrap();
        home.monitor(&["start"]);
        let text = fs::read_to_string(file).unwrap().replace("60", "61");
        let text = text.replace("oneshot", "simple");
        fs::write(file, &text).unwrap();
        refused();
        assert_eq!(fs::read_to_string(file).unwrap(), text);
        assert!(home.is_loaded());
    }
}

#[test]
fn a_job_with_this_name_from_elsewhere_is_left_alone() {
    let home = Home::new();
    let elsewhere = home.path("system/elsewhere");
    fs::write(&elsewhere, "/Library/Example/other").unwrap();
    home.system("loaded");
    assert_eq!(home.monitor(&[]).state, MonitorState::Foreign);
    assert_eq!(home.fails(&["start"]), ErrorCode::NotManaged);
    assert_eq!(home.fails(&["stop"]), ErrorCode::NotManaged);
    assert!(home.is_loaded());
    assert!(home.files().iter().all(|file| !file.exists()));
}

/// Two that use other state folders still have the same job.
#[test]
fn a_start_waits_for_another_one_of_this_user() {
    use rustix::fs::{FlockOperation, flock};
    let home = Home::new();
    let folder = fs::File::open(home.path("")).unwrap();
    flock(&folder, FlockOperation::LockExclusive).unwrap();
    let program = Path::new(env!("CARGO_BIN_EXE_fleet"));
    let mut start = home.command(program, &["start"]);
    let mut start = start.env("FLEET_HOME", home.path("other")).spawn().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(start.try_wait().unwrap().is_none());
    assert!(home.is_clean());
    drop(folder);
    assert!(start.wait().unwrap().success());
    assert!(home.is_loaded());
}

#[test]
fn a_start_that_fails_leaves_nothing_behind() {
    let home = Home::new();
    home.system("refuses");
    assert_eq!(home.fails(&["start"]), ErrorCode::Internal);
    assert!(home.is_clean());
    assert_eq!(home.monitor(&[]).state, MonitorState::Off);
    let action = |args: &[&str]| {
        let failure: Failure = decode(&home.fleet(args).stdout).unwrap();
        let action = failure.action.unwrap();
        (action.began, action.can_repeat)
    };
    assert_eq!(action(&["start"]), (Began::Unknown, true));
    assert_eq!(action(&["begin"]), (Began::No, true));
}

#[test]
fn a_missing_part_is_repaired_or_removed() {
    for action in ["start", "stop"] {
        for lost in ["file", "job"] {
            let home = Home::new();
            home.monitor(&["start"]);
            match lost {
                "file" => fs::remove_file(home.files().last().unwrap()).unwrap(),
                _ => fs::remove_file(home.path("system/loaded")).unwrap(),
            }
            let found = home.monitor(&[]);
            assert_eq!(found.state, MonitorState::Incomplete, "{lost}");
            let after = home.monitor(&[action]).state;
            match action {
                "start" => assert_eq!(after, MonitorState::On, "{lost}"),
                _ => assert!(after == MonitorState::Off && home.is_clean(), "{lost}"),
            }
        }
    }
}

/// Such as after a stop without a session that was interrupted.
#[cfg(target_os = "linux")]
#[test]
fn a_link_without_files_is_something_to_remove() {
    let home = Home::new();
    home.monitor(&["start"]);
    for file in home.files().into_iter().chain([home.path("system/loaded")]) {
        fs::remove_file(file).unwrap();
    }
    assert_eq!(home.monitor(&[]).state, MonitorState::Incomplete);
    assert_eq!(home.monitor(&["stop"]).state, MonitorState::Off);
    assert!(home.is_clean());
}

/// Such as a mask that somebody made.
#[cfg(target_os = "linux")]
#[test]
fn a_link_of_somebody_else_stays() {
    let home = Home::new();
    home.monitor(&["start"]);
    let link = home.path(".config/systemd/user/timers.target.wants/fleet-monitor.timer");
    fs::remove_file(&link).unwrap();
    symlink("/dev/null", &link).unwrap();
    assert_eq!(home.monitor(&["stop"]).state, MonitorState::Off);
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("/dev/null"));
    assert!(home.files().iter().all(|file| !file.exists()));
}

/// systemd keeps what it knew about files until it reads them again.
#[cfg(target_os = "linux")]
#[test]
fn files_that_somebody_deleted_do_not_block_a_start_or_a_stop() {
    let link = ".config/systemd/user/timers.target.wants/fleet-monitor.timer";
    for (action, knows) in [("start", true), ("stop", true), ("stop", false)] {
        let home = Home::new();
        home.monitor(&["start"]);
        for file in home.files().into_iter().chain([home.path(link)]) {
            fs::remove_file(file).unwrap();
        }
        if knows {
            home.system("enabled");
        }
        assert_eq!(home.monitor(&[]).state, MonitorState::Incomplete);
        let after = home.monitor(&[action]).state;
        match action {
            "start" => assert_eq!(after, MonitorState::On),
            _ => assert!(after == MonitorState::Off && home.is_clean()),
        }
    }
}

/// `systemctl` has no other word for this than an error, so there the session itself
/// has to be missing, and that is not something a script can stand for.
#[cfg(target_os = "macos")]
#[test]
fn without_a_login_it_does_not_start_but_can_be_removed() {
    let home = Home::new();
    home.system("nobody");
    assert_eq!(home.monitor(&[]).state, MonitorState::Off);
    assert_eq!(home.fails(&["start"]), ErrorCode::NotReachable);
    assert!(home.is_clean());

    let home = Home::new();
    home.system("leaves");
    assert_eq!(home.fails(&["start"]), ErrorCode::NotReachable);
    assert!(home.is_clean(), "the next login would start it");

    let home = Home::new();
    home.monitor(&["start"]);
    // The end of the session ended the job.
    fs::remove_file(home.path("system/loaded")).unwrap();
    home.system("nobody");
    assert_eq!(home.monitor(&[]).state, MonitorState::Unknown);
    assert_eq!(home.monitor(&["stop"]).state, MonitorState::Off);
    assert!(home.is_clean());
}

#[test]
fn a_program_that_is_gone_is_a_problem_that_a_start_solves() {
    let home = Home::new();
    let old = home.path("old-fleet");
    fs::copy(env!("CARGO_BIN_EXE_fleet"), &old).unwrap();
    assert!(home.command(&old, &["start"]).status().unwrap().success());
    fs::remove_file(&old).unwrap();
    let found = home.monitor(&[]);
    assert_eq!(found.state, MonitorState::On);
    assert_eq!(found.problem.unwrap().code, ErrorCode::MissingFile);

    let repaired = home.monitor(&["start"]);
    assert_eq!(repaired.problem, None);
    let program = env!("CARGO_BIN_EXE_fleet");
    assert_eq!(repaired.program.as_deref(), Some(program));
    assert!(home.is_loaded());
}

/// Killed at each step, the state says what is so, and both ways out work.
#[test]
fn crash_test_a_monitor_that_stopped_halfway_can_go_on_or_off() {
    let program = Path::new(env!("CARGO_BIN_EXE_fleet"));
    for (action, kills) in [("start", 8), ("stop", 4)] {
        let mut stops = 0;
        loop {
            let prepared = || {
                let home = Home::new();
                home.monitor(&["start"]);
                if action == "start" {
                    home.monitor(&["stop"]);
                }
                let mut command = home.command(program, &[action]);
                let out = command.env("FLEET_CRASH_AT", (stops + 1).to_string());
                (out.output().unwrap(), home)
            };
            let (out, home) = prepared();
            if out.status.signal() != Some(9) {
                assert!(out.status.success(), "{out:?}");
                break;
            }
            let at = String::from_utf8_lossy(&out.stderr).into_owned();
            let state = home.monitor(&[]).state;
            assert_ne!(state, MonitorState::Foreign, "{at}");
            assert_eq!(state == MonitorState::Off, home.is_clean(), "{at}");
            assert_eq!(home.monitor(&["start"]).state, MonitorState::On, "{at}");

            let (_, home) = prepared();
            assert_eq!(home.monitor(&["stop"]).state, MonitorState::Off, "{at}");
            assert!(home.is_clean(), "{at}");
            stops += 1;
        }
        assert!(stops >= kills, "{action} was only killed {stops} times");
    }
}

/// A second try would find what the first one did, and a loss of power can still undo it.
#[test]
fn crash_test_what_may_not_last_is_not_for_a_second_try() {
    let program = Path::new(env!("CARGO_BIN_EXE_fleet"));
    for (action, how) in [
        ("stop", None),
        ("start", Some("refuses")),
        ("start", Some("silent")),
    ] {
        let mut lost = 0;
        for flush in 1.. {
            let home = Home::new();
            match how {
                None => drop(home.monitor(&["start"])),
                Some(how) => home.system(how),
            }
            let mut command = home.command(program, &[action]);
            command.arg("--json");
            let out = command.env("FLEET_FAIL_AT", flush.to_string());
            let out = out.output().unwrap();
            let text = String::from_utf8_lossy(&out.stderr);
            if !text.contains("a flush failed") {
                break;
            }
            let failure: Failure = decode(&out.stdout).unwrap();
            let error = failure.error.to_string();
            let is_lost = error.contains("may not survive a loss of power");
            assert_eq!(
                is_lost,
                failure.error.code == ErrorCode::NotDurable,
                "{error}"
            );
            assert_eq!(failure.action.unwrap().can_repeat, !is_lost, "{error}");
            let is_left = action == "start" && home.files().iter().any(|file| file.exists());
            assert!(is_lost || !is_left, "{error}");
            lost += u32::from(is_lost);
        }
        assert!(lost > 0, "{action} {how:?}");
    }
}
