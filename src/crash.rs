//! Places where a test can kill the program.
//!
//! Call `point` before and after every step that changes something durable.
//! With the feature `crash-test`, the variable `FLEET_CRASH_AT=<n>` kills the
//! process at the n-th point it reaches. Tests count up from 1 until the work
//! finishes, so a new point is covered without changing a test.

#[cfg(all(feature = "crash-test", not(debug_assertions)))]
compile_error!("the feature crash-test is for tests and must not be in a release");

#[cfg(feature = "crash-test")]
use std::sync::atomic::{AtomicU32, Ordering};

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

/// SIGKILL leaves no chance to clean up, like a real crash.
#[cfg(feature = "crash-test")]
pub fn point(name: &str) {
    static REACHED: AtomicU32 = AtomicU32::new(0);
    if is_wanted(&REACHED, "FLEET_CRASH_AT") {
        eprintln!("killed at: {name}");
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL)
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

/// Counts one more and tells whether the variable asks for this number.
#[cfg(feature = "crash-test")]
fn is_wanted(count: &AtomicU32, variable: &str) -> bool {
    let reached = count.fetch_add(1, Ordering::SeqCst) + 1;
    std::env::var(variable).is_ok_and(|wanted| match wanted.strip_suffix('-') {
        Some(first) => first.parse().is_ok_and(|first| reached >= first),
        None => wanted.parse() == Ok(reached),
    })
}
