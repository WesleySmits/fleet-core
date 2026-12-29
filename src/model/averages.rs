use std::cmp::{Ordering, Reverse};

use serde::{Deserialize, Serialize};

use super::history::{DayHistory, STEP_MS, STEPS};
use super::{Attempt, BasisPoints, Millis};
use crate::error::{Error, ErrorCode};

const MINUTE_MS: Millis = 60 * 1000;
const MINUTES: usize = 60;

/// How many measurements are remembered one by one, see [`Averages`].
const LATEST: usize = 64;

/// A measurement with at least one value: its time, and processor, memory and disk.
type Sample = (Millis, [Option<BasisPoints>; 3]);

/// What a [`DayHistory`] does not say about the same computer: averages, moments, and
/// the last hour in minutes. It is a value of its own, because an older Fleet that
/// adds to a day would refuse one with more fields.
///
/// A sum would count an attempt twice that is added twice. So the latest ones are
/// remembered. As long as no attempt comes after 64 newer ones, their order makes no
/// difference and none counts twice. One that does come so late is in no average,
/// because nobody can tell whether it was counted before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Untrusted")]
pub struct Averages {
    /// The first attempt that this knows of. `None` if there was none.
    since_ms: Option<Millis>,
    day: Series,
    hour: Series,
    /// From old to new.
    latest: Vec<Sample>,
    /// Nothing until this moment is added to a sum any more.
    settled_ms: Option<Millis>,
}

/// Steps of the same length, which start at whole multiples of it since 1970. The
/// last one is the current one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Series {
    start_ms: Millis,
    step_ms: Millis,
    pub cpu: Track,
    pub memory: Track,
    pub disk: Track,
    /// See [`DayHistory`].
    failed: Vec<bool>,
}

/// One kind of value in each step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track {
    highest: Vec<Option<BasisPoints>>,
    /// The first moment of the highest value, or `None` if nobody knows.
    highest_at_ms: Vec<Option<Millis>>,
    /// Of all values that count. Together with `count` it gives the average over any
    /// number of steps. Every measurement weighs the same, however long it was until
    /// the next.
    sum: Vec<u64>,
    /// If this is 0, the average is unknown, also if there is a highest value.
    count: Vec<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Untrusted {
    since_ms: Option<Millis>,
    day: Series,
    hour: Series,
    latest: Vec<Sample>,
    settled_ms: Option<Millis>,
}

impl TryFrom<Untrusted> for Averages {
    type Error = Error;

    fn try_from(averages: Untrusted) -> Result<Self, Error> {
        let Untrusted {
            since_ms,
            day,
            hour,
            latest,
            settled_ms,
        } = averages;
        let is_ordered = latest.is_sorted_by(|a, b| a < b) && latest.len() <= LATEST;
        if !day.is_sound(STEP_MS, STEPS) || !hour.is_sound(MINUTE_MS, MINUTES) || !is_ordered {
            let message = "these averages contradict themselves";
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        Ok(Self {
            since_ms,
            day,
            hour,
            latest,
            settled_ms,
        })
    }
}

impl Averages {
    pub fn empty(now: Millis) -> Self {
        Self {
            since_ms: None,
            day: Series::empty(STEP_MS, STEPS, now),
            hour: Series::empty(MINUTE_MS, MINUTES, now),
            latest: Vec::new(),
            settled_ms: None,
        }
    }

    pub(crate) fn since_ms(&self) -> Option<Millis> {
        self.since_ms
    }

    /// The same as part of the day and the hour until `now`, like
    /// [`DayHistory::moved_to`]. If the clock was set back, the current steps can hold
    /// measurements of a later time, which cannot be taken out of a sum. So their
    /// averages start again. If nothing from before `now` is remembered any more, all of
    /// the current minute counts again, or an attempt that was just made would not.
    pub fn moved_to(&self, now: Millis) -> Self {
        self.moved(now, now)
    }

    /// The same if the clock that these come from can be ahead: what was measured until
    /// `until` is not from the future.
    fn moved(&self, now: Millis, until: Millis) -> Self {
        let (mut day, mut hour) = (self.day.moved_to(now), self.hour.moved_to(now));
        let newest = self.latest.last().map(|(at, _)| *at).max(self.settled_ms);
        if newest > Some(until) {
            day.forget_after(now);
            hour.forget_after(now);
        }
        let settled_ms = match self.settled_ms {
            Some(settled) if settled > now => (now / MINUTE_MS * MINUTE_MS).checked_sub(1),
            settled => settled,
        };
        let latest = self.latest.iter().filter(|(at, _)| *at <= now);
        let since_ms = self.since_ms.filter(|since| *since <= until);
        Self {
            since_ms: since_ms.map(|since| since.min(now)),
            day,
            hour,
            latest: latest.copied().collect(),
            settled_ms,
        }
    }

