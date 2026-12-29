use serde::{Deserialize, Serialize};

use super::Millis;
use crate::error::{Error, ErrorCode};

/// A part of a whole in steps of 0.01%, from 0 to 10000.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct BasisPoints(u16);

impl TryFrom<u16> for BasisPoints {
    type Error = Error;

    fn try_from(value: u16) -> Result<Self, Error> {
        match value {
            0..=10_000 => Ok(Self(value)),
            _ => Err(implausible("more than 100% is in use")),
        }
    }
}

impl From<BasisPoints> for u16 {
    fn from(value: BasisPoints) -> u16 {
        value.0
    }
}

/// Time that all processor cores together spent since some moment in the past.
/// These counters may pass their maximum and start at zero again, which on a
/// Mac happens every few weeks. Only the difference between two has a meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticks {
    pub busy: u32,
    pub idle: u32,
}

impl Ticks {
    /// The part of the time since `earlier` that the cores were busy.
    pub fn busy_since(self, earlier: Self) -> Result<BasisPoints, Error> {
        let busy = self.busy.wrapping_sub(earlier.busy);
        let idle = self.idle.wrapping_sub(earlier.idle);
        // No pause between two samples is long enough for half the range.
        if busy > u32::MAX / 2 || idle > u32::MAX / 2 {
            return Err(implausible("a processor counter went back"));
        }
        let (busy, total) = (u64::from(busy), u64::from(busy) + u64::from(idle));
        let part = (busy * 10_000)
            .checked_div(total)
            .ok_or_else(|| implausible("the processor counters did not change"))?;
        // At most 10000, because busy is a part of total.
        BasisPoints::try_from(part as u16)
    }
}

/// How much of a fixed amount is in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UntrustedUsage")]
pub struct Usage {
    used_bytes: u64,
    total_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UntrustedUsage {
    used_bytes: u64,
    total_bytes: u64,
}

impl TryFrom<UntrustedUsage> for Usage {
    type Error = Error;

    fn try_from(usage: UntrustedUsage) -> Result<Self, Error> {
        Self::new(usage.used_bytes, usage.total_bytes)
    }
}

impl Usage {
    pub fn new(used_bytes: u64, total_bytes: u64) -> Result<Self, Error> {
        if total_bytes == 0 || used_bytes > total_bytes {
            return Err(implausible(&format!(
                "{used_bytes} of {total_bytes} bytes in use is not possible"
            )));
        }
        Ok(Self {
            used_bytes,
            total_bytes,
        })
    }

    pub fn used_bytes(self) -> u64 {
        self.used_bytes
    }

    pub fn total_bytes(self) -> u64 {
        self.total_bytes
    }

    /// The part that is in use, rounded down.
    pub fn share(self) -> BasisPoints {
        let part = u128::from(self.used_bytes) * 10_000 / u128::from(self.total_bytes);
        // At most 10000, because no more is in use than there is.
        BasisPoints(part as u16)
    }
}

fn implausible(message: &str) -> Error {
    Error::new(ErrorCode::InvalidValue, message)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measured<T> {
    pub value: T,
    pub measured_at_ms: Millis,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub error: Error,
    pub failed_at_ms: Millis,
}

/// How old a value can be and still say how the computer is now.
pub const FRESH_MS: Millis = 30_000;

/// What is known about one thing that Fleet measures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reading<T> {
    pub last_good: Option<Measured<T>>,
    /// Present only if the newest attempt failed. `last_good` is then old.
    pub failure: Option<Failure>,
}

impl<T> Reading<T> {
    pub const NEVER: Self = Self {
        last_good: None,
        failure: None,
    };

