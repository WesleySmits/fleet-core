use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use fleet::contract::MAX_MESSAGE_BYTES;
use fleet::error::ErrorCode;
use fleet::store::{Store, state_root};
use tempfile::TempDir;

const FILE: &str = "runs/a/000001.json";
const RACES: usize = 40;

/// Large enough to be written in several parts.
fn value(letter: u8) -> Vec<u8> {
    vec![letter; 200 * 1024]
}

fn empty_store() -> (TempDir, PathBuf, Store) {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("fleet");
    let store = Store::open(&root).unwrap();
    (scratch, root, store)
}

fn code<T>(result: Result<T, fleet::error::Error>) -> ErrorCode {
    result.err().expect("an error").code
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o7777
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// What another process does in the tests below, which start this test binary
/// again with a job. Without a job this test does nothing.
#[test]
fn other_process() {
    let Ok(job) = std::env::var("TEST_JOB") else {
        return;
    };
    let root = PathBuf::from(std::env::var_os("TEST_ROOT").unwrap());
    let store = Store::open(&root).unwrap();
    match job.as_str() {
        "create" => store.create(FILE, &value(b'n')).unwrap(),
        "replace" => store.replace(FILE, &value(b'n')).unwrap(),
        "all" => {
            store.create(FILE, b"x").unwrap();
            store.replace("status/desk.json", b"x").unwrap();
            drop(store.lock("store").unwrap());
        }
        "hold" => {
            let _lock = store.lock("store").unwrap();
            ready();
        }
        "sleep" => {
            let _lock = store.lock("store").unwrap();
            let mut child = Command::new("sleep")
                .arg("5")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            ready();
            child.wait().unwrap();
        }
        "race" => {
            ready();
            let me = std::process::id().to_string();
            // Both make the same new folders at about the same moment.
            for i in 0..20 {
                let path = format!("folders-{i}/{me}");
                store.create(&path, b"x").unwrap();
            }
            for i in 0..RACES {
                match store.create(&format!("race/{i}"), me.as_bytes()) {
                    Ok(()) => println!("\nwon {i}"),
                    Err(e) => assert_eq!(e.code, ErrorCode::AlreadyExists, "{e}"),
                }
            }
        }
        _ => panic!("unknown job {job}"),
    }
}

/// Tells the test that this process is ready and waits until the test closes
/// its input. That also happens when the test fails, so nothing stays behind.
fn ready() {
    println!("\nready");
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

/// `setup` runs in a shell first, for limits that a process passes on.
fn process(job: &str, root: &Path, setup: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(format!("{setup}\nexec \"$0\" \"$@\""))
        .arg(std::env::current_exe().unwrap())
        .args(["other_process", "--exact", "--nocapture"])
        .env("TEST_JOB", job)
        .env("TEST_ROOT", root)
        .env_remove("FLEET_CRASH_AT");
    command
}

/// Starts a process and waits until it says it is ready.
fn start(job: &str, root: &Path) -> (Child, BufReader<std::process::ChildStdout>) {
    let mut child = process(job, root, "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while line != "ready\n" {
        line.clear();
        assert_ne!(out.read_line(&mut line).unwrap(), 0, "the process stopped");
    }
    (child, out)
}

fn succeeded(out: &Output) {
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Runs a job again and again, each time killed one step later, until it
/// finishes. `prepare` makes the starting state and `check` judges what is
/// left; it returns whether the new value is there.
#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    fn kill_at_every_point(job: &str, prepare: impl Fn(&Path), check: impl Fn(&Path) -> bool) {
        use std::os::unix::process::ExitStatusExt;

        let (mut before, mut after) = (0, 0);
        for n in 1.. {
            let scratch = tempfile::tempdir().unwrap();
            // Two levels that do not exist, like ~/.local/state on a new system.
            let root = scratch.path().join("new/state/fleet");
            prepare(&root);
            let out = process(job, &root, "")
                .env("FLEET_CRASH_AT", n.to_string())
                .output()
                .unwrap();
            let new = check(&root);
            // Whatever was left behind must not stand in the way of a new attempt.
            let store = Store::open(&root).unwrap();
            match store.create(FILE, &value(b'n')) {
                Ok(()) => assert!(!new),
                Err(e) => assert_eq!(e.code, ErrorCode::AlreadyExists),
            }
            store.replace(FILE, &value(b'n')).unwrap();
            assert_eq!(store.read(FILE).unwrap(), Some(value(b'n')));
            assert_eq!(store.list("runs/a").unwrap(), ["000001.json"]);

            if out.status.signal() != Some(9) {
                succeeded(&out);
                assert!(new);
                break;
            }
            if new { after += 1 } else { before += 1 }
        }
        // At least one stop in every part of the file and on both sides of the rename.
        assert!(before >= 7 && after >= 2, "{before} before, {after} after");
    }

    #[test]
    fn a_killed_create_leaves_nothing_or_the_complete_file() {
        kill_at_every_point(
            "create",
            |_| {},
            |root| match Store::open(root).unwrap().read(FILE).unwrap() {
                None => false,
                Some(bytes) => {
                    assert_eq!(bytes, value(b'n'));
                    true
                }
            },
        );
    }

    #[test]
    fn a_killed_replace_leaves_the_complete_old_or_new_file() {
        kill_at_every_point(
            "replace",
            |root| {
                let store = Store::open(root).unwrap();
                store.create(FILE, &value(b'o')).unwrap();
            },
            |root| {
                let bytes = Store::open(root).unwrap().read(FILE).unwrap().unwrap();
                assert!(bytes == value(b'o') || bytes == value(b'n'));
                bytes == value(b'n')
            },
        );
    }
}

#[cfg(not(feature = "crash-test"))]
#[test]
fn without_the_feature_nothing_can_kill_the_program() {
    for n in 1..20 {
        let scratch = tempfile::tempdir().unwrap();
        let out = process("create", &scratch.path().join("fleet"), "")
            .env("FLEET_CRASH_AT", n.to_string())
            .output()
            .unwrap();
        succeeded(&out);
    }
}

#[test]
fn a_reader_never_sees_a_gap_or_a_mix_while_a_file_is_replaced() {
    let (_scratch, _, store) = empty_store();
    store.create(FILE, &value(b'a')).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            for i in 0..60 {
                store.replace(FILE, &value(b"ab"[i % 2])).unwrap();
            }
            done.store(true, Ordering::Release);
        });
        while !done.load(Ordering::Acquire) {
            let bytes = store.read(FILE).unwrap().expect("the file always exists");
            assert!(bytes == value(b'a') || bytes == value(b'b'));
        }
    });
}

