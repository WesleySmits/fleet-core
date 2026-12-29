use serde::{Deserialize, Serialize};

use super::{Attempt, BasisPoints, Millis};
use crate::error::{Error, ErrorCode};

pub(super) const STEP_MS: Millis = 15 * 60 * 1000;
/// One day.
pub(super) const STEPS: usize = 96;
const STEPS_PER_HOUR: usize = 4;

/// The last day of one computer in steps of 15 minutes, which start at whole
/// multiples of that since 1970. The last step is the current one. It has the same
/// size however often somebody measures.
///
/// A step keeps the highest value, which hides no peak. It also makes the order
/// in which processes store their attempts irrelevant, and an attempt that is
/// added twice counts once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Untrusted")]
pub struct DayHistory {
    start_ms: Millis,
    /// Always the same. It is there for programs that read this.
    step_ms: Millis,
    cpu: Vec<Option<BasisPoints>>,
    memory: Vec<Option<BasisPoints>>,
    disk: Vec<Option<BasisPoints>>,
    /// Whether at least one value could not be measured in an attempt. A step
    /// without a value and without a failure is one in which nobody measured.
    pub(super) failed: Vec<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Untrusted {
    start_ms: Millis,
    step_ms: Millis,
    cpu: Vec<Option<BasisPoints>>,
    memory: Vec<Option<BasisPoints>>,
    disk: Vec<Option<BasisPoints>>,
    failed: Vec<bool>,
}

impl TryFrom<Untrusted> for DayHistory {
    type Error = Error;

    fn try_from(history: Untrusted) -> Result<Self, Error> {
        let Untrusted {
            start_ms,
            step_ms,
            cpu,
            memory,
            disk,
            failed,
        } = history;
        let lengths = [cpu.len(), memory.len(), disk.len(), failed.len()];
        if step_ms != STEP_MS || start_ms % STEP_MS != 0 || lengths != [STEPS; 4] {
            let message = "a history has to be one day in whole steps of 15 minutes";
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        Ok(Self {
            start_ms,
            step_ms,
            cpu,
            memory,
            disk,
            failed,
        })
    }
}

impl DayHistory {
    /// The day until `now`, in which nobody measured.
    pub fn empty(now: Millis) -> Self {
        Self {
            // Only a clock in the first day of 1970 has too few steps before it.
            start_ms: (now / STEP_MS).saturating_sub(STEPS as Millis - 1) * STEP_MS,
            step_ms: STEP_MS,
            cpu: vec![None; STEPS],
            memory: vec![None; STEPS],
            disk: vec![None; STEPS],
            failed: vec![false; STEPS],
        }
    }

    /// The same history as part of the day until `now`. What lies outside that day
    /// is dropped: before it, and also after it if the clock was set back.
    pub fn moved_to(&self, now: Millis) -> Self {
        let mut moved = Self::empty(now);
        for step in 0..STEPS {
            let at = moved.start_ms + step as Millis * STEP_MS;
            if let Some(old) = self.step(at).filter(|_| at <= now) {
                moved.cpu[step] = self.cpu[old];
                moved.memory[step] = self.memory[old];
                moved.disk[step] = self.disk[old];
                moved.failed[step] = self.failed[old];
            }
        }
        moved
    }

    /// Moves to `now` and adds an attempt to the step of its own time. One from
    /// before this day adds nothing. Neither does one from the future, which means
    /// that the clock was set back since.
    pub fn record(&mut self, attempt: &Attempt, now: Millis) {
        *self = self.moved_to(now);
        let Some(step) = self.step(attempt.at_ms).filter(|_| attempt.at_ms <= now) else {
            return;
        };
        let values = attempt.shares();
        self.failed[step] |= values.contains(&None);
        let [cpu, memory, disk] = values;
        // No value is less than any value.
        self.cpu[step] = self.cpu[step].max(cpu);
        self.memory[step] = self.memory[step].max(memory);
        self.disk[step] = self.disk[step].max(disk);
    }

    /// This and another history of the same computer, which hold different measurements:
    /// the day until `now` with both. It fills only steps in which one of them measured.
    pub fn with(&self, other: &Self, now: Millis) -> Self {
        let (mut both, other) = (self.moved_to(now), other.moved_to(now));
        for step in 0..STEPS {
            both.cpu[step] = both.cpu[step].max(other.cpu[step]);
            both.memory[step] = both.memory[step].max(other.memory[step]);
            both.disk[step] = both.disk[step].max(other.disk[step]);
            both.failed[step] |= other.failed[step];
        }
        both
    }

