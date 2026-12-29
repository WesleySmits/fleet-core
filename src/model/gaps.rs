use serde::{Deserialize, Serialize};

use super::history::{DayHistory, STEP_MS, STEPS};
use super::{Attempt, Millis, PairingId};
use crate::error::{Error, ErrorCode};

/// Why values are missing in the last day of one computer, as far as anything proves it. A
/// success removes nothing from it. It is a value of its own, because an older Fleet that adds
/// to a [`DayHistory`] would refuse one with more fields.
///
/// It has a fixed most size: the newest [`MOST`] of each kind, with messages of at most
/// [`MOST_CHARS`] characters.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Untrusted")]
pub struct Gaps {
    /// From old to new, by the last time of each.
    failures: Vec<Failed>,
    /// From old to new.
    slept: Vec<Slept>,
    /// What the last measurement of this computer saw. `None` for another computer.
    seen: Option<Seen>,
    /// Over which pairing the failures were seen. `None` for this computer itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pairing: Option<PairingId>,
}

/// Attempts in one step of the day that lack the same, for the same kind of reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Failed {
    pub first_ms: Millis,
    /// There can be a success between the first and the last.
    pub last_ms: Millis,
    /// What was not measured in any of these attempts.
    pub cpu: bool,
    pub memory: bool,
    pub disk: bool,
    /// Of the last one.
    pub error: Error,
}

impl Failed {
    /// Of the processor, the memory and the disk.
    pub fn lacks(&self) -> [bool; 3] {
        [self.cpu, self.memory, self.disk]
    }
}

/// The computer slept this long at some time between two measurements.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Slept {
    pub from_ms: Millis,
    pub until_ms: Millis,
    pub slept_ms: Millis,
}

/// How long a computer slept in all since it started.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sleep {
    /// Another one each time that the computer starts.
    pub boot: String,
    pub slept_ms: Millis,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Seen {
    at_ms: Millis,
    sleep: Sleep,
}

/// How many failures are kept, and how many times of sleep.
pub const MOST: usize = 200;
const MOST_CHARS: usize = 300;

/// A shorter sleep explains no gap that anybody sees.
const SHORTEST_MS: Millis = 60 * 1000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Untrusted {
    failures: Vec<Failed>,
    slept: Vec<Slept>,
    seen: Option<Seen>,
    pairing: Option<PairingId>,
}

impl TryFrom<Untrusted> for Gaps {
    type Error = Error;

    fn try_from(gaps: Untrusted) -> Result<Self, Error> {
        let Untrusted {
            failures,
            slept,
            seen,
            pairing,
        } = gaps;
        let is_failure = |one: &Failed| {
            one.first_ms <= one.last_ms
                && one.first_ms / STEP_MS == one.last_ms / STEP_MS
                && (one.cpu || one.memory || one.disk)
                && one.error.to_string().chars().count() <= MOST_CHARS
        };
        let is_sleep = |one: &Slept| {
            let time = one.until_ms.checked_sub(one.from_ms);
            time.is_some_and(|time| (SHORTEST_MS..=time).contains(&one.slept_ms))
        };
        let is_sound = failures.len().max(slept.len()) <= MOST
            && failures.is_sorted_by_key(|one| one.last_ms)
            && slept.is_sorted_by_key(|one| one.until_ms)
            && failures.iter().all(is_failure)
            && slept.iter().all(is_sleep);
        match is_sound {
            true => Ok(Self {
                failures,
                slept,
                seen,
                pairing,
            }),
            false => Err(Error::new(
                ErrorCode::InvalidValue,
                "these reasons for gaps contradict themselves",
            )),
        }
    }
}