#[test]
fn create_never_overwrites() {
    let (_scratch, root, store) = empty_store();
    store.create(FILE, b"first").unwrap();
    assert_eq!(
        code(store.create(FILE, b"second")),
        ErrorCode::AlreadyExists
    );
    assert_eq!(store.read(FILE).unwrap().unwrap(), b"first");
    assert_eq!(fs::read_dir(root.join("runs/a")).unwrap().count(), 1);

    symlink("nowhere", root.join("runs/a/link")).unwrap();
    assert_eq!(
        code(store.create("runs/a/link", b"x")),
        ErrorCode::AlreadyExists
    );
}

/// The system gives process numbers out again, so a killed process can have left
/// the very names that this one wants to use.
#[test]
fn temporary_files_of_an_earlier_process_are_skipped() {
    let (_scratch, root, store) = empty_store();
    let leftover = |i| root.join(format!(".tmp-{}-{i}", std::process::id()));
    for i in 0..500 {
        fs::write(leftover(i), "left behind").unwrap();
    }
    store.create("file", b"new").unwrap();
    assert_eq!(store.read("file").unwrap().unwrap(), b"new");
    for i in 0..500 {
        assert_eq!(fs::read(leftover(i)).unwrap(), b"left behind");
    }
}

#[test]
fn of_two_racing_processes_exactly_one_creates_each_file() {
    let (_scratch, root, store) = empty_store();
    let mut racers = [start("race", &root), start("race", &root)];
    for (child, _) in &mut racers {
        drop(child.stdin.take());
    }

    let mut winners = vec![None; RACES];
    for (mut child, out) in racers {
        for line in out.lines() {
            if let Some(i) = line.unwrap().strip_prefix("won ") {
                let previous = winners[i.parse::<usize>().unwrap()].replace(child.id());
                assert_eq!(previous, None, "both created file {i}");
            }
        }
        assert!(child.wait().unwrap().success());
    }
    for (i, winner) in winners.into_iter().enumerate() {
        let bytes = store.read(&format!("race/{i}")).unwrap().unwrap();
        assert_eq!(bytes, winner.expect("one wins").to_string().as_bytes());
    }
}

