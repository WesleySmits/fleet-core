//! What another computer measured itself. Its day and averages come over the same trusted
//! connection as a measurement, and fill what nobody here could measure.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{both, is_damage, load, lock, usable};
use crate::contract::{self, Message};
use crate::error::{Error, ErrorCode};
use crate::look::Here;
use crate::model::{Averages, DayHistory, InstanceId, Millis, Series, Target, TargetId};
use crate::store::Store;

/// What another computer measured itself, as it told the last time. It stays apart from
/// what was measured from here: each time it is replaced as a whole, so nothing in it can
/// count twice, and the two are only put together to show them.
pub(super) fn theirs_file(target: &TargetId) -> String {
    format!("theirs/targets/{target}.json")
}

/// What a computer measured itself, with the time on its own clock.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnHistory {
    pub now_ms: Millis,
    pub(super) day: DayHistory,
    pub(super) averages: Averages,
}

/// What this computer measured itself in the last day. Only reads.
pub(crate) fn own(here: &Here<'_>) -> Result<OwnHistory, Error> {
    own_of(here.root, here.clock)
}

fn own_of(root: &Path, clock: impl FnOnce() -> Millis) -> Result<OwnHistory, Error> {
    let (averages, day) = match Store::open_existing(root)? {
        Some(store) => both(&store, None)?,
        None => (None, DayHistory::empty(0)),
    };
    let now_ms = clock();
    let averages = averages.unwrap_or_else(|| Averages::empty(now_ms));
    Ok(OwnHistory {
        now_ms,
        day: day.moved_to(now_ms),
        averages: averages.of_the_day(now_ms),
    })
}

impl OwnHistory {
    /// As [`Averages::shown`], at this moment on the clock here. The clock there can have
    /// been ahead when it answered, and that takes nothing out of an average.
    pub(super) fn shown(&self, now: Millis) -> (Option<Millis>, Series, Series) {
        let is_ahead = self.now_ms <= now.saturating_add(CLOCKS_APART_MS);
        let until = if is_ahead { self.now_ms.max(now) } else { now };
        self.averages.shown_until(&self.day, now, until)
    }
}

/// What another computer told about its own measurements.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Theirs {
    /// The installation of Fleet that it came from. An older Fleet that pairs again under
    /// the same name does not know that there is something to forget.
    instance: InstanceId,
    /// The last time that it was asked.
    asked_ms: Millis,
    /// When it told `own`.
    pub(super) read_ms: Option<Millis>,
    pub(super) own: Option<OwnHistory>,
    /// Why the last question gave nothing. `own` is then from before it.
    pub(super) error: Option<Error>,
}

impl Message for Theirs {
    const SCHEMA: &'static str = "fleet.their-history";
}

/// How often another computer is asked for what it measured itself. It answers with the
/// whole day, so nothing is lost if this is long.
const ASK_AGAIN_MS: Millis = 5 * 60 * 1000;

/// The clocks of two computers are never the same. With more than this between them, what
/// was measured there would end up at the wrong time here.
const CLOCKS_APART_MS: Millis = 60 * 1000;

/// What `known` reads about this computer from here, and what it told itself. Both are of the
/// same installation, also if somebody pairs with another one under this name in between.
pub(crate) fn beside_theirs<T>(
    store: &Store,
    target: &TargetId,
    known: impl FnOnce() -> T,
) -> (T, Result<Option<Theirs>, Error>) {
    beside(store, target, known, || {
        crate::remote::instance(store, target)
    })
}

fn beside<T>(
    store: &Store,
    target: &TargetId,
    known: impl FnOnce() -> T,
    paired: impl FnOnce() -> Result<Option<InstanceId>, Error>,
) -> (T, Result<Option<Theirs>, Error>) {
    // In this order. Whatever this one told was stored after all of an earlier installation
    // was forgotten. So `known` can only be of this one or of a later one, and then the
    // pairing is no longer that of this one.
    let theirs = load::<Theirs>(store, &theirs_file(target));
    let known = known();
    let theirs = theirs.and_then(|theirs| {
        let Some(theirs) = theirs else {
            return Ok(None);
        };
        // After the pairing has ended, what is known of that computer can still be shown.
        let paired = paired()?;
        let is_same = paired.is_none_or(|paired| paired == theirs.instance);
        Ok(is_same.then_some(theirs))
    });
    (known, theirs)
}

fn theirs(store: &Store, target: &TargetId) -> Result<Option<Theirs>, Error> {
    beside_theirs(store, target, || ()).1
}

