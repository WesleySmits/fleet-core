//! Asks the operating system how busy this computer is. `docs/status.md` says
//! what exactly each number means.

pub mod about;
#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "macos")]
use macos as system;

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::model::{Attempt, BasisPoints, Millis, Sleep, Usage};

/// The time now. A clock before 1970 counts as 1970.
pub fn clock() -> Millis {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |time| time.as_millis() as Millis) + crash::later_ms()
}

/// Takes about a second. One failure does not stop the other measurements.
pub fn this_computer(home: Option<&Path>) -> Attempt {
    Attempt {
        // In this order. A slow disk must not make the other values look newer
        // than they are, and the time is not earlier than any of the values.
        disk: disk(home),
        cpu: cpu(),
        memory: system::memory(),
        at_ms: clock(),
    }
}

/// Measures, and tells how long this computer had slept in all by then. That is `None` if it
/// slept meanwhile, because nobody knows on which side of the measurement. The next one tells it.
pub(crate) fn with_sleep<T>(measure: impl FnOnce() -> T) -> (T, Option<Sleep>) {
    around(|| sleep().ok(), measure)
}

fn around<T>(sleep: impl Fn() -> Option<Sleep>, measure: impl FnOnce() -> T) -> (T, Option<Sleep>) {
    let before = sleep();
    let measured = measure();
    let is_same = |after: &Sleep| {
        let is_awake = |it: &Sleep| after.slept_ms.abs_diff(it.slept_ms) < 1000;
        before.is_some_and(|it| it.boot == after.boot && is_awake(&it))
    };
    (measured, sleep().filter(is_same))
}

/// How long this computer slept in all since it started. The clock that people set has no part
/// in it.
fn sleep() -> Result<Sleep, Error> {
    Ok(Sleep {
        boot: about::boot()?,
        slept_ms: system::slept()?.as_millis() as Millis,
    })
}

/// How much `whole` is ahead of `part`. Both go on between two reads, and longer if something
/// else keeps the processor busy, so it only counts if there was almost no time in between.
fn difference(
    whole: impl Fn() -> Result<Duration, Error>,
    part: impl Fn() -> Result<Duration, Error>,
) -> Result<Duration, Error> {
    for _ in 0..5 {
        let before = part()?;
        let whole = whole()?;
        if part()?.saturating_sub(before) < Duration::from_secs(1) {
            return Ok(whole.saturating_sub(before));
        }
    }
    Err(failed(
        "this computer is too busy to tell how long it slept",
    ))
}

fn cpu() -> Result<BasisPoints, Error> {
    let earlier = system::cpu_ticks()?;
    if crash::fast_measure() {
        for pause in [30, 60, 120] {
            std::thread::sleep(Duration::from_millis(pause));
            if let Ok(value) = system::cpu_ticks()?.busy_since(earlier) {
                return Ok(value);
            }
        }
    }
    std::thread::sleep(Duration::from_secs(1));
    system::cpu_ticks()?.busy_since(earlier)
}

/// The volume that holds the home folder.
fn disk(home: Option<&Path>) -> Result<Usage, Error> {
    let home = home
        .filter(|home| home.is_absolute())
        .ok_or_else(|| failed("HOME is not set to an absolute path"))?;
    #[cfg(target_os = "linux")]
    let space = rustix::fs::statvfs(home).map(|s| (s.f_frsize, s.f_blocks, s.f_bavail));
    // `statvfs` counts in 32 bits on macOS, which is too few above 16 TiB.
    #[cfg(target_os = "macos")]
    let space = rustix::fs::statfs(home).map(|s| (s.f_bsize.into(), s.f_blocks, s.f_bavail));

    let (unit, total, free): (u64, u64, u64) =
        space.map_err(|e| failed(format!("cannot measure the disk of the home folder: {e}")))?;
    let bytes = |blocks: u64| blocks.checked_mul(unit);
    match (total.checked_sub(free).and_then(bytes), bytes(total)) {
        (Some(used), Some(total)) => Usage::new(used, total),
        _ => Err(failed("the disk reports an impossible size")),
    }
}

fn failed(message: impl AsRef<str>) -> Error {
    Error::new(ErrorCode::Internal, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleep_is_counted_from_the_start_of_the_computer() {
        let (first, second) = (sleep().unwrap(), sleep().unwrap());
        assert_eq!(first.boot, second.boot);
        // The tests keep it awake.
        assert!(second.slept_ms.abs_diff(first.slept_ms) < 1000);
    }

    #[test]
    fn a_sleep_after_the_measurement_is_for_the_next_one() {
        let slept_ms = std::cell::Cell::new(5000);
        let sleep = || {
            Some(Sleep {
                boot: "a".into(),
                slept_ms: slept_ms.get(),
            })
        };
        assert_eq!(around(sleep, || 1), (1, sleep()));
        // Whatever the clock says then.
        assert_eq!(around(sleep, || slept_ms.set(65_000)), ((), None));
        assert_eq!(around(sleep, || 1), (1, sleep()));
        assert!(with_sleep(|| ()).1.is_some());
    }

    #[test]
    fn a_pause_between_two_clocks_is_no_sleep() {
        use std::cell::Cell;
        // The computer slept for an hour before this, and is awake now.
        let awake = Cell::new(100);
        let pauses = Cell::new(0);
        let read = || {
            difference(
                || {
                    // Something else has the processor for 70 seconds.
                    if pauses.get() > 0 {
                        pauses.set(pauses.get() - 1);
                        awake.set(awake.get() + 70);
                    }
                    Ok(Duration::from_secs(3600 + awake.get()))
                },
                || Ok(Duration::from_secs(awake.get())),
            )
        };
        for count in [0, 1, 4] {
            pauses.set(count);
            assert_eq!(read().unwrap(), Duration::from_secs(3600));
        }
        pauses.set(5);
        assert!(read().is_err());
    }

    #[test]
    fn a_disk_needs_an_absolute_home() {
        assert!(disk(None).is_err());
        assert!(disk(Some(Path::new("."))).is_err());
        assert!(disk(Some(Path::new("/nowhere/at/all"))).is_err());
        assert!(disk(Some(Path::new("/"))).is_ok());
    }
}