#[test]
fn a_lock_excludes_other_processes_until_its_holder_dies() {
    let (_scratch, root, store) = empty_store();
    let (mut holder, _out) = start("hold", &root);
    assert_eq!(code(store.try_lock("store")), ErrorCode::Busy);
    drop(store.try_lock("another").unwrap());

    std::thread::scope(|threads| {
        let waiting = threads.spawn(|| store.lock("store").map(drop));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!waiting.is_finished());
        holder.kill().unwrap();
        holder.wait().unwrap();
        waiting.join().unwrap().unwrap();
    });
}

#[test]
fn a_lock_can_be_taken_for_the_first_time_by_several_at_once() {
    let (_scratch, root, _) = empty_store();
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let store = Store::open(&root).unwrap();
                let take = |round| {
                    start.wait();
                    store.lock(&format!("round-{round}")).map(drop)
                };
                // Judged at the end: a thread that stops would block the others.
                let results: Vec<_> = (0..300).map(take).collect();
                assert_eq!(results.into_iter().find(Result::is_err), None);
            });
        }
    });
}

#[test]
fn a_lock_is_released_on_drop_and_its_file_stays() {
    let (_scratch, root, store) = empty_store();
    let lock = store.try_lock("store").unwrap();
    let file = fs::metadata(root.join(".lock-store")).unwrap().ino();
    assert_eq!(code(store.try_lock("store")), ErrorCode::Busy);
    drop(lock);
    let _lock = store.try_lock("store").unwrap();
    assert_eq!(fs::metadata(root.join(".lock-store")).unwrap().ino(), file);
}

/// Both ways to open a folder refuse it for the same reason.
fn refused(root: &Path) -> fleet::error::Error {
    let error = Store::open(root).err().expect("an error");
    assert_eq!(Store::open_existing(root).err(), Some(error.clone()));
    error
}

#[test]
fn opening_an_existing_root_makes_nothing() {
    let scratch = tempfile::tempdir().unwrap();
    for missing in ["fleet", "a/b/fleet"] {
        let root = scratch.path().join(missing);
        assert!(Store::open_existing(&root).unwrap().is_none());
    }
    assert_eq!(fs::read_dir(scratch.path()).unwrap().count(), 0);

    let root = scratch.path().join("fleet");
    Store::open(&root).unwrap().create(FILE, b"x").unwrap();
    let store = Store::open_existing(&root).unwrap().unwrap();
    assert_eq!(store.read(FILE).unwrap().unwrap(), b"x");
}

#[test]
fn a_pipe_in_place_of_a_lock_does_not_block() {
    let (_scratch, root, store) = empty_store();
    let pipe = root.join(".lock-store");
    assert!(
        Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    let (done, wait) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(store.try_lock("store").is_err()));
    let refused = wait.recv_timeout(std::time::Duration::from_secs(10));
    assert_eq!(refused, Ok(true));
}

#[test]
fn a_program_started_by_the_holder_does_not_keep_the_lock() {
    let (_scratch, root, store) = empty_store();
    let (mut holder, _out) = start("sleep", &root);
    assert_eq!(code(store.try_lock("store")), ErrorCode::Busy);
    holder.kill().unwrap();
    holder.wait().unwrap();
    assert!(store.try_lock("store").is_ok());
}

#[test]
fn flush_needs_a_real_folder() {
    let (_scratch, _root, store) = empty_store();
    store.create(FILE, b"x").unwrap();
    store.flush("runs/a").unwrap();
    assert!(store.flush("runs/b").is_err());
    assert_eq!(code(store.flush("../x")), ErrorCode::InvalidValue);
}

/// A killed process does not lose what the system still holds, so the tests
/// above cannot see a missing flush. This one reads the system calls.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs strace"]
fn everything_is_flushed_before_something_depends_on_it() {
    let scratch = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(scratch.path()).unwrap();
    let log = base.join("log");
    let trace = "strace -f -y -s 200 -e trace=mkdirat,fsync,renameat2 -o";
    let setup = format!("exec {trace} '{}' \"$0\" \"$@\"", log.display());
    succeeded(
        &process("create", &base.join("new/fleet"), &setup)
            .output()
            .unwrap(),
    );

    let base = base.to_str().unwrap();
    let short = |path: &str| match path.strip_prefix(base) {
        Some("") => ".".to_owned(),
        Some(rest) => rest[1..].to_owned(),
        None => "..".to_owned(),
    };
    let log = fs::read_to_string(&log).unwrap();
    let steps: Vec<String> = log
        .lines()
        .filter(|line| line.ends_with("= 0"))
        .map(|line| {
            let call = line.split_whitespace().nth(1).unwrap();
            let folder = short(line.split(['<', '>']).nth(1).unwrap());
            let folder = match folder.split_once("/.tmp-") {
                Some((folder, _)) => format!("{folder}/TMP"),
                None => folder,
            };
            let name = line.split('"').nth_back(1).unwrap_or("");
            format!("{} {folder} {name}", call.split('(').next().unwrap())
                .trim_end()
                .to_owned()
        })
        .collect();
    let expected = [
        "fsync ..",
        "mkdirat . new",
        "fsync .",
        "mkdirat new fleet",
        "fsync new",
        "mkdirat new/fleet runs",
        "fsync new/fleet",
        "mkdirat new/fleet/runs a",
        "fsync new/fleet/runs",
        "fsync new/fleet/runs/a/TMP",
        "renameat2 new/fleet/runs/a 000001.json",
        "fsync new/fleet/runs/a",
    ];
    assert_eq!(steps, expected, "{log}");
}

