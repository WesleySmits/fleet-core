//! For tests that need a second process, which is this test binary again with a
//! job. Each user has a test `other_process` that performs the jobs.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

use fleet::error::{Error, ErrorCode};
use fleet::store::Store;
use tempfile::TempDir;

/// A folder that is removed afterwards, with the read-only folders in it.
pub struct Scratch(pub TempDir);

impl Scratch {
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = Command::new("chmod")
            .args(["-R", "u+rwx"])
            .arg(self.0.path())
            .stderr(Stdio::null())
            .status();
    }
}

pub fn empty_store() -> (Scratch, PathBuf, Store) {
    let scratch = Scratch(tempfile::tempdir().unwrap());
    let root = scratch.path().join("fleet");
    let store = Store::open(&root).unwrap();
    (scratch, root, store)
}

pub fn code<T>(result: Result<T, Error>) -> ErrorCode {
    result.err().expect("an error").code
}

/// The job of this process, if another test started it.
pub fn job() -> Option<(String, Store)> {
    let job = std::env::var("TEST_JOB").ok()?;
    let root = PathBuf::from(std::env::var_os("TEST_ROOT").unwrap());
    Some((job, Store::open(&root).unwrap()))
}

pub fn process(job: &str, root: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["other_process", "--exact", "--nocapture"])
        .env("TEST_JOB", job)
        .env("TEST_ROOT", root)
        .env_remove("FLEET_CRASH_AT")
        .env_remove("FLEET_FAIL_AT");
    command
}

/// Tells the test that this process is ready and waits until the test closes
/// its input. That also happens when the test fails, so nothing stays behind.
pub fn ready() {
    println!("\nready");
    std::io::stdin().read_line(&mut String::new()).unwrap();
}

/// Starts a process and waits until it says it is ready.
pub fn start(job: &str, root: &Path) -> (Child, BufReader<ChildStdout>) {
    let mut child = process(job, root)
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

/// Runs a job again and again, each time killed one step later, until it
/// finishes. Then does the same with a flush that fails instead, and with all
/// flushes from there on. `check` gets what is left after each attempt.
///
/// The job has at least `kills` points and exactly `flushes` flushes: a kill
/// does not show that one was forgotten. It has to report each flush that fails,
/// except the last `cleanup` ones. Those only tidy up after its work is done.
#[cfg(feature = "crash-test")]
pub fn interrupt_at_every_point(
    job: &str,
    kills: usize,
    flushes: usize,
    cleanup: usize,
    prepare: impl Fn(&Store) + Sync,
    check: impl Fn(&Path, &Store, &str) + Sync,
) {
    use std::os::unix::process::ExitStatusExt;

    fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
    for (variable, rest) in [
        ("FLEET_CRASH_AT", ""),
        ("FLEET_FAIL_AT", ""),
        ("FLEET_FAIL_AT", "-"),
    ] {
        // Every fourth step in each thread, because most time goes to waiting.
        let stops_from = |first: usize| {
            let mut stops = 0;
            loop {
                let (_scratch, root, store) = empty_store();
                prepare(&store);
                let step = first + 4 * stops;
                let out = process(job, &root)
                    .env(variable, format!("{step}{rest}"))
                    .env("FLEET_NO_FLUSH", "1")
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&out.stderr);
                check(&root, &store, &String::from_utf8_lossy(&out.stdout));
                if text.contains("a flush failed") {
                    let reported = text.contains("Internal") || text.contains("NotDurable");
                    let must_report = step + cleanup <= flushes;
                    assert_eq!(out.status.success(), !must_report, "flush {step}: {text}");
                    assert_eq!(reported, must_report, "flush {step}: {text}");
                } else if out.status.signal() != Some(9) {
                    assert!(out.status.success(), "{text}");
                    return stops;
                }
                stops += 1;
            }
        };
        let stops_from = &stops_from;
        let stops: usize = std::thread::scope(|threads| {
            let threads = [1, 2, 3, 4].map(|first| threads.spawn(move || stops_from(first)));
            threads.map(|thread| thread.join().unwrap()).iter().sum()
        });
        if variable == "FLEET_CRASH_AT" {
            assert!(stops >= kills, "{job} was only killed {stops} times");
        } else {
            assert_eq!(stops, flushes, "flushes of {job}");
        }
    }
}

/// Every path below a folder with its type, permissions and contents.
pub fn snapshot(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut open = vec![folder.to_owned()];
    while let Some(path) = open.pop() {
        let stat = fs::symlink_metadata(&path).unwrap();
        let contents = if stat.is_dir() {
            open.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            Vec::new()
        } else if stat.is_file() {
            fs::read(&path).unwrap()
        } else {
            Vec::new()
        };
        let mode = std::os::unix::fs::PermissionsExt::mode(&stat.permissions());
        found.push(format!("{} {mode:o} {contents:?}", path.display()));
    }
    found.sort();
    found
}