    /// Processor, memory and disk.
    pub(super) fn values(&self) -> [&Vec<Option<BasisPoints>>; 3] {
        [&self.cpu, &self.memory, &self.disk]
    }

    /// Whether an attempt failed in the step of this moment.
    pub(super) fn has_failed(&self, at: Millis) -> bool {
        self.step(at).is_some_and(|step| self.failed[step])
    }

    /// The step that this moment is in.
    fn step(&self, at: Millis) -> Option<usize> {
        let step = usize::try_from(at.checked_sub(self.start_ms)? / STEP_MS).ok()?;
        (step < STEPS).then_some(step)
    }

    /// Processor, memory and disk for people: one character for each four
    /// steps, which is an hour. The last one ends in the current step, so it covers
    /// the past 45 to 60 minutes. The scale is fixed, from 0 to 100%. An `x` is an
    /// hour with attempts that gave no value, a dot one without an attempt.
    pub fn lines(&self) -> [String; 3] {
        const SCALE: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        self.values().map(|values| {
            let hours = values.chunks(STEPS_PER_HOUR);
            let hours = hours.zip(self.failed.chunks(STEPS_PER_HOUR));
            hours
                .map(|(values, failed)| match values.iter().flatten().max() {
                    Some(highest) => {
                        let part = usize::from(u16::from(*highest)) * SCALE.len() / 10_000;
                        SCALE[part.min(SCALE.len() - 1)]
                    }
                    None if failed.contains(&true) => 'x',
                    None => '·',
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Usage;

    const HOUR: Millis = 60 * 60 * 1000;
    const DAY: Millis = 24 * HOUR;
    /// The start of a step.
    const EDGE: Millis = 2_000_000 * STEP_MS;
    /// Halfway a step.
    const NOW: Millis = EDGE + STEP_MS / 2;

    /// `None` is a value that could not be measured.
    fn attempt(at_ms: Millis, values: [Option<u16>; 3]) -> Attempt {
        let failed = || Error::new(ErrorCode::Internal, "no sensor");
        let usage = |part: Option<u16>| Usage::new(part.ok_or_else(failed)?.into(), 10_000);
        Attempt {
            at_ms,
            cpu: values[0].ok_or_else(failed).and_then(BasisPoints::try_from),
            memory: usage(values[1]),
            disk: usage(values[2]),
        }
    }

    fn numbers(values: &[Option<BasisPoints>]) -> Vec<Option<u16>> {
        values.iter().map(|value| value.map(u16::from)).collect()
    }

    /// The steps in which something happened: how many steps ago, the processor
    /// and whether something failed.
    fn cpu(history: &DayHistory) -> Vec<(usize, Option<u16>, bool)> {
        let steps = numbers(&history.cpu)
            .into_iter()
            .zip(history.failed.clone());
        let steps = steps.enumerate();
        let steps = steps.map(|(step, (value, failed))| (STEPS - 1 - step, value, failed));
        steps
            .filter(|(_, value, failed)| value.is_some() || *failed)
            .collect()
    }

    fn recorded(attempts: &[(Millis, u16)], now: Millis) -> DayHistory {
        let mut history = DayHistory::empty(now);
        for (at, value) in attempts {
            history.record(&attempt(*at, [Some(*value); 3]), now);
        }
        history
    }

    /// Numbers that look random and are the same in each test.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, end: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005) + 1;
            (self.0 >> 33) % end
        }
    }

    type Made = (Millis, [Option<u16>; 3]);

    /// The rule itself, without any storing in between.
    fn expected(made: &[Made], now: Millis) -> DayHistory {
        let mut history = DayHistory::empty(now);
        for step in 0..STEPS {
            let start = history.start_ms + step as Millis * STEP_MS;
            let within = |at: Millis| (start..start + STEP_MS).contains(&at) && at <= now;
            let within: Vec<_> = made.iter().filter(|(at, _)| within(*at)).collect();
            let highest = |which: usize| {
                let values = within.iter().filter_map(|(_, values)| values[which]);
                values.max().map(|v| BasisPoints::try_from(v).unwrap())
            };
            history.cpu[step] = highest(0);
            history.memory[step] = highest(1);
            history.disk[step] = highest(2);
            history.failed[step] = within.iter().any(|(_, values)| values.contains(&None));
        }
        history
    }

    #[test]
    fn every_order_and_repetition_of_attempts_gives_the_same_history() {
        for seed in 0..300 {
            let mut dice = Dice(seed);
            // Few steps and few values, so that attempts meet in one step.
            let made: Vec<Made> = (0..1 + dice.below(40))
                .map(|_| {
                    let mut value = || (dice.below(4) > 0).then(|| dice.below(6) as u16 * 2000);
                    let values = [value(), value(), value()];
                    let steps = [0, 1, 2, 94, 95, 96][dice.below(6) as usize];
                    let at = NOW - steps * STEP_MS - dice.below(STEP_MS / 2);
                    (at, values)
                })
                .collect();
            let expected = expected(&made, NOW);
            for _ in 0..4 {
                let mut order = made.clone();
                for _ in 0..dice.below(5) {
                    order.push(made[dice.below(made.len() as u64) as usize]);
                }
                for last in (1..order.len()).rev() {
                    order.swap(last, dice.below(last as u64 + 1) as usize);
                }
                // Stored at once, or each as early as the clock allows.
                for at_once in [true, false] {
                    let mut now = if at_once { NOW } else { 0 };
                    let mut history = DayHistory::empty(now);
                    for (at, values) in &order {
                        now = now.max(*at);
                        history.record(&attempt(*at, *values), now);
                    }
                    assert_eq!(history.moved_to(NOW), expected, "seed {seed}: {order:?}");
                }
            }
        }
    }

    #[test]
    fn the_highest_value_of_a_step_stays() {
        let mut history = recorded(&[(NOW, 5000), (NOW + 1, 200), (NOW + 2, 7000)], NOW + 2);
        history.record(&attempt(NOW + 3, [Some(1), Some(9000), None]), NOW + 3);
        assert_eq!(cpu(&history), [(0, Some(7000), true)]);
        assert_eq!(numbers(&history.memory)[STEPS - 1], Some(9000));
        assert_eq!(numbers(&history.disk)[STEPS - 1], Some(7000));
    }

    #[test]
    fn an_attempt_counts_at_its_own_time() {
        // It was stored one step later than it was made, and an hour later.
        let history = recorded(&[(EDGE - 1, 10), (EDGE, 20), (NOW - HOUR, 30)], NOW);
        let expected = [
            (4, Some(30), false),
            (1, Some(10), false),
            (0, Some(20), false),
        ];
        assert_eq!(cpu(&history), expected);
    }

    #[test]
    fn a_day_is_exactly_96_steps() {
        let oldest = EDGE - 95 * STEP_MS;
        assert_eq!(recorded(&[], NOW).start_ms, oldest);
        assert_eq!(recorded(&[], EDGE).start_ms, oldest);
        assert_eq!(recorded(&[], EDGE - 1).start_ms, oldest - STEP_MS);
        let history = recorded(&[(oldest - 1, 1), (oldest, 2), (NOW + 1, 3)], NOW);
        assert_eq!(cpu(&history), [(95, Some(2), false)]);
    }

    #[test]
    fn what_is_older_than_a_day_goes() {
        let history = recorded(&[(NOW, 10), (NOW - HOUR, 20)], NOW);
        // Nothing changes until the next step begins.
        assert_eq!(history.moved_to(EDGE + STEP_MS - 1), history);
        let next = history.moved_to(EDGE + STEP_MS);
        assert_eq!(cpu(&next), [(5, Some(20), false), (1, Some(10), false)]);
        let last = history.moved_to(EDGE + 95 * STEP_MS);
        assert_eq!(cpu(&last), [(95, Some(10), false)]);
        for later in [EDGE + DAY, NOW + 2 * DAY, Millis::MAX] {
            assert_eq!(history.moved_to(later), DayHistory::empty(later));
        }
    }

    #[test]
    fn a_clock_that_goes_back_and_forward_again_leaves_nothing_wrong() {
        let mut history = recorded(&[(NOW - 3 * HOUR, 10), (NOW, 20)], NOW);
        let back = NOW - 2 * HOUR;
        history.record(&attempt(back, [Some(30); 3]), back);
        assert_eq!(cpu(&history), [(4, Some(10), false), (0, Some(30), false)]);
        // Made before the clock was set back, and stored after it.
        history.record(&attempt(NOW, [Some(40); 3]), back);
        assert_eq!(cpu(&history), [(4, Some(10), false), (0, Some(30), false)]);

        history.record(&attempt(NOW, [Some(50); 3]), NOW);
        let expected = [
            (12, Some(10), false),
            (8, Some(30), false),
            (0, Some(50), false),
        ];
        assert_eq!(cpu(&history), expected);
        // More than a day back.
        let long_ago = NOW - 3 * DAY;
        assert_eq!(history.moved_to(long_ago), DayHistory::empty(long_ago));
    }

    #[test]
    fn a_clock_at_the_start_of_1970_works() {
        let mut history = DayHistory::empty(5);
        history.record(&attempt(2 * STEP_MS, [Some(10); 3]), 2 * STEP_MS);
        history.record(&attempt(1, [Some(20); 3]), STEP_MS);
        assert_eq!(history.start_ms, 0);
        assert_eq!(numbers(&history.cpu)[..3], [Some(20), None, None]);
    }

    #[test]
    fn not_measured_no_value_and_a_part_are_different() {
        let mut history = DayHistory::empty(NOW);
        history.record(&attempt(NOW - 2 * HOUR, [None; 3]), NOW);
        history.record(&attempt(NOW - HOUR, [Some(0), Some(5000), None]), NOW);
        history.record(&attempt(NOW, [Some(9000), Some(10_000), Some(1250)]), NOW);
        let [cpu, memory, disk] = history.lines();
        let none = "·".repeat(21);
        assert_eq!(cpu, format!("{none}x▁█"));
        assert_eq!(memory, format!("{none}x▅█"));
        assert_eq!(disk, format!("{none}xx▂"));

        let json = serde_json::to_value(&history).unwrap();
        let at = |step: usize| ["cpu", "disk", "failed"].map(|name| json[name][step].clone());
        let shown = [95 - 12, 95 - 8, 95 - 4, 95].map(|step| serde_json::json!(at(step)));
        let expected = [
            serde_json::json!([null, null, false]),
            serde_json::json!([null, null, true]),
            serde_json::json!([0, null, true]),
            serde_json::json!([9000, 1250, false]),
        ];
        assert_eq!(shown, expected);
    }

    #[test]
    fn a_line_shows_the_highest_value_of_each_hour_on_a_fixed_scale() {
        let line = |value| recorded(&[(NOW, value)], NOW).lines()[0].chars().last();
        for (value, shown) in [
            (0, '▁'),
            (1249, '▁'),
            (1250, '▂'),
            (4999, '▄'),
            (5000, '▅'),
            (8750, '█'),
            (10_000, '█'),
        ] {
            assert_eq!(line(value), Some(shown), "{value}");
        }
        // The first and the last step of one hour, and the last one before it.
        let steps = [(3, 0), (0, 9999), (4, 5000), (95, 3000)];
        let steps = steps.map(|(ago, value)| (NOW - ago * STEP_MS, value));
        let expected = format!("▃{}▅█", "·".repeat(21));
        assert_eq!(recorded(&steps, NOW).lines()[0], expected);
        // An hour with one value and one failure shows the value.
        let mut history = recorded(&[(NOW, 5000)], NOW);
        history.record(&attempt(NOW, [None; 3]), NOW);
        assert_eq!(history.lines()[0].chars().last(), Some('▅'));
    }

    #[test]
    fn only_a_whole_day_in_whole_steps_is_read() {
        let good = serde_json::to_value(recorded(&[(NOW, 5)], NOW)).unwrap();
        let read = |json: &serde_json::Value| DayHistory::deserialize(json);
        assert_eq!(read(&good).unwrap(), recorded(&[(NOW, 5)], NOW));
        for (field, wrong) in [
            ("start_ms", serde_json::json!(EDGE + 1)),
            ("step_ms", serde_json::json!(STEP_MS * 2)),
            ("cpu", serde_json::json!([])),
            ("memory", serde_json::json!(vec![0; STEPS + 1])),
            ("disk", serde_json::json!(vec![10_001; STEPS])),
            ("failed", serde_json::json!(vec![false; STEPS - 1])),
        ] {
            let mut json = good.clone();
            json[field] = wrong;
            assert!(read(&json).is_err(), "{field}");
        }
    }
}
