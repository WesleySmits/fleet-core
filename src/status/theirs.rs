//! What another computer measured itself. Its day and averages come over the same trusted
//! connection as a measurement, and fill what nobody here could measure.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{all_of, is_damage, load, lock, usable};
use crate::contract::{self, Message, Version};
use crate::error::{Error, ErrorCode};
use crate::look::Here;
use crate::model::{
    Averages, DayHistory, Failed, Gaps, Millis, Nonce, PairingId, Series, Slept, TargetId,
};
use crate::plan::random;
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
    /// Left out if there are none, so that a Fleet from before there were any can be read.
    #[serde(default, skip_serializing_if = "Gaps::is_empty")]
    pub(super) gaps: Gaps,
}

/// What this computer measured itself in the last day. Only reads.
pub(crate) fn own(here: &Here<'_>) -> Result<OwnHistory, Error> {
    own_of(here.root, here.clock)
}

fn own_of(root: &Path, clock: impl FnOnce() -> Millis) -> Result<OwnHistory, Error> {
    let (averages, day, gaps) = match Store::open_existing(root)? {
        Some(store) => all_of(&store, None)?,
        None => (None, DayHistory::empty(0), Gaps::default()),
    };
    let now_ms = clock();
    let averages = averages.unwrap_or_else(|| Averages::empty(now_ms));
    Ok(OwnHistory {
        now_ms,
        gaps: gaps.of(&day).for_another(now_ms),
        day: day.moved_to(now_ms),
        averages: averages.of_the_day(now_ms),
    })
}

impl OwnHistory {
    /// As [`Averages::shown`], at this moment on the clock here. The clock there can have
    /// been ahead when it answered, and that takes nothing out of an average.
    pub(super) fn shown(&self, now: Millis) -> (Option<Millis>, Series, Series) {
        self.averages.shown_until(&self.day, now, self.until(now))
    }

    /// As [`Gaps::shown`], in the same way.
    pub(super) fn gaps_shown(&self, now: Millis) -> (Vec<Failed>, Vec<Slept>) {
        let gaps = self.gaps.clone().of(&self.day);
        gaps.shown(now, self.until(now))
    }

    fn until(&self, now: Millis) -> Millis {
        let is_ahead = self.now_ms <= now.saturating_add(CLOCKS_APART_MS);
        if is_ahead { self.now_ms.max(now) } else { now }
    }
}

/// One time that another computer was asked for what it measured itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Asked {
    asked_ms: Millis,
    /// Tells it from any other time, whatever the clock does.
    question: Nonce,
}

/// What another computer told about its own measurements.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Theirs {
    /// The pairing that it came over. An older Fleet that pairs again under the same name
    /// does not know that there is something to forget.
    pairing: PairingId,
    /// The last time that it was asked, also if there is no answer yet.
    asked: Asked,
    /// When it told `own`.
    pub(super) read_ms: Option<Millis>,
    pub(super) own: Option<OwnHistory>,
    /// Why the last question gave nothing. `own` is then from before it.
    pub(super) error: Option<Error>,
}

impl Message for Theirs {
    const SCHEMA: &'static str = "fleet.their-history";
    /// 1.1 added `gaps`.
    const VERSION: Version = Version { major: 1, minor: 1 };
}

/// How often another computer is asked for what it measured itself. It answers with the
/// whole day, so nothing is lost if this is long.
const ASK_AGAIN_MS: Millis = 5 * 60 * 1000;

/// The clocks of two computers are never the same. With more than this between them, what
/// was measured there would end up at the wrong time here.
const CLOCKS_APART_MS: Millis = 60 * 1000;

/// What `known` reads about this computer from here, and what it told itself. Both came
/// over the same pairing, also if somebody pairs again under this name in between.
pub(crate) fn beside_theirs<T>(
    store: &Store,
    target: &TargetId,
    known: impl FnOnce() -> T,
) -> (T, Result<Option<Theirs>, Error>) {
    beside(store, target, known, || {
        crate::remote::pairing(store, target)
    })
}