/// Whether it is time to ask this computer for what it measured itself.
pub(crate) fn wants_theirs(store: &Store, target: &TargetId, now: Millis) -> bool {
    match theirs(store, target) {
        // One from the future comes from before the clock was set back.
        Ok(Some(theirs)) => now
            .checked_sub(theirs.asked_ms)
            .is_none_or(|age| age >= ASK_AGAIN_MS),
        Ok(None) => true,
        Err(e) => is_damage(e.code),
    }
}

/// Stores what this computer answered between two moments on the clock here. What it told
/// before stays if there is no answer now, or an older one.
pub(crate) fn keep_theirs(
    store: &Store,
    target: &Target,
    answer: Result<OwnHistory, Error>,
    (asked_ms, answered_ms): (Millis, Millis),
    still_right: impl FnOnce() -> Result<(), Error>,
    clock: impl FnOnce() -> Millis,
) -> Result<(), Error> {
    let _lock = lock(store, Some(&target.id))?;
    still_right()?;
    let (before, _) = usable(theirs(store, &target.id))?;
    let answer = answer.and_then(|own| {
        let earliest = asked_ms.saturating_sub(CLOCKS_APART_MS);
        let latest = answered_ms.saturating_add(CLOCKS_APART_MS);
        if (earliest..=latest).contains(&own.now_ms) {
            return Ok(own);
        }
        let message = format!(
            "the clock of {} differs too much from the one of this computer, so what it measured \
             itself has no place in the history here",
            target.id
        );
        Err(Error::new(ErrorCode::InvalidValue, message))
    });
    // Somebody else asked at the same time and was done first. The clock there tells which
    // answer is newer. A moment from the future is one from before the clock was set back.
    let meanwhile = asked_ms..=clock();
    let at_the_same_time = before.as_ref().filter(|before| {
        meanwhile.contains(&before.asked_ms)
            || before.read_ms.is_some_and(|read| meanwhile.contains(&read))
    });
    if let Some(before) = at_the_same_time {
        let is_newer = |own: &OwnHistory| {
            let known = before.own.as_ref();
            known.is_none_or(|known| known.now_ms < own.now_ms)
        };
        if !answer.as_ref().is_ok_and(is_newer) {
            return Ok(());
        }
    }
    let mut theirs = Theirs {
        instance: target.instance.clone(),
        asked_ms,
        read_ms: None,
        own: None,
        error: None,
    };
    match answer {
        Ok(own) => (theirs.read_ms, theirs.own) = (Some(answered_ms), Some(own)),
        Err(e) => {
            theirs.error = Some(e);
            if let Some(before) = before {
                (theirs.read_ms, theirs.own) = (before.read_ms, before.own);
            }
        }
    }
    store.replace(&theirs_file(&target.id), &contract::encode(&theirs)?)
}

/// The day that this computer told about itself. It can only add something to the one here,
/// so without it that is right all the same, and `fleet status --history` says what is wrong.
pub(crate) fn day_of(theirs: Result<Option<Theirs>, Error>) -> Option<DayHistory> {
    Some(theirs.ok()??.own?.day)
}

/// The same as it is stored, if it is of this installation.
pub(crate) fn day_from(store: &Store, target: &Target) -> Option<DayHistory> {
    let theirs = load::<Theirs>(store, &theirs_file(&target.id)).ok()?;
    day_of(Ok(
        theirs.filter(|theirs| theirs.instance == target.instance)
    ))
}