#[test]
fn an_unsafe_root_is_refused_and_not_repaired() {
    let scratch = tempfile::tempdir().unwrap();
    let real = scratch.path().join("real");
    drop(Store::open(&real).unwrap());

    let link = scratch.path().join("link");
    symlink(&real, &link).unwrap();
    assert_eq!(refused(&link).code, ErrorCode::UnsafeStorage);
    // A final slash makes the system follow a link.
    let slash = PathBuf::from(format!("{}/", link.display()));
    assert_eq!(refused(&slash).code, ErrorCode::UnsafeStorage);

    for open in [0o740, 0o710, 0o704, 0o701, 0o777] {
        chmod(&real, open);
        assert_eq!(refused(&real).code, ErrorCode::UnsafeStorage);
        assert_eq!(mode(&real), open);
    }

    let file = scratch.path().join("file");
    fs::write(&file, "").unwrap();
    assert_eq!(refused(&file).code, ErrorCode::UnsafeStorage);

    let foreign = refused(Path::new("/usr"));
    assert_eq!(foreign.code, ErrorCode::UnsafeStorage);
    assert!(foreign.to_string().contains("another user"), "{foreign}");

    for path in ["", "fleet", "./fleet", "/", "/tmp/.."] {
        assert_eq!(
            refused(Path::new(path)).code,
            ErrorCode::InvalidValue,
            "{path:?}"
        );
    }
}

#[test]
fn links_inside_the_root_are_not_followed() {
    let (scratch, root, store) = empty_store();
    let outside = scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), "theirs").unwrap();
    symlink(&outside, root.join("runs")).unwrap();
    symlink(outside.join("file"), root.join("file")).unwrap();

    for path in ["runs/file", "runs/a/file", "file"] {
        assert_eq!(code(store.read(path)), ErrorCode::UnsafeStorage, "{path}");
        assert_eq!(
            code(store.replace(path, b"x")),
            ErrorCode::UnsafeStorage,
            "{path}"
        );
    }
    assert_eq!(
        code(store.create("runs/new", b"x")),
        ErrorCode::UnsafeStorage
    );
    assert_eq!(code(store.list("runs")), ErrorCode::UnsafeStorage);

    symlink(outside.join("lock"), root.join(".lock-store")).unwrap();
    assert_eq!(code(store.lock("store")), ErrorCode::UnsafeStorage);

    assert_eq!(fs::read(outside.join("file")).unwrap(), b"theirs");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    assert!(root.join("file").is_symlink());
}

#[test]
fn only_plain_paths_below_the_root_are_accepted() {
    let (_scratch, _, store) = empty_store();
    let long = "a".repeat(129);
    for path in [
        "",
        ".",
        "..",
        "../x",
        "a/../x",
        "a/..",
        "/x",
        "a//b",
        "a/",
        "./a",
        ".lock-store",
        "a/.tmp-1-0",
        // On macOS the first would be the same file as "a".
        "A",
        "é",
        "a b",
        "a\0",
        "a\n",
        &long,
    ] {
        assert_eq!(code(store.read(path)), ErrorCode::InvalidValue, "{path:?}");
        assert_eq!(code(store.list(path)), ErrorCode::InvalidValue, "{path:?}");
        for write in [Store::create, Store::replace] {
            assert_eq!(
                code(write(&store, path, b"x")),
                ErrorCode::InvalidValue,
                "{path:?}"
            );
        }
    }
    for name in ["..", "a/b", ""] {
        assert_eq!(code(store.lock(name)), ErrorCode::InvalidValue);
    }
}