impl Gaps {
    /// The same as part of the day until `now`. Like [`DayHistory::moved_to`], it drops what is
    /// older, and what lies in the future because the clock was set back.
    pub fn moved_to(&self, now: Millis) -> Self {
        let start = (now / STEP_MS).saturating_sub(STEPS as Millis - 1) * STEP_MS;
        let is_in = |last: Millis| (start..=now).contains(&last);
        let failures = self.failures.iter().filter(|one| is_in(one.last_ms));
        let slept = self.slept.iter().filter(|one| is_in(one.until_ms));
        Self {
            failures: failures.cloned().collect(),
            slept: slept.copied().collect(),
            seen: self.seen.clone().filter(|seen| seen.at_ms <= now),
            pairing: self.pairing.clone(),
        }
    }

    /// Moves to `now` and adds why this attempt lacks something. `sleep` is what the computer
    /// told right after it, if it measured itself. An attempt that is added again, or in
    /// another order, makes no difference for the failures.
    pub fn record(&mut self, attempt: &Attempt, sleep: Option<Sleep>, now: Millis) {
        *self = self.moved_to(now);
        let at = attempt.at_ms;
        let oldest = (now / STEP_MS).saturating_sub(STEPS as Millis - 1) * STEP_MS;
        if !(oldest..=now).contains(&at) {
            return;
        }
        let errors = [
            attempt.cpu.as_ref().err(),
            attempt.memory.as_ref().err(),
            attempt.disk.as_ref().err(),
        ];
        let errors = errors.map(|error| error.map(|error| error.shortened(MOST_CHARS)));
        for (part, error) in errors.iter().enumerate() {
            // Once for all the parts that have it.
            if let Some(error) = error
                && !errors[..part].contains(&Some(error.clone()))
            {
                let lacks = errors.each_ref().map(|one| one.as_ref() == Some(error));
                self.fail(at, lacks, error.clone());
            }
        }
        if let Some(sleep) = sleep {
            self.see(at, sleep);
        }
        self.failures.sort_by_key(|one| (one.last_ms, one.first_ms));
        // Two can overlap after the clock was set back.
        self.slept.sort_by_key(|one| one.until_ms);
        let too_many = |length: usize| length.saturating_sub(MOST);
        self.failures.drain(..too_many(self.failures.len()));
        self.slept.drain(..too_many(self.slept.len()));
    }

    /// Adds that these parts were not measured because of `error`. Two with the same code can have
    /// nothing to do with each other, so it only joins those that lack the same parts.
    fn fail(&mut self, at: Millis, [cpu, memory, disk]: [bool; 3], error: Error) {
        let is_known = |one: &&mut Failed| {
            one.error.code == error.code
                && one.lacks() == [cpu, memory, disk]
                && one.last_ms / STEP_MS == at / STEP_MS
        };
        match self.failures.iter_mut().find(is_known) {
            Some(one) => {
                if (at, error.to_string()) > (one.last_ms, one.error.to_string()) {
                    one.error = error;
                }
                one.first_ms = one.first_ms.min(at);
                one.last_ms = one.last_ms.max(at);
            }
            None => self.failures.push(Failed {
                first_ms: at,
                last_ms: at,
                cpu,
                memory,
                disk,
                error,
            }),
        }
    }

    fn see(&mut self, at_ms: Millis, sleep: Sleep) {
        if let Some(seen) = &self.seen {
            let Some(time) = at_ms.checked_sub(seen.at_ms).filter(|time| *time > 0) else {
                return;
            };
            // After a new start the count begins again, and nobody knows how long it was off.
            let is_same = seen.sleep.boot == sleep.boot;
            let slept = sleep.slept_ms.checked_sub(seen.sleep.slept_ms);
            // It cannot sleep longer than the time that passed. If so, somebody set the clock.
            let is_possible = |slept: &Millis| (SHORTEST_MS..=time).contains(slept);
            if let Some(slept_ms) = slept.filter(is_possible).filter(|_| is_same) {
                self.slept.push(Slept {
                    from_ms: seen.at_ms,
                    until_ms: at_ms,
                    slept_ms,
                });
            }
        }
        self.seen = Some(Seen { at_ms, sleep });
    }