    /// Only what is of the day until `now`, for another computer.
    pub(crate) fn of_the_day(&self, now: Millis) -> Self {
        let mut moved = self.moved_to(now);
        let start = moved.day.start_ms;
        moved.latest.retain(|(at, _)| *at >= start);
        moved.settled_ms = moved.settled_ms.filter(|settled| *settled >= start);
        moved.since_ms = moved.since_ms.map(|since| since.max(start));
        moved
    }

    /// Moves to `now` and adds an attempt to the steps of its own time. Like a
    /// [`DayHistory`], it takes none from before this day or from the future.
    pub fn record(&mut self, attempt: &Attempt, now: Millis) {
        *self = self.moved_to(now);
        let at = attempt.at_ms;
        if at > now || self.day.step(at).is_none() {
            return;
        }
        let sample = (at, attempt.shares());
        let is_new = Some(at) > self.settled_ms && !self.latest.contains(&sample);
        self.since_ms = Some(self.since_ms.map_or(at, |since| since.min(at)));
        self.day.add(&sample, is_new);
        self.hour.add(&sample, is_new);
        if is_new && sample.1.iter().any(Option::is_some) {
            self.latest.push(sample);
            self.latest.sort_unstable();
            if self.latest.len() > LATEST {
                let (oldest, _) = self.latest.remove(0);
                self.settled_ms = self.settled_ms.max(Some(oldest));
            }
        }
    }

    /// Whether this can be about the same computer as `day`, which gets every attempt
    /// first. An older Fleet can have begun a new day after a new pairing, and does not
    /// know that there is more to forget.
    pub fn belongs_to(&self, day: &DayHistory, now: Millis) -> bool {
        let (mine, day) = (self.day.moved_to(now), day.moved_to(now));
        let is_within = |(track, values): (&Track, &Vec<_>)| {
            let mut both = track.highest.iter().zip(values);
            both.all(|(mine, highest)| mine <= highest)
        };
        let mut failed = mine.failed.iter().zip(&day.failed);
        mine.tracks().into_iter().zip(day.values()).all(is_within) && failed.all(|(a, b)| a <= b)
    }

    /// When this begins, the day and the hour until `now`. A step of the day has the
    /// highest value that `day` knows. If an older Fleet measured it, its moment is
    /// unknown.
    pub fn shown(&self, day: &DayHistory, now: Millis) -> (Option<Millis>, Series, Series) {
        self.shown_until(day, now, now)
    }

    /// The same for what comes from a clock that can be ahead, until `until`.
    pub(crate) fn shown_until(
        &self,
        day: &DayHistory,
        now: Millis,
        until: Millis,
    ) -> (Option<Millis>, Series, Series) {
        let mut shown = match self.belongs_to(day, now) {
            true => self.moved(now, until),
            false => Self::empty(now),
        };
        let day = day.moved_to(now);
        for (track, values) in shown.day.tracks_mut().into_iter().zip(day.values()) {
            for (step, highest) in values.iter().enumerate() {
                if *highest > track.highest[step] {
                    track.highest[step] = *highest;
                    track.highest_at_ms[step] = None;
                }
            }
        }
        shown.day.failed = day.failed;
        (shown.since_ms, shown.day, shown.hour)
    }
}

impl Series {
    /// Whether nobody even tried to measure in it.
    pub(crate) fn is_empty(&self) -> bool {
        let mut highest = self.tracks().into_iter().flat_map(|track| &track.highest);
        highest.all(Option::is_none) && !self.failed.contains(&true)
    }

    /// Adds what is in `other`, which has the same steps and holds other measurements.
    pub(crate) fn add_all(&mut self, other: &Self) {
        debug_assert_eq!(self.start_ms, other.start_ms);
        for (step, failed) in self.failed.iter_mut().enumerate() {
            *failed |= other.failed[step];
        }
        for (track, other) in self.tracks_mut().into_iter().zip(other.tracks()) {
            track.add_all(other);
        }
    }

    fn empty(step_ms: Millis, steps: usize, now: Millis) -> Self {
        let track = Track {
            highest: vec![None; steps],
            highest_at_ms: vec![None; steps],
            sum: vec![0; steps],
            count: vec![0; steps],
        };
        Self {
            start_ms: (now / step_ms).saturating_sub(steps as Millis - 1) * step_ms,
            step_ms,
            cpu: track.clone(),
            memory: track.clone(),
            disk: track,
            failed: vec![false; steps],
        }
    }

    fn tracks(&self) -> [&Track; 3] {
        [&self.cpu, &self.memory, &self.disk]
    }

    fn tracks_mut(&mut self) -> [&mut Track; 3] {
        [&mut self.cpu, &mut self.memory, &mut self.disk]
    }