#[test]
fn permissions_do_not_depend_on_the_umask() {
    for umask in ["000", "022", "777"] {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("new/fleet");
        succeeded(
            &process("all", &root, &format!("umask {umask}"))
                .output()
                .unwrap(),
        );
        for folder in ["..", "", "runs", "runs/a", "status"] {
            assert_eq!(mode(&root.join(folder)), 0o700, "{umask} {folder}");
        }
        for file in [FILE, "status/desk.json", ".lock-store"] {
            assert_eq!(mode(&root.join(file)), 0o600, "{umask} {file}");
        }
    }
}

#[test]
fn a_read_only_folder_gives_an_error_and_keeps_the_old_value() {
    let (_scratch, root, store) = empty_store();
    store.create(FILE, b"old").unwrap();
    let folder = root.join("runs/a");
    chmod(&folder, 0o500);
    let results = [store.replace(FILE, b"new"), store.create("runs/a/b", b"x")];
    chmod(&folder, 0o700);
    for result in results {
        assert_eq!(code(result), ErrorCode::Internal);
    }
    assert_eq!(store.read(FILE).unwrap().unwrap(), b"old");
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
}

/// A limit on the file size stops the system halfway, like a full disk does.
#[test]
fn a_write_that_stops_halfway_gives_an_error_and_keeps_the_old_value() {
    let (_scratch, root, store) = empty_store();
    store.create(FILE, b"old").unwrap();
    let out = process("replace", &root, "trap '' XFSZ; ulimit -f 100")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(101));
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("File too large"), "{text}");
    assert_eq!(store.read(FILE).unwrap().unwrap(), b"old");
    assert_eq!(fs::read_dir(root.join("runs/a")).unwrap().count(), 1);
}

#[test]
fn list_shows_names_that_can_be_read() {
    let (_scratch, root, store) = empty_store();
    assert!(store.list("runs").unwrap().is_empty());
    for name in ["000002.json", "000010.json", "000001.json"] {
        store.create(&format!("runs/a/{name}"), b"x").unwrap();
    }
    for other in [".tmp-1-0", ".DS_Store", "000001 copy.json"] {
        fs::write(root.join("runs/a").join(other), "").unwrap();
    }
    assert_eq!(store.list("runs").unwrap(), ["a"]);
    assert_eq!(
        store.list("runs/a").unwrap(),
        ["000001.json", "000002.json", "000010.json"]
    );
}

#[test]
fn reading_is_bounded_and_only_for_regular_files() {
    let (_scratch, root, store) = empty_store();
    assert_eq!(store.read(FILE).unwrap(), None);
    let largest = vec![b'x'; MAX_MESSAGE_BYTES];
    store.create("largest", &largest).unwrap();
    assert_eq!(store.read("largest").unwrap().unwrap(), largest);

    let too_large = vec![b'x'; MAX_MESSAGE_BYTES + 1];
    assert_eq!(
        code(store.create("larger", &too_large)),
        ErrorCode::MessageTooLarge
    );
    fs::write(root.join("larger"), &too_large).unwrap();
    assert_eq!(code(store.read("larger")), ErrorCode::MessageTooLarge);

    let made = Command::new("mkfifo").arg(root.join("pipe")).status();
    assert!(made.unwrap().success());
    fs::create_dir(root.join("folder")).unwrap();
    for path in ["pipe", "folder"] {
        assert_eq!(code(store.read(path)), ErrorCode::UnsafeStorage);
        assert_eq!(code(store.replace(path, b"x")), ErrorCode::UnsafeStorage);
    }
}

#[test]
fn the_state_folder_comes_from_the_environment() {
    let root = |vars: &[(&str, &str)]| {
        state_root(|name| {
            let (_, value) = vars.iter().find(|(key, _)| *key == name)?;
            Some(OsString::from(value))
        })
    };
    let home = ("HOME", "/Users/example");
    assert_eq!(
        root(&[home, ("FLEET_HOME", "/srv/x"), ("XDG_STATE_HOME", "/y")]).unwrap(),
        Path::new("/srv/x")
    );
    assert_eq!(code(root(&[])), ErrorCode::InvalidValue);

    let (default, xdg) = if cfg!(target_os = "macos") {
        let path = "/Users/example/Library/Application Support/fleet";
        (path, path)
    } else {
        ("/Users/example/.local/state/fleet", "/y/fleet")
    };
    assert_eq!(root(&[home]).unwrap(), Path::new(default));
    assert_eq!(
        root(&[home, ("XDG_STATE_HOME", "/y")]).unwrap(),
        Path::new(xdg)
    );
    for ignored in ["", "relative"] {
        let vars = [home, ("XDG_STATE_HOME", ignored)];
        assert_eq!(root(&vars).unwrap(), Path::new(default));
    }
}
