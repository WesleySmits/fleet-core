use super::*;
use crate::model::Usage;

const HOUR: Millis = 60 * MINUTE_MS;
/// The start of a step of the day.
const EDGE: Millis = 2_000_000 * STEP_MS;
/// Halfway a step of the day and a minute.
const NOW: Millis = EDGE + STEP_MS / 2;

type Made = (Millis, [Option<u16>; 3]);

/// `None` is a value that could not be measured.
fn attempt((at_ms, values): Made) -> Attempt {
    let failed = || Error::new(ErrorCode::Internal, "no sensor");
    let usage = |part: Option<u16>| Usage::new(part.ok_or_else(failed)?.into(), 10_000);
    Attempt {
        at_ms,
        cpu: values[0].ok_or_else(failed).and_then(BasisPoints::try_from),
        memory: usage(values[1]),
        disk: usage(values[2]),
    }
}

/// Both in the order in which Fleet stores them.
fn recorded(made: &[Made], now: Millis) -> (DayHistory, Averages) {
    let (mut day, mut averages) = (DayHistory::empty(now), Averages::empty(now));
    for one in made {
        day.record(&attempt(*one), now);
        assert!(averages.belongs_to(&day, now));
        averages.record(&attempt(*one), now);
        assert!(averages.belongs_to(&day, now));
    }
    (day, averages)
}

fn all(value: u16) -> [Option<u16>; 3] {
    [Some(value); 3]
}

/// The steps of the processor with a value: how many steps ago, the highest, its
/// moment, the sum and the count.
type Step = (usize, u16, Option<Millis>, u64, u32);

fn cpu(series: &Series) -> Vec<Step> {
    let last = series.failed.len() - 1;
    let step = |step: usize| {
        let track = &series.cpu;
        let highest = track.highest[step]?.into();
        let at = track.highest_at_ms[step];
        Some((last - step, highest, at, track.sum[step], track.count[step]))
    };
    (0..=last).filter_map(step).collect()
}

/// Numbers that look random and are the same in each test.
struct Dice(u64);

impl Dice {
    fn below(&mut self, end: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005) + 1;
        (self.0 >> 33) % end
    }

    fn values(&mut self) -> [Option<u16>; 3] {
        [(); 3].map(|()| (self.below(4) > 0).then(|| self.below(6) as u16 * 2000))
    }

    fn shuffle<T>(&mut self, list: &mut [T]) {
        for last in (1..list.len()).rev() {
            list.swap(last, self.below(last as u64 + 1) as usize);
        }
    }
}

/// The rule itself, without any storing in between.
fn is_right(series: &Series, made: &[Made], now: Millis) {
    for step in 0..series.failed.len() {
        let start = series.start_ms + step as Millis * series.step_ms;
        let within = |at: Millis| (start..start + series.step_ms).contains(&at) && at <= now;
        let mut within: Vec<_> = made.iter().filter(|(at, _)| within(*at)).collect();
        within.sort();
        within.dedup();
        for (which, track) in series.tracks().into_iter().enumerate() {
            let values = within
                .iter()
                .filter_map(|(at, all)| Some((all[which]?, *at)));
            let values: Vec<_> = values.collect();
            let highest = values
                .iter()
                .max_by_key(|(value, at)| (*value, Reverse(*at)));
            assert_eq!(track.highest[step].map(u16::from), highest.map(|one| one.0));
            assert_eq!(track.highest_at_ms[step], highest.map(|one| one.1));
            let sum = values
                .iter()
                .map(|(value, _)| u64::from(*value))
                .sum::<u64>();
            assert_eq!(
                (track.sum[step], track.count[step] as usize),
                (sum, values.len())
            );
        }
        let failed = within.iter().any(|(_, values)| values.contains(&None));
        assert_eq!(series.failed[step], failed);
    }
}