fn beside<T>(
    store: &Store,
    target: &TargetId,
    known: impl FnOnce() -> T,
    paired: impl FnOnce() -> Result<Option<PairingId>, Error>,
) -> (T, Result<Option<Theirs>, Error>) {
    // In this order. Whatever this one told was stored after all of an earlier pairing was
    // forgotten. So `known` can only be of this pairing or of a later one, and then this one
    // is no longer there. Each has an ID of its own, also with the same computer.
    let theirs = load::<Theirs>(store, &theirs_file(target));
    let known = known();
    let theirs = theirs.and_then(|theirs| {
        let Some(theirs) = theirs else {
            return Ok(None);
        };
        // An older Fleet that pairs again leaves this file. So after a pairing has ended, nobody
        // knows whether this was the last one.
        let is_same = paired()?.as_ref() == Some(&theirs.pairing);
        Ok(is_same.then_some(theirs))
    });
    (known, theirs)
}

fn theirs(store: &Store, target: &TargetId) -> Result<Option<Theirs>, Error> {
    beside_theirs(store, target, || ()).1
}

/// Whether it is time to ask this computer for what it measured itself, and if so the
/// question. That is stored first, so nobody else asks as well.
pub(crate) fn ask_theirs(
    store: &Store,
    (id, pairing): (&TargetId, &PairingId),
    still_right: impl FnOnce() -> Result<(), Error>,
    clock: impl FnOnce() -> Millis,
) -> Result<Option<Asked>, Error> {
    let _lock = lock(store, Some(id))?;
    still_right()?;
    let before = match theirs(store, id) {
        // It is of a newer Fleet, or cannot be read now.
        Err(e) if !is_damage(e.code) => return Ok(None),
        before => before.ok().flatten(),
    };
    let now = clock();
    // One from the future comes from before the clock was set back.
    let age = before.as_ref().map(|it| now.checked_sub(it.asked.asked_ms));
    if age.flatten().is_some_and(|age| age < ASK_AGAIN_MS) {
        return Ok(None);
    }
    let asked = Asked {
        asked_ms: now,
        question: Nonce::from_random(random()?),
    };
    let theirs = match before {
        Some(before) => Theirs {
            asked: asked.clone(),
            ..before
        },
        None => Theirs {
            pairing: pairing.clone(),
            asked: asked.clone(),
            read_ms: None,
            own: None,
            error: None,
        },
    };
    match store.replace(&theirs_file(id), &contract::encode(&theirs)?) {
        // Without power there is no answer either, so then it can be asked again.
        Err(e) if e.code != ErrorCode::NotDurable => Err(e),
        _ => Ok(Some(asked)),
    }
}

/// Stores what this computer answered to this question. What it told before stays if there
/// is no answer.
pub(crate) fn keep_theirs(
    store: &Store,
    id: &TargetId,
    answer: Result<OwnHistory, Error>,
    (asked, answered_ms): (&Asked, Millis),
    still_right: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    let _lock = lock(store, Some(id))?;
    still_right()?;
    let (theirs, _) = usable(theirs(store, id))?;
    // Somebody asked again since, because the clock was set back or this took so long.
    let Some(mut theirs) = theirs.filter(|theirs| theirs.asked == *asked) else {
        return Ok(());
    };
    let answer = answer.and_then(|own| {
        let earliest = asked.asked_ms.saturating_sub(CLOCKS_APART_MS);
        let latest = answered_ms.saturating_add(CLOCKS_APART_MS);
        if (earliest..=latest).contains(&own.now_ms) {
            return Ok(own);
        }
        let message = format!(
            "the clock of {id} differs too much from the one of this computer, so what it \
             measured itself has no place in the history here"
        );
        Err(Error::new(ErrorCode::InvalidValue, message))
    });
    match answer {
        Ok(own) => {
            (theirs.read_ms, theirs.own) = (Some(answered_ms), Some(own));
            theirs.error = None;
        }
        Err(e) => theirs.error = Some(e),
    }
    store.replace(&theirs_file(id), &contract::encode(&theirs)?)
}