/// What the answer to `fleet status --history` has from another computer itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FromThere {
    /// When it told that last, on the clock here. `None` if it never did.
    pub read_ms: Option<Millis>,
    /// The first of its measurements that the averages know of, or `None` if there is none.
    pub since_ms: Option<Millis>,
    /// Why there is nothing newer, or nothing at all.
    pub error: Option<Error>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Attempt, BasisPoints, Usage};
    use crate::status::{StatusHistory, detailed, refresh};

    const MINUTE: Millis = 60 * 1000;
    const HOUR: Millis = 60 * MINUTE;
    /// Halfway a minute, in the middle of a quarter of an hour.
    const NOW: Millis = 2_000_000 * 15 * MINUTE + 7 * MINUTE + 30_000;

    fn attempt(at_ms: Millis, cpu: Option<u16>) -> Attempt {
        let error = || Error::new(ErrorCode::Internal, "no sensor");
        Attempt {
            at_ms,
            cpu: cpu.ok_or_else(error).and_then(BasisPoints::try_from),
            memory: Usage::new(1, 4),
            disk: Usage::new(1, 2),
        }
    }

    fn laptop(instance: char) -> Target {
        Target {
            id: "laptop".parse().unwrap(),
            instance: instance.to_string().repeat(32).parse().unwrap(),
        }
    }

    /// Two state folders: that of the controller and that of `laptop`.
    struct Both {
        _folder: tempfile::TempDir,
        here: Store,
        there: std::path::PathBuf,
    }

    impl Both {
        fn new() -> Self {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().canonicalize().unwrap();
            Self {
                here: Store::open(&path.join("here")).unwrap(),
                there: path.join("there"),
                _folder: folder,
            }
        }

        fn measure_there(&self, attempt: Attempt) {
            let at = attempt.at_ms;
            refresh(&Store::open(&self.there).unwrap(), None, || attempt, || at).unwrap();
        }

        fn measure_here(&self, attempt: Attempt) {
            let id = laptop('a').id;
            let at = attempt.at_ms;
            refresh(&self.here, Some(&id), || attempt, || at).unwrap();
        }

        /// What `laptop` answers if its clock is at `now_ms`.
        fn told(&self, now_ms: Millis) -> OwnHistory {
            own_of(&self.there, || now_ms).unwrap()
        }

        fn keep(&self, answer: Result<OwnHistory, Error>, now: Millis) {
            keep_theirs(
                &self.here,
                &laptop('a'),
                answer,
                (now, now),
                || Ok(()),
                || now,
            )
            .unwrap();
        }

        fn shown(&self, now: Millis) -> StatusHistory {
            detailed(&self.here, Some(&laptop('a').id), || now).unwrap()
        }
    }

    /// The steps of the day in which something happened, from now back: how many steps ago,
    /// the highest of the processor and whether an attempt failed. And how many count.
    fn day(shown: &StatusHistory) -> (Vec<(usize, Option<u64>, bool)>, u64) {
        let json = serde_json::to_value(&shown.day).unwrap();
        let steps = (0..96).rev().map(|step| {
            let highest = json["cpu"]["highest"][step].as_u64();
            (95 - step, highest, json["failed"][step].as_bool().unwrap())
        });
        let steps = steps.filter(|(_, highest, failed)| highest.is_some() || *failed);
        let count = shown.day.cpu.average().map_or(0, |(_, count)| count);
        (steps.collect(), count)
    }

    #[test]
    fn what_it_measured_itself_fills_the_gap_and_nothing_else() {
        let both = Both::new();
        both.measure_here(attempt(NOW - 3 * HOUR, Some(1000)));
        // Nobody here could ask, and then it slept for an hour.
        both.measure_there(attempt(NOW - 2 * HOUR, Some(9000)));
        both.measure_there(attempt(NOW - 2 * HOUR + MINUTE, None));
        both.measure_there(attempt(NOW - HOUR, Some(3000)));
        both.measure_here(attempt(NOW, Some(2000)));
        both.keep(Ok(both.told(NOW)), NOW);

        let shown = both.shown(NOW);
        let all = [
            (0, Some(2000), false),
            (4, Some(3000), false),
            (8, Some(9000), true),
            (12, Some(1000), false),
        ];
        assert_eq!(day(&shown), (all.to_vec(), 4));
        assert_eq!(shown.since_ms, Some(NOW - 3 * HOUR));
        assert_eq!(shown.day.cpu.highest().unwrap().1, Some(NOW - 2 * HOUR));
        let there = shown.from_there.unwrap();
        assert_eq!(there.read_ms, Some(NOW));
        assert_eq!(there.since_ms, Some(NOW - 2 * HOUR));
        assert_eq!(there.error, None);

        let id = laptop('a').id;
        let known = crate::status::history(&both.here, Some(&id)).unwrap();
        let known = known.with(&day_from(&both.here, &laptop('a')).unwrap(), NOW);
        let known = serde_json::to_value(&known).unwrap();
        let shown = serde_json::to_value(&both.shown(NOW).day).unwrap();
        assert_eq!(known["cpu"], shown["cpu"]["highest"]);
        assert_eq!(known["failed"], shown["failed"]);
    }

    #[test]
    fn nothing_counts_twice_however_often_it_tells() {
        let both = Both::new();
        both.measure_here(attempt(NOW - 1000, Some(1000)));
        // The same moment and value, but another measurement.
        both.measure_there(attempt(NOW - 1000, Some(1000)));
        for now in [NOW, NOW + 1, NOW + HOUR] {
            both.keep(Ok(both.told(now)), now);
            assert_eq!(day(&both.shown(now)).1, 2);
        }
        both.measure_there(attempt(NOW + HOUR, Some(5000)));
        both.keep(Ok(both.told(NOW + HOUR + 1)), NOW + HOUR + 1);
        assert_eq!(day(&both.shown(NOW + HOUR + 1)).1, 3);
        // After a day nothing of it is left.
        let later = both.shown(NOW + 26 * HOUR);
        assert_eq!(day(&later), (Vec::new(), 0));
        assert_eq!(later.from_there.unwrap().since_ms, None);
    }

    #[test]
    fn sums_and_minutes_are_of_both() {
        let both = Both::new();
        both.measure_here(attempt(NOW - 2 * MINUTE, Some(1000)));
        both.measure_there(attempt(NOW - 2 * MINUTE + 1, Some(4000)));
        both.measure_there(attempt(NOW - MINUTE, Some(5000)));
        both.keep(Ok(both.told(NOW)), NOW);
        let shown = both.shown(NOW);
        for series in [&shown.day, &shown.hour] {
            let (average, count) = series.cpu.average().unwrap();
            assert_eq!((u16::from(average), count), (3333, 3));
        }
        let hour = serde_json::to_value(&shown.hour.cpu).unwrap();
        let last = |name: &str| [&hour[name][57], &hour[name][58]].map(|one| one.as_u64());
        assert_eq!(last("highest"), [Some(4000), Some(5000)]);
        assert_eq!(last("sum"), [Some(5000), Some(5000)]);
        assert_eq!(last("count"), [Some(2), Some(1)]);
    }

    /// It is measured there every minute, so the last one is nearly always from the future
    /// here if the clock there is ahead.
    #[test]
    fn a_clock_that_is_a_bit_ahead_takes_nothing_out_of_an_average() {
        let both = Both::new();
        let ahead = NOW + CLOCKS_APART_MS;
        both.measure_here(attempt(NOW - MINUTE, Some(1000)));
        both.measure_there(attempt(NOW - 2 * MINUTE, Some(3000)));
        both.measure_there(attempt(NOW + 1000, Some(5000)));
        both.keep(Ok(both.told(ahead)), NOW);
        for now in [NOW, ahead] {
            let shown = both.shown(now);
            assert_eq!(day(&shown), (vec![(0, Some(5000), false)], 3), "{now}");
            let average = shown.day.cpu.average().unwrap().0;
            assert_eq!(u16::from(average), 3000);
            assert_eq!(shown.hour.cpu.average().unwrap().1, 3);
        }
        // The clock here was set back by much more, so it is of a later time.
        assert_eq!(day(&both.shown(NOW - HOUR)), (Vec::new(), 0));
    }

    #[test]
    fn it_only_tells_what_is_of_the_last_day() {
        let both = Both::new();
        both.measure_there(attempt(NOW - 72 * HOUR, Some(9000)));
        let told = both.told(NOW);
        let nothing = OwnHistory {
            now_ms: NOW,
            day: DayHistory::empty(NOW),
            averages: Averages::empty(NOW),
        };
        let since_ms = |own: &OwnHistory| {
            let own = serde_json::to_value(own).unwrap();
            own["averages"]["since_ms"].as_u64()
        };
        // Since when it keeps averages says nothing about a time before this day.
        assert!(since_ms(&told) > Some(NOW - 25 * HOUR));
        both.keep(Ok(told.clone()), NOW);
        assert_eq!(both.shown(NOW).from_there.unwrap().since_ms, None);
        let bytes = |own: &OwnHistory| {
            let mut own = serde_json::to_value(own).unwrap();
            own["averages"]["since_ms"] = 0.into();
            own
        };
        assert_eq!(bytes(&told), bytes(&nothing));

        both.measure_there(attempt(NOW, Some(1000)));
        let told = serde_json::to_value(both.told(NOW)).unwrap();
        assert_eq!(told["averages"]["latest"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn of_two_answers_at_the_same_time_the_newer_one_stays() {
        let both = Both::new();
        both.measure_there(attempt(NOW - 3000, Some(1000)));
        let old = both.told(NOW - 2000);
        both.measure_there(attempt(NOW - 1000, Some(2000)));
        let new = both.told(NOW - 500);
        let keep = |answer, moments| {
            keep_theirs(&both.here, &laptop('a'), answer, moments, || Ok(()), || NOW).unwrap();
            day(&both.shown(NOW)).1
        };
        // Whoever asked first, and whichever is stored last.
        for (first, second) in [
            ((NOW - 2500, NOW - 400), (NOW - 2400, NOW - 1900)),
            ((NOW - 2400, NOW - 400), (NOW - 2500, NOW - 1900)),
        ] {
            assert_eq!(keep(Ok(new.clone()), first), 2);
            assert_eq!(keep(Ok(old.clone()), second), 2);
            let error = Error::new(ErrorCode::NotReachable, "it went to sleep");
            assert_eq!(keep(Err(error), second), 2);
            assert_eq!(both.shown(NOW).from_there.unwrap().error, None);
            both.here.remove(&theirs_file(&laptop('a').id)).unwrap();
            assert_eq!(keep(Ok(old.clone()), second), 1);
            assert_eq!(keep(Ok(new.clone()), first), 2);
            both.here.remove(&theirs_file(&laptop('a').id)).unwrap();
        }
    }

    #[test]
    fn it_is_asked_again_after_a_while_and_after_the_clock_was_set_back() {
        let both = Both::new();
        let id = laptop('a').id;
        assert!(wants_theirs(&both.here, &id, NOW));
        // Also if there was no answer, or one that is of no use.
        let error = Error::new(ErrorCode::UnsupportedVersion, "too old");
        both.keep(Err(error), NOW);
        for (now, wants) in [
            (NOW - 1, true),
            (NOW, false),
            (NOW + ASK_AGAIN_MS - 1, false),
            (NOW + ASK_AGAIN_MS, true),
        ] {
            assert_eq!(wants_theirs(&both.here, &id, now), wants, "{now}");
        }
        both.here.replace(&theirs_file(&id), b"{").unwrap();
        assert!(wants_theirs(&both.here, &id, NOW));
        let shown = both.shown(NOW).from_there.unwrap();
        assert_eq!(shown.error.unwrap().code, ErrorCode::InvalidMessage);
    }

    #[test]
    fn with_another_clock_it_has_no_place_here() {
        let both = Both::new();
        both.measure_there(attempt(NOW - HOUR, Some(9000)));
        let code = |both: &Both| both.shown(NOW).from_there.unwrap().error.map(|e| e.code);
        for apart in [NOW - CLOCKS_APART_MS - 1, NOW + CLOCKS_APART_MS + 1] {
            both.keep(Ok(both.told(apart)), NOW);
            assert_eq!(code(&both), Some(ErrorCode::InvalidValue));
            assert_eq!(day(&both.shown(NOW)), (Vec::new(), 0));
        }
        for close in [NOW - CLOCKS_APART_MS, NOW + CLOCKS_APART_MS] {
            both.keep(Ok(both.told(close)), NOW);
            assert_eq!(code(&both), None);
        }
        // What it told before is still true if the next answer does not come.
        let error = Error::new(ErrorCode::NotReachable, "it went to sleep");
        both.keep(Err(error), NOW + 1);
        assert_eq!(code(&both), Some(ErrorCode::NotReachable));
        assert_eq!(day(&both.shown(NOW)).1, 1);
        assert_eq!(both.shown(NOW).from_there.unwrap().read_ms, Some(NOW));
    }

    #[test]
    fn another_installation_in_between_is_never_mixed_with_the_one_before() {
        let both = Both::new();
        let id = laptop('a').id;
        both.keep(Ok(both.told(NOW)), NOW);
        let now_paired = |instance| move || Ok(Some(laptop(instance).instance));
        let pair_again = || {
            drop(crate::status::forget(&both.here, &id).unwrap());
            let (target, answer) = (laptop('b'), Ok(both.told(NOW)));
            keep_theirs(&both.here, &target, answer, (NOW, NOW), || Ok(()), || NOW).unwrap();
        };
        let (_, theirs) = beside(&both.here, &id, || (), now_paired('a'));
        assert!(theirs.unwrap().is_some());
        // Whatever was read from here can be of either.
        let (_, theirs) = beside(&both.here, &id, pair_again, now_paired('b'));
        assert!(theirs.unwrap().is_none());
        let (_, theirs) = beside(&both.here, &id, || (), now_paired('b'));
        assert!(theirs.unwrap().is_some());
    }

    #[test]
    fn a_newer_fleet_keeps_its_file() {
        let both = Both::new();
        let file = theirs_file(&laptop('a').id);
        both.keep(Ok(both.told(NOW)), NOW);
        let text = String::from_utf8(both.here.read(&file).unwrap().unwrap()).unwrap();
        let newer = text.replace("\"major\":1", "\"major\":2");
        both.here.replace(&file, newer.as_bytes()).unwrap();
        assert!(!wants_theirs(&both.here, &laptop('a').id, NOW + HOUR));
        let answer = Ok(both.told(NOW));
        let kept = keep_theirs(
            &both.here,
            &laptop('a'),
            answer,
            (NOW, NOW),
            || Ok(()),
            || NOW,
        );
        assert_eq!(kept.unwrap_err().code, ErrorCode::UnsupportedVersion);
        assert_eq!(both.here.read(&file).unwrap().unwrap(), newer.as_bytes());
    }
}
