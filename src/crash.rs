//! Places where a test can kill the program.
//!
//! Call `point` before and after every step that changes something durable.
//! With the feature `crash-test`, the variable `FLEET_CRASH_AT=<n>` kills the
//! process at the n-th point it reaches. Tests count up from 1 until the work
//! finishes, so a new point is covered without changing a test.
//! `FLEET_PAUSE_AT=<n>` waits there instead for a line of input. In the meantime
//! a test can do what a user might do.

#[cfg(all(feature = "crash-test", not(debug_assertions)))]
compile_error!("the feature crash-test is for tests and must not be in a release");

use std::path::PathBuf;
#[cfg(feature = "crash-test")]
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Does nothing in the program that users get.
#[cfg(not(feature = "crash-test"))]
#[inline(always)]
pub fn point(_name: &str) {}

/// Never in the program that users get.
#[cfg(not(feature = "crash-test"))]
#[inline(always)]
pub fn flush_fails() -> bool {
    false
}

/// Never in the program that users get.
#[cfg(not(feature = "crash-test"))]
#[inline(always)]
pub fn skips_flushes() -> bool {
    false
}

/// Never in the program that users get.
#[cfg(not(feature = "crash-test"))]
#[inline(always)]
pub fn later_ms() -> u64 {
    0
}

/// Never in the program that users get.
#[cfg(not(feature = "crash-test"))]
#[inline(always)]
pub fn fast_measure() -> bool {
    false
}

/// Never in the program that users get.
#[cfg(not(feature = "crash-test"))]
#[inline(always)]
pub fn stand_ins() -> Option<PathBuf> {
    None
}

/// `FLEET_STAND_INS=<folder>` has scripts with the names of the programs that change what
/// the system starts. A test must never change that on the computer that it runs on.
#[cfg(feature = "crash-test")]
pub fn stand_ins() -> Option<PathBuf> {
    std::env::var_os("FLEET_STAND_INS").map(PathBuf::from)
}

/// This program of the system, or what stands for it in a test.
pub fn stand_in(program: &str) -> PathBuf {
    let name = program.rsplit('/').next().unwrap_or(program);
    stand_ins().map_or_else(|| program.into(), |folder| folder.join(name))
}

/// `FLEET_DAYS_LATER=<n>` sets the clock ahead. Everything that a test made happened
/// just now, and some of what Fleet does needs something that was left alone for days.
#[cfg(feature = "crash-test")]
pub fn later_ms() -> u64 {
    days_later() * 24 * 60 * 60 * 1000
}

/// The same for the process of a test, which passes it on.
#[cfg(feature = "crash-test")]
pub static DAYS_LATER: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "crash-test")]
pub fn days_later() -> u64 {
    let days = std::env::var("FLEET_DAYS_LATER");
    let days = days.ok().and_then(|days| days.parse().ok());
    days.unwrap_or_else(|| DAYS_LATER.load(Ordering::Relaxed))
}

/// SIGKILL leaves no chance to clean up, like a real crash.
#[cfg(feature = "crash-test")]
pub fn point(name: &str) {
    static REACHED: AtomicU32 = AtomicU32::new(0);
    static PASSED: AtomicU32 = AtomicU32::new(0);
    if is_wanted(&PASSED, "FLEET_PAUSE_AT") {
        eprintln!("paused at: {name}");
        // Not through the standard library: a worker holds its input all the time.
        let (input, mut key) = (std::io::stdin(), [0]);
        while rustix::io::read(&input, &mut key) == Ok(1) && key[0] != b'\n' {}
    }
    if is_wanted(&REACHED, "FLEET_CRASH_AT") {
        eprintln!("killed at: {name}");
        let kill = rustix::process::Signal::KILL;
        rustix::process::kill_process(rustix::process::getpid(), kill)
            .expect("a process can kill itself");
        loop {
            std::thread::park();
        }
    }
}

/// `FLEET_FAIL_AT=<n>` makes the n-th flush fail, and `<n>-` also all later
/// ones. The program goes on, so this shows what it does with the error.
#[cfg(feature = "crash-test")]
pub fn flush_fails() -> bool {
    static FLUSHED: AtomicU32 = AtomicU32::new(0);
    let fails = is_wanted(&FLUSHED, "FLEET_FAIL_AT");
    if fails {
        eprintln!("a flush failed");
    }
    fails
}

/// For tests that repeat something hundreds of times. What a flush is for can
/// only be seen after a loss of power, and waiting for the disk takes most of
/// the time. `FLEET_NO_FLUSH` does the same for another process.
#[cfg(feature = "crash-test")]
pub static NO_FLUSH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(feature = "crash-test")]
pub fn skips_flushes() -> bool {
    NO_FLUSH.load(Ordering::Relaxed) || std::env::var_os("FLEET_NO_FLUSH").is_some()
}

/// `FLEET_FAST_MEASURE=1` shortens the one-second CPU sample in tests that do not test
/// CPU measurement itself.
#[cfg(feature = "crash-test")]
pub fn fast_measure() -> bool {
    std::env::var_os("FLEET_FAST_MEASURE").is_some()
}

/// Counts one more and tells whether the variable asks for this number.
#[cfg(feature = "crash-test")]
fn is_wanted(count: &AtomicU32, variable: &str) -> bool {
    let reached = count.fetch_add(1, Ordering::SeqCst) + 1;
    std::env::var(variable).is_ok_and(|wanted| match wanted.strip_suffix('-') {
        Some(first) => first.parse().is_ok_and(|first| reached >= first),
        None => wanted.parse() == Ok(reached),
    })
}