    /// Adds the result of an attempt. Two processes can measure at the same
    /// time and finish in any order: the result is the same.
    pub fn record(&mut self, result: Result<T, Error>, at: Millis, now: Millis) {
        // A time in the future means that the clock was set back since. Such an
        // attempt replaces nothing, and a stored value like that always loses.
        // Otherwise it would stay until the clock passes its time again.
        let newer = |stored: Millis| at <= now && (at > stored || stored > now);
        let good_at = self.last_good.as_ref().map(|good| good.measured_at_ms);
        let failed_at = self.failure.as_ref().map(|failure| failure.failed_at_ms);
        match result {
            Ok(value) => {
                if good_at.is_none_or(newer) {
                    self.last_good = Some(Measured {
                        value,
                        measured_at_ms: at,
                    });
                }
                if failed_at.is_some_and(|stored| at == stored || newer(stored)) {
                    self.failure = None;
                }
            }
            Err(error) => {
                if good_at.is_none_or(newer) && failed_at.is_none_or(newer) {
                    self.failure = Some(Failure {
                        error,
                        failed_at_ms: at,
                    });
                }
            }
        }
    }

    /// The age of the last good value. `None` if there is no value, or if the
    /// clock was set back after the measurement, so that nobody can tell.
    pub fn age_ms(&self, now: Millis) -> Option<Millis> {
        let at = self.last_good.as_ref()?.measured_at_ms;
        match &self.failure {
            // This attempt came after the value but has an earlier time.
            Some(failure) if failure.failed_at_ms < at => None,
            _ => now.checked_sub(at),
        }
    }

    /// Whether there is a value that says how the computer is now: the last attempt
    /// went well, and not too long ago as far as anybody can tell.
    pub fn is_current(&self, now: Millis) -> bool {
        self.failure.is_none() && self.age_ms(now).is_some_and(|age| age <= FRESH_MS)
    }
}

/// One attempt to measure everything.
#[derive(Clone)]
pub struct Attempt {
    pub at_ms: Millis,
    pub cpu: Result<BasisPoints, Error>,
    pub memory: Result<Usage, Error>,
    pub disk: Result<Usage, Error>,
}

impl Attempt {
    /// Whether at least one of the three could not be measured.
    pub fn has_failure(&self) -> bool {
        self.cpu.is_err() || self.memory.is_err() || self.disk.is_err()
    }

    /// The part of the processor, memory and disk that is in use, as far as it was
    /// measured.
    pub(super) fn shares(&self) -> [Option<BasisPoints>; 3] {
        let share = |usage: &Result<Usage, Error>| usage.as_ref().ok().map(|usage| usage.share());
        let cpu = self.cpu.as_ref().ok().copied();
        [cpu, share(&self.memory), share(&self.disk)]
    }
}

/// Everything known about one computer, as Fleet stores it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub cpu: Reading<BasisPoints>,
    pub memory: Reading<Usage>,
    pub disk: Reading<Usage>,
}

impl Observation {
    pub const NEVER: Self = Self {
        cpu: Reading::NEVER,
        memory: Reading::NEVER,
        disk: Reading::NEVER,
    };