/// The day that this computer told about itself. It can only add something to the one here,
/// so without it that is right all the same, and `fleet status --history` says what is wrong.
pub(crate) fn day_of(theirs: Result<Option<Theirs>, Error>) -> Option<DayHistory> {
    Some(theirs.ok()??.own?.day)
}

/// The same as it is stored, if it came over this pairing.
pub(crate) fn day_from(store: &Store, id: &TargetId, pairing: &PairingId) -> Option<DayHistory> {
    let theirs = load::<Theirs>(store, &theirs_file(id)).ok()?;
    day_of(Ok(theirs.filter(|theirs| theirs.pairing == *pairing)))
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
    /// Why its own attempts gave no value in the last day, from old to new.
    pub failures: Vec<Failed>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Attempt, BasisPoints, Sleep, Usage};
    use crate::status::{StatusHistory, detailed, gaps_file, refresh};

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

    fn laptop() -> TargetId {
        "laptop".parse().unwrap()
    }

    fn pairing(which: char) -> PairingId {
        which.to_string().repeat(32).parse().unwrap()
    }

    fn day_there(store: &Store) -> Option<DayHistory> {
        day_from(store, &laptop(), &pairing('a'))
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
            let both = Self {
                here: Store::open(&path.join("here")).unwrap(),
                there: path.join("there"),
                _folder: folder,
            };
            both.pair('a');
            both
        }

        fn pair(&self, which: char) {
            let paired = serde_json::json!({
                "schema": "fleet.paired",
                "version": {"major": 1, "minor": 2},
                "data": {
                    "enrolment": {
                        "pairing": pairing(which),
                        "owner": "alice",
                        "target": {"id": "laptop", "instance": "2".repeat(32)},
                        "platform": "macos-arm64",
                        "products": {},
                    },
                    "secret": "3".repeat(64),
                },
            });
            let paired = paired.to_string();
            self.here
                .replace("paired/laptop.json", paired.as_bytes())
                .unwrap();
        }

        fn measure_there(&self, attempt: Attempt) {
            let at = attempt.at_ms;
            refresh(&Store::open(&self.there).unwrap(), None, || attempt, || at).unwrap();
        }

        fn measure_here(&self, attempt: Attempt) {
            let id = laptop();
            let at = attempt.at_ms;
            refresh(&self.here, Some(&id), || attempt, || at).unwrap();
        }

        /// What `laptop` answers if its clock is at `now_ms`.
        fn told(&self, now_ms: Millis) -> OwnHistory {
            own_of(&self.there, || now_ms).unwrap()
        }

        fn keep(&self, answer: Result<OwnHistory, Error>, now: Millis) {
            // Without waiting until it may be asked again.
            let file = theirs_file(&laptop());
            if let Some(mut before) = theirs(&self.here, &laptop()).ok().flatten() {
                before.asked.asked_ms = 0;
                let bytes = contract::encode(&before).unwrap();
                self.here.replace(&file, &bytes).unwrap();
            }
            let asked = self.ask(now).unwrap();
            self.answer(answer, (&asked, now));
        }

        fn ask(&self, now: Millis) -> Option<Asked> {
            ask_theirs(&self.here, (&laptop(), &pairing('a')), || Ok(()), || now).unwrap()
        }

        fn answer(&self, answer: Result<OwnHistory, Error>, moments: (&Asked, Millis)) {
            keep_theirs(&self.here, &laptop(), answer, moments, || Ok(())).unwrap();
        }

        fn shown(&self, now: Millis) -> StatusHistory {
            detailed(&self.here, Some(&laptop()), || now).unwrap()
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

        let id = laptop();
        let known = crate::status::history(&both.here, Some(&id)).unwrap();
        let known = known.with(&day_there(&both.here).unwrap(), NOW);
        let known = serde_json::to_value(&known).unwrap();
        let shown = serde_json::to_value(&both.shown(NOW).day).unwrap();
        assert_eq!(known["cpu"], shown["cpu"]["highest"]);
        assert_eq!(known["failed"], shown["failed"]);
    }

    #[test]
    fn why_it_has_gaps_itself_comes_along() {
        let both = Both::new();
        both.measure_there(attempt(NOW - 2 * HOUR, None));
        both.measure_there(attempt(NOW - HOUR, Some(3000)));
        // As if it slept since. The tests keep the computer awake.
        let there = Store::open(&both.there).unwrap();
        let mut gaps: Gaps = load(&there, &gaps_file(None)).unwrap().unwrap();
        for (at, slept) in [(NOW - HOUR + 1, 1), (NOW - MINUTE, 50)] {
            let sleep = Sleep {
                boot: "invented".into(),
                slept_ms: slept * MINUTE,
            };
            gaps.record(&attempt(at, Some(1)), Some(sleep), at);
        }
        let bytes = contract::encode(&gaps).unwrap();
        there.replace(&gaps_file(None), &bytes).unwrap();
        both.measure_here(attempt(NOW - 3 * HOUR, None));
        both.keep(Ok(both.told(NOW)), NOW);

        let shown = both.shown(NOW);
        let from = |failures: &[Failed]| failures.iter().map(|one| one.last_ms).collect::<Vec<_>>();
        assert_eq!(from(&shown.failures), [NOW - 3 * HOUR]);
        let slept = Slept {
            from_ms: NOW - HOUR + 1,
            until_ms: NOW - MINUTE,
            slept_ms: 49 * MINUTE,
        };
        assert_eq!(shown.slept, [slept]);
        assert_eq!(from(&shown.from_there.unwrap().failures), [NOW - 2 * HOUR]);
        // Which start of the computer it was is nobody else's business.
        let told = serde_json::to_string(&both.told(NOW)).unwrap();
        assert!(!told.contains("invented"), "{told}");

        // One from before it kept reasons.
        let here = &both.here;
        let mut old: serde_json::Value =
            serde_json::from_slice(&here.read(&theirs_file(&laptop())).unwrap().unwrap()).unwrap();
        old["version"]["minor"] = 0.into();
        old["data"]["own"].as_object_mut().unwrap().remove("gaps");
        here.replace(&theirs_file(&laptop()), old.to_string().as_bytes())
            .unwrap();
        let shown = both.shown(NOW);
        let there = shown.from_there.unwrap();
        assert_eq!((there.error, there.failures), (None, Vec::new()));
        assert_eq!(shown.day.cpu.average().unwrap().1, 1);

        // The same for an answer of an older worker.
        use crate::look::Seen;
        use crate::worker::Reply;
        let reply = Reply::Seen(Box::new(Seen::History(Box::new(both.told(NOW)))));
        let bytes = contract::encode(&reply).unwrap();
        let mut old: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        old["version"]["minor"] = 7.into();
        let gaps = old["data"]["seen"]["history"].as_object_mut().unwrap();
        gaps.remove("gaps").unwrap();
        let Reply::Seen(seen) = contract::decode(old.to_string().as_bytes()).unwrap() else {
            panic!()
        };
        let Seen::History(own) = *seen else { panic!() };
        let new = both.told(NOW);
        assert_eq!((own.day, own.averages), (new.day, new.averages));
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
            gaps: Gaps::default(),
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
    fn only_one_asks_at_a_time_and_only_its_answer_is_kept() {
        let both = Both::new();
        both.measure_there(attempt(NOW - 3000, Some(1000)));
        let old = both.told(NOW - 2000);
        // At the same moment.
        let asked: Vec<_> = std::thread::scope(|scope| {
            let all = [(); 8].map(|()| scope.spawn(|| both.ask(NOW - 2500)));
            all.into_iter()
                .filter_map(|one| one.join().unwrap())
                .collect()
        });
        let [first] = asked.as_slice() else {
            panic!("{asked:?}");
        };
        let shown = both.shown(NOW).from_there.unwrap();
        assert_eq!((shown.read_ms, shown.error), (None, None));

        // The clock went ahead and back to the same moment, and others asked meanwhile.
        assert!(both.ask(NOW + ASK_AGAIN_MS).is_some());
        let last = both.ask(NOW - 2500).unwrap();
        assert_eq!(last.asked_ms, first.asked_ms);
        both.measure_there(attempt(NOW - 1000, Some(2000)));
        both.answer(Ok(both.told(NOW - 500)), (&last, NOW - 400));
        let error = Error::new(ErrorCode::NotReachable, "it went to sleep");
        for late in [Ok(old), Err(error)] {
            both.answer(late, (first, NOW));
            assert_eq!(day(&both.shown(NOW)).1, 2);
            assert_eq!(both.shown(NOW).from_there.unwrap().error, None);
        }
    }

    #[test]
    fn it_is_asked_again_after_a_while_and_after_the_clock_was_set_back() {
        let file = theirs_file(&laptop());
        let both = Both::new();
        // Also if there was no answer, or one that is of no use.
        both.keep(
            Err(Error::new(ErrorCode::UnsupportedVersion, "too old")),
            NOW,
        );
        let before = both.here.read(&file).unwrap().unwrap();
        for (now, asks) in [
            (NOW - 1, true),
            (NOW, false),
            (NOW + ASK_AGAIN_MS - 1, false),
            (NOW + ASK_AGAIN_MS, true),
        ] {
            both.here.replace(&file, &before).unwrap();
            assert_eq!(both.ask(now).is_some(), asks, "{now}");
        }
        both.here.replace(&file, b"{").unwrap();
        let shown = both.shown(NOW).from_there.unwrap();
        assert_eq!(shown.error.unwrap().code, ErrorCode::InvalidMessage);
        assert!(both.ask(NOW).is_some());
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
    fn another_pairing_in_between_is_never_mixed_with_the_one_before() {
        let both = Both::new();
        let id = laptop();
        both.keep(Ok(both.told(NOW)), NOW);
        let now_paired = |which| move || Ok(Some(pairing(which)));
        let pair_again = || {
            drop(crate::status::forget(&both.here, &id).unwrap());
            both.pair('b');
            let ours = (&id, &pairing('b'));
            let asked = ask_theirs(&both.here, ours, || Ok(()), || NOW).unwrap();
            both.answer(Ok(both.told(NOW)), (&asked.unwrap(), NOW));
        };
        let (_, theirs) = beside(&both.here, &id, || (), now_paired('a'));
        assert!(theirs.unwrap().is_some());
        // Whatever was read from here can be of either.
        let (_, theirs) = beside(&both.here, &id, pair_again, now_paired('b'));
        assert!(theirs.unwrap().is_none());
        let (_, theirs) = beside(&both.here, &id, || (), now_paired('b'));
        assert!(theirs.unwrap().is_some());
        // This one ended, and an older Fleet can have paired again after it.
        let (_, theirs) = beside(&both.here, &id, || (), || Ok(None));
        assert!(theirs.unwrap().is_none());
    }

    #[test]
    fn a_newer_fleet_keeps_its_file() {
        let both = Both::new();
        let file = theirs_file(&laptop());
        let asked = both.ask(NOW).unwrap();
        let text = String::from_utf8(both.here.read(&file).unwrap().unwrap()).unwrap();
        let newer = text.replace("\"major\":1", "\"major\":2");
        both.here.replace(&file, newer.as_bytes()).unwrap();
        assert_eq!(both.ask(NOW + HOUR), None);
        let answer = Ok(both.told(NOW));
        let kept = keep_theirs(&both.here, &laptop(), answer, (&asked, NOW), || Ok(()));
        assert_eq!(kept.unwrap_err().code, ErrorCode::UnsupportedVersion);
        assert_eq!(both.here.read(&file).unwrap().unwrap(), newer.as_bytes());
    }

    #[test]
    fn its_first_measurement_counts_also_if_its_clock_is_ahead() {
        let both = Both::new();
        both.measure_there(attempt(NOW + 1000, Some(5000)));
        both.keep(Ok(both.told(NOW + 2000)), NOW);
        let shown = both.shown(NOW);
        assert_eq!(day(&shown).1, 1);
        assert_eq!(shown.from_there.unwrap().since_ms, Some(NOW));
    }
}
