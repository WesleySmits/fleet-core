//! The text in `/proc`. Also compiled for the tests on macOS.

use super::failed;
use crate::error::Error;
use crate::model::{Ticks, Usage};

#[cfg(target_os = "linux")]
pub fn cpu_ticks() -> Result<Ticks, Error> {
    parse_stat(&read("/proc/stat")?)
}

#[cfg(target_os = "linux")]
pub fn memory() -> Result<Usage, Error> {
    parse_meminfo(&read("/proc/meminfo")?)
}

/// One clock goes on during sleep and the other does not. Both begin when the computer starts,
/// and nobody can set them.
#[cfg(target_os = "linux")]
pub fn slept() -> Result<std::time::Duration, Error> {
    use rustix::time::{ClockId, clock_gettime};
    let read = |clock| {
        std::time::Duration::try_from(clock_gettime(clock))
            .map_err(|_| failed("Linux does not say how long this computer slept"))
    };
    let awake = read(ClockId::Monotonic)?;
    Ok(read(ClockId::Boottime)?.saturating_sub(awake))
}

#[cfg(target_os = "linux")]
fn read(path: &str) -> Result<String, Error> {
    std::fs::read_to_string(path).map_err(|e| failed(format!("{path}: {e}")))
}

fn parse_stat(text: &str) -> Result<Ticks, Error> {
    let all_cores = text.lines().find_map(|line| line.strip_prefix("cpu "));
    let counters = all_cores.and_then(|line| {
        // What follows, time for guests, is already part of `user` and `nice`.
        let first = line.split_ascii_whitespace().take(8);
        let numbers: Vec<u64> = first.map(|n| n.parse().ok()).collect::<Option<_>>()?;
        <[u64; 8]>::try_from(numbers).ok()
    });
    let [user, nice, system, idle, waiting, interrupts, soft, stolen] =
        counters.ok_or_else(|| failed("/proc/stat has no valid line for all cores"))?;
    // Only differences count, so the highest bits can go.
    let sum = |counters: &[u64]| {
        counters
            .iter()
            .fold(0, |sum: u32, n| sum.wrapping_add(*n as u32))
    };
    Ok(Ticks {
        busy: sum(&[user, nice, system, interrupts, soft, stolen]),
        idle: sum(&[idle, waiting]),
    })
}

pub(super) fn parse_meminfo(text: &str) -> Result<Usage, Error> {
    let bytes = |name: &str| {
        let line = text.lines().find_map(|line| line.strip_prefix(name));
        line.and_then(|line| line.strip_prefix(':')?.strip_suffix(" kB"))
            .and_then(|number| number.trim().parse::<u64>().ok()?.checked_mul(1024))
            .ok_or_else(|| failed(format!("/proc/meminfo has no valid line {name}")))
    };
    let (total, available) = (bytes("MemTotal")?, bytes("MemAvailable")?);
    let used = total
        .checked_sub(available)
        .ok_or_else(|| failed("/proc/meminfo has more memory available than there is"))?;
    Usage::new(used, total)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "\
cpu  100 20 30 4000 50 6 7 8 90 10
cpu0 1 2 3 4 5 6 7 8 9 10
intr 12345 0 0
";
    const MEMINFO: &str = "\
MemTotal:       16000000 kB
MemFree:         1000000 kB
MemAvailable:   12000000 kB
HugePages_Total:       0
";

    #[test]
    fn processor_time_is_read_from_the_line_for_all_cores() {
        let expected = Ticks {
            busy: 100 + 20 + 30 + 6 + 7 + 8,
            idle: 4000 + 50,
        };
        assert_eq!(parse_stat(STAT).unwrap(), expected);
        // An older kernel without time for guests.
        assert_eq!(
            parse_stat("cpu  100 20 30 4000 50 6 7 8").unwrap(),
            expected
        );
        // More than 32 bits is fine, and so is every core line around it.
        let large = STAT.replace("cpu  100", &format!("cpu  {}", (1_u64 << 32) + 100));
        assert_eq!(parse_stat(&large).unwrap(), expected);
    }

    #[test]
    fn processor_time_that_is_missing_or_nonsense_is_an_error() {
        for bad in [
            "",
            "cpu",
            "cpu  \n",
            "cpu0 1 2 3 4 5 6 7 8\n",
            "cpu  1 2 3 4 5 6 7\n",
            "cpu  1 2 3 x 5 6 7 8\n",
            "cpu  1 2 3 -4 5 6 7 8\n",
            "cpu  1 2 3 4.5 5 6 7 8\n",
            "cpu  1 2 3 99999999999999999999999 5 6 7 8\n",
        ] {
            assert!(parse_stat(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn memory_in_use_is_what_is_not_available() {
        let expected = Usage::new(4_000_000 * 1024, 16_000_000 * 1024).unwrap();
        assert_eq!(parse_meminfo(MEMINFO).unwrap(), expected);
    }

    #[test]
    fn memory_that_is_missing_or_nonsense_is_an_error() {
        for (from, to) in [
            (MEMINFO, ""),
            ("MemTotal:", "Total:"),
            ("MemAvailable:", "MemAvailableX:"),
            ("16000000 kB", "16000000"),
            ("16000000 kB", "16000000 MB"),
            ("16000000 kB", " kB"),
            ("16000000 kB", "0x10 kB"),
            ("16000000 kB", "18446744073709551615 kB"),
            // Less in total than what is available.
            ("16000000 kB", "11999999 kB"),
            ("16000000 kB", "0 kB"),
        ] {
            let bad = MEMINFO.replacen(from, to, 1);
            assert_ne!(bad, MEMINFO);
            assert!(parse_meminfo(&bad).is_err(), "{to:?}");
        }
    }
}