#[test]
fn every_order_and_repetition_of_attempts_gives_the_same_averages() {
    for seed in 0..300 {
        let mut dice = Dice(seed);
        // Few steps and moments, so that attempts meet in one step, also at the same
        // millisecond with other values.
        let made: Vec<Made> = (0..1 + dice.below(LATEST as u64))
            .map(|_| {
                let steps = [0, 1, 59, 60, 95 * 15, 96 * 15][dice.below(6) as usize];
                let at = NOW - steps * MINUTE_MS - dice.below(8) * MINUTE_MS / 16;
                (at, dice.values())
            })
            .collect();
        let mut first = None;
        for _ in 0..4 {
            let mut order = made.clone();
            for _ in 0..dice.below(9) {
                order.push(made[dice.below(made.len() as u64) as usize]);
            }
            dice.shuffle(&mut order);
            // Stored at once, or each as early as the clock allows.
            for at_once in [true, false] {
                let mut now = if at_once { NOW } else { 0 };
                let mut averages = Averages::empty(now);
                for one in &order {
                    now = now.max(one.0);
                    averages.record(&attempt(*one), now);
                }
                let averages = averages.moved_to(NOW);
                is_right(&averages.day, &made, NOW);
                is_right(&averages.hour, &made, NOW);
                let sums = (averages.day, averages.hour);
                assert_eq!(first.get_or_insert_with(|| sums.clone()), &sums);
            }
        }
    }
}

/// More than are remembered, each stored a bit later than others that are newer, and
/// some of them twice. So it goes when processes measure at the same time.
#[test]
fn any_number_of_attempts_counts_once_if_none_is_much_later_than_the_others() {
    for seed in 0..8 {
        let mut dice = Dice(seed);
        let made: Vec<Made> = (0..3000)
            .map(|number| {
                (
                    NOW - (3000 - number) * 1500 - dice.below(1000),
                    dice.values(),
                )
            })
            .collect();
        let mut order = made.clone();
        for some in order.chunks_mut(LATEST / 2) {
            dice.shuffle(some);
        }
        let mut averages = Averages::empty(0);
        let mut now = 0;
        for (number, one) in order.iter().enumerate() {
            now = now.max(one.0);
            averages.record(&attempt(*one), now);
            averages.record(&attempt(order[number.saturating_sub(5)]), now);
        }
        let averages = averages.moved_to(NOW);
        is_right(&averages.day, &made, NOW);
        is_right(&averages.hour, &made, NOW);
        assert_eq!(averages.latest.len(), LATEST);
    }
}

#[test]
fn an_attempt_that_comes_after_64_newer_ones_is_in_no_average_but_can_be_the_highest() {
    let newer = (0..65).map(|number| (EDGE + number, all(100)));
    let (_, mut averages) = recorded(&newer.collect::<Vec<_>>(), NOW);
    let average = |averages: &Averages| averages.day.cpu.average().unwrap().1;
    assert_eq!(average(&averages), 65);
    // The first one again, and one that was never there.
    averages.record(&attempt((EDGE, all(100))), NOW);
    assert_eq!(average(&averages), 65);
    averages.record(&attempt((EDGE - 1, all(9000))), NOW);
    assert_eq!(average(&averages), 65);
    assert_eq!(
        averages.day.cpu.average().unwrap().0,
        BasisPoints::try_from(100).unwrap()
    );
    assert_eq!(cpu(&averages.day)[0], (1, 9000, Some(EDGE - 1), 0, 0));
}