    /// The step that this moment is in.
    fn step(&self, at: Millis) -> Option<usize> {
        let step = usize::try_from(at.checked_sub(self.start_ms)? / self.step_ms).ok()?;
        (step < self.failed.len()).then_some(step)
    }

    fn moved_to(&self, now: Millis) -> Self {
        let mut moved = Self::empty(self.step_ms, self.failed.len(), now);
        for step in 0..self.failed.len() {
            let at = moved.start_ms + step as Millis * self.step_ms;
            let Some(old) = self.step(at).filter(|_| at <= now) else {
                continue;
            };
            for (to, from) in moved.tracks_mut().into_iter().zip(self.tracks()) {
                to.highest[step] = from.highest[old];
                to.highest_at_ms[step] = from.highest_at_ms[old];
                to.sum[step] = from.sum[old];
                to.count[step] = from.count[old];
            }
            moved.failed[step] = self.failed[old];
        }
        moved
    }

    /// Starts the averages of the current step again, and knows no moment after `now`.
    fn forget_after(&mut self, now: Millis) {
        let Some(step) = self.step(now) else { return };
        for track in self.tracks_mut() {
            (track.sum[step], track.count[step]) = (0, 0);
            let at = &mut track.highest_at_ms[step];
            *at = at.filter(|at| *at <= now);
        }
    }

    /// `is_new` tells whether it counts for the average. For the rest it makes no
    /// difference if it is added again.
    fn add(&mut self, (at, values): &Sample, is_new: bool) {
        let Some(step) = self.step(*at) else { return };
        self.failed[step] |= values.contains(&None);
        for (track, value) in self.tracks_mut().into_iter().zip(values) {
            if let Some(value) = value {
                track.add(step, *at, *value, is_new);
            }
        }
    }

    fn is_sound(&self, step_ms: Millis, steps: usize) -> bool {
        self.step_ms == step_ms
            && self.start_ms.is_multiple_of(step_ms)
            && self.failed.len() == steps
            && self.tracks().into_iter().all(|track| {
                let lengths = [track.highest.len(), track.highest_at_ms.len()];
                lengths == [steps; 2]
                    && [track.sum.len(), track.count.len()] == [steps; 2]
                    && (0..steps).all(|step| {
                        let at = track.highest_at_ms[step];
                        let highest =
                            track.highest[step].map(|highest| u64::from(u16::from(highest)));
                        let most = highest.unwrap_or(0) * u64::from(track.count[step]);
                        at.is_none_or(|at| self.step(at) == Some(step))
                            && (highest.is_some() || (at.is_none() && track.count[step] == 0))
                            && track.sum[step] <= most
                    })
            })
    }
}

impl Track {
    fn add_all(&mut self, other: &Self) {
        for step in 0..self.highest.len() {
            let at = other.highest_at_ms[step];
            match self.highest[step].cmp(&other.highest[step]) {
                Ordering::Greater => {}
                Ordering::Less => {
                    self.highest[step] = other.highest[step];
                    self.highest_at_ms[step] = at;
                }
                Ordering::Equal => {
                    let known = [self.highest_at_ms[step], at];
                    self.highest_at_ms[step] = known.into_iter().flatten().min();
                }
            }
            if let Some(count) = self.count[step].checked_add(other.count[step]) {
                self.count[step] = count;
                self.sum[step] += other.sum[step];
            }
        }
    }

    fn add(&mut self, step: usize, at: Millis, value: BasisPoints, is_new: bool) {
        let highest = self.highest[step];
        let is_earlier = self.highest_at_ms[step].is_none_or(|known| at < known);
        if highest < Some(value) || (highest == Some(value) && is_earlier) {
            self.highest[step] = Some(value);
            self.highest_at_ms[step] = Some(at);
        }
        if is_new && let Some(count) = self.count[step].checked_add(1) {
            self.count[step] = count;
            self.sum[step] += u64::from(u16::from(value));
        }
    }

    /// The average of all measurements that count, and how many those are.
    pub fn average(&self) -> Option<(BasisPoints, u64)> {
        let count = self.count.iter().copied().map(u64::from).sum::<u64>();
        let average = self.sum.iter().sum::<u64>().checked_div(count)?;
        let average = u16::try_from(average).ok()?;
        Some((BasisPoints::try_from(average).ok()?, count))
    }

    /// The highest value of all steps, and the first moment of it that is known.
    pub fn highest(&self) -> Option<(BasisPoints, Option<Millis>)> {
        let steps = self.highest.iter().zip(&self.highest_at_ms);
        let known = steps.filter_map(|(highest, at)| Some(((*highest)?, *at)));
        known.max_by_key(|(highest, at)| (*highest, at.map(Reverse)))
    }
}

#[cfg(test)]
mod tests;