    /// Without reasons yet, for what is measured over this pairing.
    pub(crate) fn over(pairing: Option<PairingId>) -> Self {
        Self {
            pairing,
            ..Self::default()
        }
    }

    /// Whether this came over the pairing that there is now. An older Fleet that pairs again
    /// does not know that there is more to forget. After a pairing has ended, what is known can
    /// still be shown.
    pub(crate) fn is_over(&self, pairing: Option<&PairingId>) -> bool {
        pairing.is_none() || pairing == self.pairing.as_ref()
    }

    /// Only what belongs to `day`, which gets every attempt first. It can have started again.
    pub fn of(mut self, day: &DayHistory) -> Self {
        self.failures.retain(|one| day.has_failed(one.last_ms));
        self
    }

    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Only what another computer needs to know, on the day until `now`.
    pub(crate) fn for_another(&self, now: Millis) -> Self {
        Self {
            seen: None,
            ..self.moved_to(now)
        }
    }

    /// The failures and the times of sleep on the day until `now`. If the clock that these come
    /// from can be ahead, what is until `until` is not from the future.
    pub(crate) fn shown(&self, now: Millis, until: Millis) -> (Vec<Failed>, Vec<Slept>) {
        let mut moved = self.clone();
        for one in &mut moved.failures {
            // The day leaves out a step that did not begin yet, and so does this.
            let is_begun = one.last_ms / STEP_MS == now / STEP_MS;
            if is_begun && (now..=until).contains(&one.last_ms) {
                one.last_ms = now;
                one.first_ms = one.first_ms.min(now);
            }
        }
        // A sleep that ends later than `now` waits until then. Moved, it would seem longer than it
        // was, or lie over the one before.
        let moved = moved.moved_to(now);
        (moved.failures, moved.slept)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{BasisPoints, Usage};

    const MINUTE: Millis = 60 * 1000;
    /// Halfway a step.
    const NOW: Millis = 2_000_000 * STEP_MS + STEP_MS / 2;

    fn attempt(at_ms: Millis, cpu: Option<(ErrorCode, &str)>) -> Attempt {
        Attempt {
            at_ms,
            cpu: match cpu {
                Some((code, message)) => Err(Error::new(code, message)),
                None => BasisPoints::try_from(100),
            },
            memory: Usage::new(1, 4),
            disk: Usage::new(1, 2),
        }
    }

    fn silent(at_ms: Millis, message: &str) -> Attempt {
        let error = Error::new(ErrorCode::NotReachable, message);
        Attempt {
            at_ms,
            cpu: Err(error.clone()),
            memory: Err(error.clone()),
            disk: Err(error),
        }
    }

    fn recorded(attempts: &[Attempt]) -> Gaps {
        let mut gaps = Gaps::default();
        for attempt in attempts {
            gaps.record(attempt, None, NOW);
        }
        gaps
    }

    /// Each reason: how long ago it was first and last, what was missing, and its text.
    fn told(gaps: &Gaps) -> Vec<(Millis, Millis, [bool; 3], String)> {
        let failures = gaps.failures.iter().map(|one| {
            let text = one.error.to_string();
            (NOW - one.first_ms, NOW - one.last_ms, one.lacks(), text)
        });
        failures.collect()
    }

    #[test]
    fn a_reason_stays_after_a_success() {
        let gaps = recorded(&[
            silent(NOW - 3, "it is off"),
            attempt(NOW - 2, Some((ErrorCode::Internal, "no sensor"))),
            attempt(NOW - 1, None),
        ]);
        let all = (3, 3, [true; 3], "it is off".into());
        assert_eq!(
            told(&gaps),
            [all, (2, 2, [true, false, false], "no sensor".into())]
        );
    }

    #[test]
    fn the_same_reason_is_told_once_for_each_step() {
        let mut attempts = vec![
            silent(NOW - STEP_MS, "an hour"),
            silent(NOW - 3, "first"),
            attempt(NOW - 2, None),
            silent(NOW - 1, "last"),
            silent(NOW - 2, "between"),
        ];
        let expected = [
            (STEP_MS, STEP_MS, [true; 3], "an hour".into()),
            (3, 1, [true; 3], "last".into()),
        ];
        assert_eq!(told(&recorded(&attempts)), expected);
        attempts.reverse();
        assert_eq!(told(&recorded(&attempts)), expected);
        // Again, all of them.
        attempts.extend(attempts.clone());
        assert_eq!(told(&recorded(&attempts)), expected);
    }

    #[test]
    fn a_value_never_gets_the_reason_of_another_one() {
        let broken = |text: &str| Error::new(ErrorCode::Internal, text);
        let mut one = attempt(NOW - 3, Some((ErrorCode::Internal, "no line")));
        one.disk = Err(broken("no home"));
        let mut other = attempt(NOW - 2, None);
        other.memory = Err(broken("no pages"));
        let mut both = attempt(NOW - 1, Some((ErrorCode::Internal, "busy")));
        both.memory = Err(broken("busy"));
        let mut attempts = vec![one, other, both];
        let mut expected = vec![
            (3, 3, [true, false, false], "no line".into()),
            (3, 3, [false, false, true], "no home".into()),
            (2, 2, [false, true, false], "no pages".into()),
            (1, 1, [true, true, false], "busy".into()),
        ];
        assert_eq!(told(&recorded(&attempts)), expected);
        attempts.reverse();
        attempts.extend(attempts.clone());
        assert_eq!(told(&recorded(&attempts)), expected);
        // The same value again, so then the last message is enough.
        attempts.push(attempt(NOW, Some((ErrorCode::Internal, "no core"))));
        expected[0] = (3, 0, [true, false, false], "no core".into());
        expected.rotate_left(1);
        assert_eq!(told(&recorded(&attempts)), expected);
    }

    #[test]
    fn what_is_older_than_a_day_or_from_the_future_goes() {
        let mut gaps = recorded(&[silent(NOW - 95 * STEP_MS, "old"), silent(NOW, "now")]);
        assert_eq!(gaps.failures.len(), 2);
        assert_eq!(gaps.moved_to(NOW + STEP_MS).failures.len(), 1);
        assert_eq!(gaps.moved_to(NOW - 1).failures.len(), 1);
        gaps.record(&silent(NOW + 1, "later"), None, NOW);
        gaps.record(&silent(NOW - 96 * STEP_MS, "too old"), None, NOW);
        assert_eq!(gaps.failures.len(), 2);
    }

    #[test]
    fn it_has_a_most_size() {
        let codes = [
            ErrorCode::Busy,
            ErrorCode::Internal,
            ErrorCode::NotPaired,
            ErrorCode::TimedOut,
        ];
        let long = "🦀".repeat(900);
        let mut gaps = Gaps::default();
        for step in (0..STEPS as Millis).rev() {
            for (more, code) in codes.into_iter().enumerate() {
                let at = NOW - step * STEP_MS - more as Millis;
                gaps.record(&attempt(at, Some((code, &long))), None, NOW);
            }
        }
        assert_eq!(gaps.failures.len(), MOST);
        assert_eq!(gaps.failures.last().unwrap().last_ms, NOW);
        let is_short = |one: &Failed| one.error.to_string().chars().count() == MOST_CHARS;
        assert!(gaps.failures.iter().all(is_short));
        for number in 0..=MOST as Millis {
            let at = NOW - (MOST as Millis - number) * SHORTEST_MS;
            let sleep = sleep("a", number);
            gaps.record(&attempt(at, None), sleep, NOW);
        }
        assert_eq!(gaps.slept.len(), MOST);
        let text = serde_json::to_string(&gaps).unwrap();
        // Two of these and the averages have to fit in one document.
        assert!(text.len() < 300_000, "{}", text.len());
        assert_eq!(serde_json::from_str::<Gaps>(&text).unwrap(), gaps);
    }

    fn sleep(boot: &str, minutes: Millis) -> Option<Sleep> {
        Some(Sleep {
            boot: boot.into(),
            slept_ms: minutes * MINUTE,
        })
    }

    #[test]
    fn only_a_sleep_that_the_system_counted_is_told() {
        let seen = |all: &[(Millis, &str, Millis)]| {
            let mut gaps = Gaps::default();
            for (ago, boot, slept) in all {
                let at = NOW - ago * MINUTE;
                gaps.record(&attempt(at, None), sleep(boot, *slept), NOW);
            }
            let slept = gaps.slept.iter();
            let slept = slept.map(|one| {
                let ago = |at: Millis| (NOW - at) / MINUTE;
                (ago(one.from_ms), ago(one.until_ms), one.slept_ms / MINUTE)
            });
            slept.collect::<Vec<_>>()
        };
        // It says nothing about the time before the first measurement.
        assert_eq!(seen(&[(60, "a", 500)]), []);
        // Nobody measured for an hour, and it was awake.
        assert_eq!(seen(&[(60, "a", 5), (0, "a", 5)]), []);
        let twice = [(60, "a", 5), (20, "a", 40), (19, "a", 40), (0, "a", 41)];
        assert_eq!(seen(&twice), [(60, 20, 35), (19, 0, 1)]);
        // It was off, or somebody set the clock.
        assert_eq!(seen(&[(60, "a", 5), (0, "b", 40)]), []);
        assert_eq!(seen(&[(60, "a", 5), (0, "a", 70)]), []);
        assert_eq!(seen(&[(60, "a", 5), (0, "a", 4)]), []);
        // One that was stored too late explains nothing and changes nothing.
        let late = [(60, "a", 5), (0, "a", 5), (30, "a", 5), (0, "a", 5)];
        assert_eq!(seen(&late), []);
    }

    #[test]
    fn a_clock_that_is_ahead_takes_nothing_away() {
        let mut gaps = Gaps::default();
        gaps.record(&silent(NOW - 1, "off"), sleep("a", 0), NOW);
        let at = NOW + 5 * MINUTE;
        gaps.record(&silent(at, "off"), sleep("a", 3), at);
        let now = at - MINUTE / 2;
        assert_eq!(gaps.shown(now, now).0.len(), 0);
        let (failures, slept) = gaps.shown(now, at);
        assert_eq!((failures[0].last_ms, slept.len()), (now, 0));
        assert_eq!(gaps.shown(at, at).1, gaps.slept);
        assert_eq!(gaps.for_another(at).seen, None);

        // Here the next step has not begun, so the one before it did not fail.
        let next = (NOW / STEP_MS + 1) * STEP_MS;
        gaps = Gaps::default();
        gaps.record(&silent(next + 1, "off"), None, next + 1);
        assert_eq!(gaps.shown(next, next + 1).0.len(), 1);
        assert_eq!(gaps.shown(next - 1, next + 1).0, []);
    }

    #[test]
    fn what_contradicts_itself_is_refused() {
        let gaps = recorded(&[silent(NOW, "off")]);
        let good = serde_json::to_value(&gaps).unwrap();
        let with = |path: &str, value: serde_json::Value| {
            let mut changed = good.clone();
            *changed.pointer_mut(path).unwrap() = value;
            serde_json::from_value::<Gaps>(changed).is_ok()
        };
        assert!(with("/failures/0/first_ms", (NOW - 1).into()));
        assert!(!with("/failures/0/first_ms", (NOW + 1).into()));
        assert!(!with("/failures/0/first_ms", (NOW - STEP_MS).into()));
        assert!(!with("/failures/0/error/message", "x".repeat(301).into()));
        let slept = |slept: Millis| serde_json::json!([{"from_ms": NOW - STEP_MS, "until_ms": NOW, "slept_ms": slept}]);
        assert!(with("/slept", slept(STEP_MS)));
        assert!(!with("/slept", slept(STEP_MS + 1)));
        assert!(!with("/slept", slept(1)));
    }
}