#[test]
fn an_average_covers_any_number_of_steps_and_every_measurement_weighs_the_same() {
    let made = [
        (NOW - 5 * HOUR, all(9000)),
        (NOW - 2, all(1000)),
        (NOW - 1, all(1001)),
        (NOW, all(1001)),
        (NOW, [None; 3]),
    ];
    let (_, averages) = recorded(&made, NOW);
    let number = |(value, count): (BasisPoints, u64)| (u16::from(value), count);
    assert_eq!(averages.day.cpu.average().map(number), Some((3000, 4)));
    assert_eq!(averages.hour.cpu.average().map(number), Some((1000, 3)));
    let highest = |track: &Track| track.highest().map(|(value, at)| (u16::from(value), at));
    assert_eq!(
        highest(&averages.day.disk),
        Some((9000, Some(NOW - 5 * HOUR)))
    );
    assert_eq!(highest(&averages.hour.disk), Some((1001, Some(NOW - 1))));
    assert_eq!(averages.since_ms, Some(NOW - 5 * HOUR));
    let none = Averages::empty(NOW).day.cpu;
    assert_eq!((none.average(), highest(&none)), (None, None));
}

/// The file of an older Fleet only has the highest values.
#[test]
fn what_only_the_day_knows_has_no_average_and_no_moment() {
    let old = [
        (NOW - HOUR, all(500)),
        (NOW - 1, [Some(8000), Some(1), None]),
    ];
    let (mut day, _) = recorded(&old, NOW);
    let mut averages = Averages::empty(NOW);
    for one in [(NOW, all(300)), (NOW + STEP_MS, all(400))] {
        day.record(&attempt(one), one.0);
        averages.record(&attempt(one), one.0);
    }
    let now = NOW + STEP_MS;
    let (since, shown, hour) = averages.shown(&day, now);
    assert_eq!(since, Some(NOW));
    let expected = [
        (5, 500, None, 0, 0),
        (1, 8000, None, 300, 1),
        (0, 400, Some(now), 400, 1),
    ];
    assert_eq!(cpu(&shown), expected);
    assert_eq!(shown.memory.highest_at_ms[94], Some(NOW));
    assert_eq!(shown.failed[93..], [false, true, false]);
    let expected = [(15, 300, Some(NOW), 300, 1), (0, 400, Some(now), 400, 1)];
    assert_eq!(cpu(&hour), expected);
    assert!(!hour.failed.contains(&true));
}

#[test]
fn averages_of_another_day_are_not_shown() {
    let (day, averages) = recorded(&[(NOW - HOUR, all(500)), (NOW, all(20))], NOW);
    assert!(averages.belongs_to(&day, NOW));
    for other in [
        vec![],
        vec![(NOW, all(20))],
        vec![(NOW - HOUR, all(499)), (NOW, all(20))],
    ] {
        let (day, _) = recorded(&other, NOW);
        assert!(!averages.belongs_to(&day, NOW));
        let (since, shown, hour) = averages.shown(&day, NOW);
        assert_eq!((since, shown.cpu.average()), (None, None));
        assert_eq!(cpu(&shown).len(), other.len());
        assert_eq!(hour, Averages::empty(NOW).hour);
        // Once these steps are gone, nothing says that it is another one.
        assert!(averages.belongs_to(&day, NOW + 25 * HOUR));
    }
    let (_, failed) = recorded(&[(NOW, [None; 3])], NOW);
    assert!(!failed.belongs_to(&day, NOW));
}

#[test]
fn a_clock_that_goes_back_and_forward_again_counts_nothing_twice() {
    let made = [
        (NOW - 3 * HOUR, all(10)),
        (EDGE, all(20)),
        (NOW - 1000, all(30)),
        (NOW, all(40)),
    ];
    let (mut day, mut averages) = recorded(&made, NOW);
    let back = NOW - 1000;
    let moved = averages.moved_to(back);
    // The highest value stays, as in the day, but not a moment that is still to come.
    let expected = [(12, 10, Some(NOW - 3 * HOUR), 10, 1), (0, 40, None, 0, 0)];
    assert_eq!(cpu(&moved.day), expected);
    let expected = [(7, 20, Some(EDGE), 20, 1), (0, 40, None, 0, 0)];
    assert_eq!(cpu(&moved.hour), expected);
    assert_eq!(moved.moved_to(back), moved);
    assert!(moved.belongs_to(&day.moved_to(back), back));
    // The clock is back first, and then it goes on.
    for now in [back, NOW] {
        for one in [(back + 1, all(50)), (NOW, all(40)), (back, all(30))] {
            day.record(&attempt(one), now);
            averages.record(&attempt(one), now);
            assert!(averages.belongs_to(&day, now));
        }
    }
    // The one of before is known, so it is not added to the sum that began again.
    let last = cpu(&averages.day).pop();
    assert_eq!(last, Some((0, 50, Some(back + 1), 90, 2)));
    let long_ago = NOW - 72 * HOUR;
    assert_eq!(averages.moved_to(long_ago), Averages::empty(long_ago));
}

