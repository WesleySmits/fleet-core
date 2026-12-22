//! Places where a test can kill the program.
//!
//! Call `point` before and after every step that changes something durable.
//! With the feature `crash-test`, the variable `FLEET_CRASH_AT=<n>` kills the
//! process at the n-th point it reaches. Tests count up from 1 until the work
//! finishes, so a new point is covered without changing a test.

#[cfg(all(feature = "crash-test", not(debug_assertions)))]
compile_error!("the feature crash-test is for tests and must not be in a release");

/// Does nothing in the program that users get.
#[cfg(not(feature = "crash-test"))]
#[inline(always)]
pub fn point(_name: &str) {}

/// SIGKILL leaves no chance to clean up, like a real crash.
#[cfg(feature = "crash-test")]
pub fn point(name: &str) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static REACHED: AtomicU32 = AtomicU32::new(0);

    let reached = REACHED.fetch_add(1, Ordering::SeqCst) + 1;
    let wanted = std::env::var("FLEET_CRASH_AT").ok();
    if wanted.and_then(|n| n.parse().ok()) == Some(reached) {
        eprintln!("killed at point {reached}: {name}");
        rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL)
            .expect("a process can kill itself");
        loop {
            std::thread::park();
        }
    }
}