    pub fn record(&mut self, attempt: Attempt, now: Millis) {
        self.cpu.record(attempt.cpu, attempt.at_ms, now);
        self.memory.record(attempt.memory, attempt.at_ms, now);
        self.disk.record(attempt.disk, attempt.at_ms, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed() -> Result<u32, Error> {
        Err(Error::new(ErrorCode::Internal, "broken"))
    }

    fn reading(attempts: &[(Result<u32, Error>, Millis, Millis)]) -> Reading<u32> {
        let mut reading = Reading::NEVER;
        for (result, at, now) in attempts {
            reading.record(result.clone(), *at, *now);
        }
        reading
    }

    fn good(reading: &Reading<u32>) -> Option<(u32, Millis)> {
        let good = reading.last_good.as_ref()?;
        Some((good.value, good.measured_at_ms))
    }

    fn failed_at(reading: &Reading<u32>) -> Option<Millis> {
        Some(reading.failure.as_ref()?.failed_at_ms)
    }

    #[test]
    fn a_failure_keeps_the_old_value_and_its_time_until_a_success() {
        let mut reading = reading(&[(Ok(7), 100, 100), (failed(), 200, 200)]);
        assert_eq!(
            (good(&reading), failed_at(&reading)),
            (Some((7, 100)), Some(200))
        );
        assert_eq!(reading.age_ms(250), Some(150));

        reading.record(failed(), 300, 300);
        assert_eq!(
            (good(&reading), failed_at(&reading)),
            (Some((7, 100)), Some(300))
        );

        reading.record(Ok(8), 400, 400);
        assert_eq!(
            (good(&reading), failed_at(&reading)),
            (Some((8, 400)), None)
        );
    }

    #[test]
    fn a_failure_without_an_earlier_value_shows_no_value() {
        let reading = reading(&[(failed(), 100, 100)]);
        assert_eq!((good(&reading), failed_at(&reading)), (None, Some(100)));
        assert_eq!(reading.age_ms(200), None);
    }

    #[test]
    fn the_order_in_which_attempts_arrive_makes_no_difference() {
        let attempts = [Ok(1), failed(), Ok(3), failed()];
        // Every subset and order of attempts made at 10, 20, 30 and 40.
        for order in 0..4_usize.pow(4) {
            let order: Vec<usize> = (0..4).map(|i| order / 4_usize.pow(i) % 4).collect();
            let arrive = |order: &[usize]| {
                let attempt = |i: &usize| (attempts[*i].clone(), 10 * (*i as u64 + 1), 100);
                reading(&order.iter().map(attempt).collect::<Vec<_>>())
            };
            let mut sorted = order.clone();
            sorted.sort();
            assert_eq!(arrive(&order), arrive(&sorted), "{order:?}");
        }
    }

    #[test]
    fn success_and_failure_in_the_same_millisecond_count_as_success() {
        let one = reading(&[(Ok(1), 10, 10), (failed(), 10, 10)]);
        assert_eq!(one, reading(&[(failed(), 10, 10), (Ok(1), 10, 10)]));
        assert_eq!((good(&one), failed_at(&one)), (Some((1, 10)), None));
    }

    #[test]
    fn a_clock_that_went_back_blocks_nothing_and_never_hides_the_age() {
        let mut reading = reading(&[(Ok(1), 1000, 1000)]);
        assert_eq!(reading.age_ms(50), None);

        reading.record(failed(), 60, 61);
        assert_eq!(
            (good(&reading), failed_at(&reading)),
            (Some((1, 1000)), Some(60))
        );
        // The value is much older than the 5 ms that the clock suggests.
        assert_eq!(reading.age_ms(1005), None);

        reading.record(Ok(2), 70, 71);
        assert_eq!((good(&reading), failed_at(&reading)), (Some((2, 70)), None));
        assert_eq!(reading.age_ms(75), Some(5));

        // An attempt from before the clock was set back, stored after it.
        reading.record(Ok(3), 1010, 80);
        assert_eq!(good(&reading), Some((2, 70)));
    }

    #[test]
    fn a_value_is_current_if_it_says_how_the_computer_is_now() {
        let never: Reading<u32> = Reading::NEVER;
        assert!(!never.is_current(5));
        let mut reading = reading(&[(Ok(1), 1000, 1000)]);
        assert!(reading.is_current(1000) && reading.is_current(1000 + FRESH_MS));
        assert!(!reading.is_current(1001 + FRESH_MS));
        // The clock was set back, so nobody knows.
        assert!(!reading.is_current(999));
        reading.record(failed(), 1001, 1001);
        assert!(!reading.is_current(1001));
        let failed = super::tests::reading(&[(failed(), 1, 1)]);
        assert!(!failed.is_current(1));
    }

    #[test]
    fn processor_use_comes_from_the_difference_between_two_samples() {
        let ticks = |busy, idle| Ticks { busy, idle };
        let use_between = |a: Ticks, b: Ticks| b.busy_since(a).map(u16::from).ok();
        assert_eq!(use_between(ticks(5, 5), ticks(6, 7)), Some(3333));
        assert_eq!(use_between(ticks(5, 5), ticks(5, 6)), Some(0));
        assert_eq!(use_between(ticks(5, 5), ticks(6, 5)), Some(10_000));
        // Both counters pass their maximum.
        let last = u32::MAX;
        assert_eq!(use_between(ticks(last, last - 9), ticks(9, 80)), Some(1000));
        assert_eq!(use_between(ticks(5, 5), ticks(5, 5)), None);
        assert_eq!(use_between(ticks(5, 5), ticks(4, 900)), None);
        assert_eq!(use_between(ticks(5, 5), ticks(900, 4)), None);
    }
}