/// Then none of the remembered measurements is from before the time that it is now.
#[test]
fn what_is_measured_after_a_clock_went_far_back_counts() {
    let made: Vec<Made> = (0..70)
        .map(|number| (NOW - (69 - number) * MINUTE_MS / 2, all(500)))
        .collect();
    let (_, mut averages) = recorded(&made, NOW);
    let back = NOW - 2 * HOUR;
    for number in 0..3 {
        // Made just before it is stored, and stored twice.
        let (at, now) = (back + number * 1000, back + number * 1000 + 500);
        averages.record(&attempt((at, all(100))), now);
        averages.record(&attempt((at, all(100))), now);
        let count = number as u32 + 1;
        let expected = [(0, 100, Some(back), u64::from(count) * 100, count)];
        assert_eq!(cpu(&averages.day), expected);
        assert_eq!(cpu(&averages.hour), expected);
    }
}

#[test]
fn steps_go_when_their_time_has_passed() {
    let (_, averages) = recorded(&[(NOW, all(10)), (NOW - HOUR, all(20))], NOW);
    assert_eq!(cpu(&averages.hour).len(), 1);
    let end = EDGE + STEP_MS;
    let later = averages.moved_to(end + 94 * STEP_MS);
    assert_eq!((cpu(&later.day).len(), cpu(&later.hour).len()), (1, 0));
    for later in [NOW + 24 * HOUR, Millis::MAX] {
        let moved = averages.moved_to(later);
        assert!(cpu(&moved.day).is_empty() && cpu(&moved.hour).is_empty());
    }
    // From the future and from before this day.
    let (_, none) = recorded(&[(NOW + 1, all(1)), (NOW - 25 * HOUR, all(1))], NOW);
    assert_eq!(none, Averages::empty(NOW));
}

#[test]
fn only_averages_that_can_be_true_are_read() {
    let made: Vec<Made> = (0..70)
        .map(|number| (NOW - 69 + number, all(500)))
        .collect();
    let (_, good) = recorded(&made, NOW);
    let json = serde_json::to_value(&good).unwrap();
    assert_eq!(Averages::deserialize(&json).unwrap(), good);
    let last = |field: &str, value| (format!("/day/cpu/{field}/95"), value);
    let wrong = [
        ("/day/start_ms".to_owned(), serde_json::json!(EDGE)),
        ("/hour/step_ms".to_owned(), serde_json::json!(0)),
        ("/hour/start_ms".to_owned(), serde_json::json!(1)),
        ("/hour/failed".to_owned(), serde_json::json!([])),
        ("/day/memory/sum".to_owned(), serde_json::json!([])),
        last("highest", serde_json::json!(null)),
        last("highest", serde_json::json!(499)),
        last("highest_at_ms", serde_json::json!(EDGE - 1)),
        last("sum", serde_json::json!(u64::MAX)),
        last("count", serde_json::json!(69)),
        ("/latest/0/0".to_owned(), serde_json::json!(NOW)),
        ("/latest/0/1/0".to_owned(), serde_json::json!(10_001)),
    ];
    for (place, value) in wrong {
        let mut json = json.clone();
        *json.pointer_mut(&place).unwrap() = value;
        assert!(Averages::deserialize(&json).is_err(), "{place}");
    }
}
