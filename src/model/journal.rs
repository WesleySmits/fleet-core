use serde::{Deserialize, Serialize};

use super::{Millis, Run, RunId, RunState};
use crate::contract::Message;
use crate::error::{Error, ErrorCode};

/// The most records in one journal; file names have six digits.
pub const MAX_RECORDS: u32 = 999_999;

/// The most bytes of paths in one record. A byte takes at most six in JSON, so
/// the record always fits in a document.
const MAX_PATH_BYTES: usize = 64 * 1024;

/// One step of a run, written before the next one is taken.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// Counts from 1 without gaps.
    pub number: u32,
    pub run: RunId,
    pub at_ms: Millis,
    pub event: Event,
}

impl Message for Record {
    const SCHEMA: &'static str = "fleet.run-record";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Event {
    /// Always the first record, and only that. It claims the run ID.
    Started(Run),
    State(StateChange),
    /// Written before a change is made or undone.
    Intent(Step),
    /// Written after it was made or undone.
    Done(Step),
}

/// A new state with everything that has to be known about it later. A field
/// that is added here is kept in [`History::states`] without other changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateChange {
    pub state: RunState,
    /// Present in the state `prepared` and in no other.
    pub prepared: Option<Prepared>,
    pub reason: Option<Error>,
    pub left_alone: LeftAlone,
}

impl StateChange {
    /// Without a reason or paths. Use it with `..` to set only some fields.
    pub fn to(state: RunState) -> Self {
        Self {
            state,
            prepared: None,
            reason: None,
            left_alone: LeftAlone::default(),
        }
    }
}

/// What has to be known to undo a run, and is gone from the target once the run
/// has changed it. The rest follows from the plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepared {
    /// For each change of the plan, the run that made the link that it replaces
    /// or removes. `None` if there is no link.
    pub previous: Vec<Option<RunId>>,
}

/// Full paths of what a run found in its way or could not put back: mostly the
/// user's own items. They can hold any character, so escape them before printing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeftAlone {
    pub paths: Vec<String>,
    /// How many more there were than fit in one record.
    pub omitted: u32,
}

impl LeftAlone {
    /// Keeps as many paths as fit. A final record must never fail because of
    /// too many of them.
    pub fn new(all: impl IntoIterator<Item = String>) -> Self {
        let mut left = Self::default();
        let mut bytes = 0;
        for path in all {
            // The quotes count, so that many short paths stay few enough too.
            bytes += path.len() + 2;
            if bytes <= MAX_PATH_BYTES {
                left.paths.push(path);
            } else {
                left.omitted += 1;
            }
        }
        left
    }
}

/// One of the numbered changes of a run, in one direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// Counts from 1 in the order of the plan.
    pub change: u32,
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Direction {
    Forward,
    /// Undoing the change.
    Back,
}

/// What the journal proves about one change. After an intent alone, only the
/// target can tell whether it happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeState {
    NotStarted,
    Intended,
    Done,
    UndoIntended,
    Undone,
}

/// A run as its records tell it. It only holds sequences that are possible.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    run: Run,
    started_at_ms: Millis,
    records: u32,
    states: Vec<StateChange>,
    changes: Vec<ChangeState>,
}

impl History {
    /// Starts with the first record.
    pub fn new(first: Record) -> Result<Self, Error> {
        let Event::Started(run) = first.event else {
            return refuse("the first record does not start a run");
        };
        if first.number != 1 || first.run != run.id || first.at_ms != run.changed_at_ms {
            return refuse("the first record contradicts itself");
        }
        if run.state != RunState::Authorized {
            return refuse("a run starts as authorized");
        }
        Ok(Self {
            started_at_ms: run.changed_at_ms,
            run,
            records: 1,
            states: Vec::new(),
            changes: Vec::new(),
        })
    }

    /// The run in its current state.
    pub fn run(&self) -> &Run {
        &self.run
    }

    pub fn started_at_ms(&self) -> Millis {
        self.started_at_ms
    }

    /// `None` until the run was prepared.
    pub fn prepared(&self) -> Option<&Prepared> {
        self.states.iter().find_map(|state| state.prepared.as_ref())
    }

    /// How many changes the plan has, as far as the journal knows.
    fn planned(&self) -> usize {
        self.prepared()
            .map_or(0, |prepared| prepared.previous.len())
    }

    /// Every state after `authorized`, in order.
    pub fn states(&self) -> &[StateChange] {
        &self.states
    }

    /// Counts from 1.
    pub fn change(&self, number: u32) -> ChangeState {
        let index = (number as usize).checked_sub(1);
        index
            .and_then(|index| self.changes.get(index).copied())
            .unwrap_or(ChangeState::NotStarted)
    }

    /// The changes that were started, from number 1. All later ones were not.
    pub fn changes(&self) -> &[ChangeState] {
        &self.changes
    }

    /// The record that `event` would become.
    pub fn next(&self, event: Event, now: Millis) -> Record {
        Record {
            number: self.records + 1,
            run: self.run.id.clone(),
            at_ms: now,
            event,
        }
    }

    /// Adds a record if it can follow, and changes nothing otherwise.
    pub fn add(&mut self, record: Record) -> Result<(), Error> {
        if record.run != self.run.id {
            return refuse("the record belongs to another run");
        }
        if record.number != self.records + 1 || record.number > MAX_RECORDS {
            return refuse("the record has a number that cannot follow");
        }
        match record.event {
            Event::Started(_) => return refuse("a run starts only once"),
            Event::State(change) => self.enter(change, record.at_ms)?,
            Event::Intent(step) => self.step(step, false)?,
            Event::Done(step) => self.step(step, true)?,
        }
        self.records = record.number;
        Ok(())
    }

    fn enter(&mut self, change: StateChange, now: Millis) -> Result<(), Error> {
        use ChangeState::{Done, Intended, Undone};
        if change.prepared.is_some() != (change.state == RunState::Prepared) {
            return refuse("only a prepared run says what it was prepared for, and it has to");
        }
        let mut changes = self.changes.iter();
        let fits = match change.state {
            RunState::Verifying | RunState::Committed => {
                changes.len() == self.planned() && changes.all(|c| *c == Done)
            }
            // An intent alone may have changed nothing. Whoever writes these
            // states has looked at the target.
            RunState::Abandoned => changes.all(|c| *c == Intended),
            RunState::RolledBack => changes.all(|c| matches!(c, Intended | Undone)),
            _ => true,
        };
        if !fits {
            let message = format!("the changes of this run do not fit {:?}", change.state);
            return refuse(&message);
        }
        self.run.advance(change.state, now)?;
        self.states.push(change);
        Ok(())
    }

    /// Changes are made in order, one at a time, and undone in reverse.
    fn step(&mut self, step: Step, is_done: bool) -> Result<(), Error> {
        use ChangeState::{Done, Intended, NotStarted, UndoIntended, Undone};
        use RunState::{Switching, Unknown, Verifying};
        let state = self.run.state;
        let number = step.change as usize;
        let earlier = self.changes.get(..number.saturating_sub(1));
        let all_done = earlier.is_some_and(|c| c.iter().all(|c| *c == Done));
        let later = self.changes.get(number..).unwrap_or_default();
        // An undo that met a conflict stays without `done`. The user's item is
        // left there, and the earlier changes can still be undone.
        let is_last_done = !later.contains(&Done);
        let (allowed, next) = match (step.direction, is_done, self.change(step.change)) {
            (Direction::Forward, false, NotStarted) => {
                let is_planned = (1..=self.planned()).contains(&number);
                (is_planned && all_done && state == Switching, Intended)
            }
            // Recovery can also find out that a change was made.
            (Direction::Forward, true, Intended) => {
                (all_done && matches!(state, Switching | Unknown), Done)
            }
            // Also without `done`, because the change may have been made.
            (Direction::Back, false, Intended | Done) => (all_done && is_last_done, UndoIntended),
            (Direction::Back, true, UndoIntended) => (true, Undone),
            _ => (false, NotStarted),
        };
        if !allowed || !matches!(state, Switching | Verifying | Unknown) {
            let kind = if is_done { "done" } else { "intent" };
            let message = format!(
                "{kind} {:?} of change {number} cannot follow in state {state:?}",
                step.direction
            );
            return refuse(&message);
        }
        match self.changes.get_mut(number - 1) {
            Some(change) => *change = next,
            None => self.changes.push(next),
        }
        Ok(())
    }
}

fn refuse<T>(message: &str) -> Result<T, Error> {
    Err(Error::new(ErrorCode::InvalidTransition, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{decode, encode};
    use crate::model::{Actor, ActorKind, Digest, InstanceId, Target};

    fn run() -> Run {
        Run {
            id: RunId::from_random([1; 16]),
            plan: Digest::of(b"plan"),
            owner: "alice".parse().unwrap(),
            target: Target {
                id: "desk".parse().unwrap(),
                instance: InstanceId::from_random([1; 16]),
            },
            actor: Actor {
                kind: ActorKind::Human,
                id: "alice".parse().unwrap(),
            },
            state: RunState::Authorized,
            changed_at_ms: 100,
        }
    }

    fn first() -> Record {
        Record {
            number: 1,
            run: run().id,
            at_ms: 100,
            event: Event::Started(run()),
        }
    }

    const STATES: [(char, RunState); 8] = [
        ('A', RunState::Authorized),
        ('S', RunState::Switching),
        ('V', RunState::Verifying),
        ('C', RunState::Committed),
        ('R', RunState::RolledBack),
        ('N', RunState::Abandoned),
        ('X', RunState::Conflict),
        ('U', RunState::Unknown),
    ];

    /// `S` is a state; `P2` is prepared for two changes. `+1` and `-1` are an
    /// intent forward and back for change 1; `+1!` and `-1!` say that it is done.
    fn event(text: &str) -> Event {
        let letter = text.chars().next().unwrap();
        if letter == 'P' {
            let previous = vec![None; text[1..].parse().unwrap()];
            return Event::State(StateChange {
                prepared: Some(Prepared { previous }),
                ..StateChange::to(RunState::Prepared)
            });
        }
        if let Some((_, state)) = STATES.iter().find(|(name, _)| *name == letter) {
            return Event::State(StateChange::to(*state));
        }
        let step = Step {
            change: text[1..].trim_end_matches('!').parse().unwrap(),
            direction: match letter {
                '+' => Direction::Forward,
                _ => Direction::Back,
            },
        };
        match text.ends_with('!') {
            true => Event::Done(step),
            false => Event::Intent(step),
        }
    }

    /// Gives the first event that is refused.
    fn play(events: &str) -> Result<History, &str> {
        let mut history = History::new(first()).unwrap();
        for text in events.split_whitespace() {
            let before = history.clone();
            if let Err(e) = history.add(history.next(event(text), 200)) {
                assert_eq!(e.code, ErrorCode::InvalidTransition);
                assert_eq!(history, before, "a refused event changed something");
                return Err(text);
            }
        }
        Ok(history)
    }

    #[test]
    fn every_way_a_run_can_go_is_accepted() {
        for events in [
            "P2 S +1 +1! +2 +2! V C",
            // Never started.
            "N",
            "P1 N",
            // The first change failed without touching anything.
            "P1 S +1 N",
            "P1 S +1 R",
            // The second one failed; the first is undone.
            "P2 S +1 +1! +2 -1 -1! R",
            // It may have been made, so it is undone too.
            "P2 S +1 +1! +2 -2 -2! -1 -1! R",
            "P1 S +1 -1 -1! R",
            // Verification failed.
            "P1 S +1 +1! V -1 -1! R",
            "P1 S +1 +1! V X",
            // The target was gone for a while.
            "P1 S +1 U +1! V C",
            "P1 S +1 +1! U -1 -1! R",
            "P1 S +1 +1! V U V C",
            "P1 S +1 +1! -1 U -1! X",
            // Undoing the second one met a conflict.
            "P2 S +1 +1! +2 +2! -2 -1 -1! X",
            "P2 S +1 +1! +2 +2! -2 -1 -1! U -2! R",
        ] {
            assert!(play(events).is_ok(), "{events}: {:?}", play(events));
        }
    }

    #[test]
    fn an_event_that_cannot_be_true_is_refused() {
        for (events, refused) in [
            ("P1 S +1!", "+1!"),
            ("P1 S -1", "-1"),
            ("P1 S +0", "+0"),
            ("P2 S +2", "+2"),
            ("P1 S +1 +1", "+1"),
            // The first is not known to be done yet.
            ("P2 S +1 +2", "+2"),
            ("P3 S +1 +1! +3", "+3"),
            ("P1 S +1 +1! +1!", "+1!"),
            ("P1 S +1 +1! -1!", "-1!"),
            // Undone in the wrong order, or a new change after an undo.
            ("P2 S +1 +1! +2 +2! -1", "-1"),
            ("P2 S +1 +1! +2 +2! -2 -1 -1! R", "R"),
            ("P1 S +1 +1! -1 -1! +1", "+1"),
            ("P2 S +1 +1! -1 -1! +2", "+2"),
            ("P2 S +1 +1! +2 -1 -1! +2!", "+2!"),
            ("P1 S +1 -1 +1!", "+1!"),
            ("P2 S +1 +1! +2 -1 -1! -2", "-2"),
            // Changes outside switching.
            ("+1", "+1"),
            ("P1 +1", "+1"),
            ("P1 S +1 +1! V +2", "+2"),
            ("P1 S U +1", "+1"),
            // States that contradict the changes.
            ("P1 S +1 V", "V"),
            // Not everything that was planned is done, or more than that.
            ("P1 S V", "V"),
            ("P2 S +1 +1! V", "V"),
            ("P1 S +1 +1! +2", "+2"),
            ("P0 S +1", "+1"),
            ("P1 S +1 +1! N", "N"),
            ("P1 S +1 -1 N", "N"),
            ("P1 S +1 +1! R", "R"),
            ("P1 S +1 +1! -1 R", "R"),
            ("P1 S +1 +1! V -1 -1! C", "C"),
            ("P1 S +1 +1! U -1 V", "V"),
            // Steps that a run cannot skip or repeat.
            ("S", "S"),
            ("A", "A"),
            ("P1 S C", "C"),
            ("P1 P1", "P1"),
        ] {
            assert_eq!(play(events), Err(refused), "{events}");
        }
        for end in ["P1 S +1 +1! V C", "P1 S R", "P1 N", "P1 S X"] {
            for next in ["A", "P1", "S", "V", "C", "R", "N", "X", "U", "+1", "-1"] {
                assert_eq!(play(&format!("{end} {next}")), Err(next), "{end}");
            }
        }
    }

    /// Tries every event after every sequence that is accepted, and checks what
    /// a reader would conclude from the result.
    #[test]
    fn no_accepted_sequence_tells_something_false() {
        use ChangeState::*;
        let names = "P3 S V C R N X U +1 +1! -1 -1! +2 +2! -2 -2! +3 +3! -3 -3!";
        let mut open = vec![History::new(first()).unwrap()];
        let mut seen = Vec::new();
        while let Some(history) = open.pop() {
            let key = (history.run().state, history.changes().to_vec());
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            for name in names.split(' ') {
                let mut next = history.clone();
                if next.add(history.next(event(name), 200)).is_err() {
                    continue;
                }
                assert!(!history.run().state.is_final());
                if name.starts_with('+') {
                    let earlier = &next.changes()[..next.changes().len() - 1];
                    assert!(
                        earlier.iter().all(|c| *c == Done),
                        "{name} after {:?}",
                        history.changes()
                    );
                }
                let changes = next.changes();
                match next.run().state {
                    RunState::Committed => assert_eq!(changes, [Done; 3]),
                    RunState::Verifying if name == "V" => assert_eq!(changes, [Done; 3]),
                    RunState::RolledBack => {
                        assert!(!changes.iter().any(|c| matches!(c, Done | UndoIntended)))
                    }
                    RunState::Abandoned => assert!(changes.iter().all(|c| *c == Intended)),
                    _ => {}
                }
                // Undone from the end: nothing that is done comes after a change
                // that is not. Only the last one can be under way forward.
                let done = changes.iter().take_while(|c| **c == Done).count();
                assert!(!changes[done..].contains(&Done), "{changes:?}");
                let started = changes.iter().position(|c| *c == Intended);
                assert!(started.is_none_or(|i| i + 1 == changes.len()));
                open.push(next);
            }
        }
        assert!(seen.len() > 50, "{}", seen.len());
    }

    #[test]
    fn each_change_is_reported_as_far_as_it_is_known() {
        use ChangeState::*;
        let history = play("P3 S +1 +1! +2 +2! +3 -3 -3! -2").unwrap();
        assert_eq!(history.changes(), [Done, UndoIntended, Undone]);
        for (number, state) in [(0, NotStarted), (1, Done), (3, Undone), (4, NotStarted)] {
            assert_eq!(history.change(number), state);
        }
        assert_eq!(play("P1 S +1").unwrap().change(1), Intended);
        let conflict = play("P2 S +1 +1! +2 +2! -2 -1 -1! X").unwrap();
        assert_eq!(conflict.changes(), [Undone, UndoIntended]);
        assert_eq!(history.states().len(), 2);
        assert_eq!(history.run().changed_at_ms, 200);
    }

    #[test]
    fn what_a_run_was_prepared_for_is_told_once() {
        let mut history = History::new(first()).unwrap();
        let bare = Event::State(StateChange::to(RunState::Prepared));
        assert!(history.add(history.next(bare, 200)).is_err());
        let Event::State(prepared) = event("P2") else {
            unreachable!();
        };
        for state in [RunState::Abandoned, RunState::Switching] {
            let change = StateChange {
                state,
                ..prepared.clone()
            };
            assert!(
                history
                    .add(history.next(Event::State(change), 200))
                    .is_err()
            );
        }
        assert_eq!(history.prepared(), None);
        history.add(history.next(event("P2"), 200)).unwrap();
        history.add(history.next(event("S"), 300)).unwrap();
        assert_eq!(history.prepared(), prepared.prepared.as_ref());
        assert_eq!(history.started_at_ms(), 100);
    }

    #[test]
    fn a_first_record_that_contradicts_itself_is_refused() {
        let changes: [fn(&mut Record); 5] = [
            |r| r.number = 2,
            |r| r.at_ms = 99,
            |r| r.run = RunId::from_random([2; 16]),
            |r| r.event = Event::State(StateChange::to(RunState::Authorized)),
            |r| {
                if let Event::Started(run) = &mut r.event {
                    run.state = RunState::Committed;
                }
            },
        ];
        for change in changes {
            let mut record = first();
            change(&mut record);
            assert!(History::new(record).is_err());
        }
    }

    #[test]
    fn a_record_with_the_longest_possible_list_still_fits() {
        for path in [
            "\u{1}".repeat(4096),
            "/Users/example/x".into(),
            String::new(),
        ] {
            let all = 200_000;
            let left_alone = LeftAlone::new(std::iter::repeat_n(path, all));
            assert!(!left_alone.paths.is_empty());
            assert_eq!(left_alone.paths.len() + left_alone.omitted as usize, all);
            let change = StateChange {
                reason: Some(Error::new(ErrorCode::Internal, "é\u{1b}".repeat(5000))),
                left_alone,
                ..StateChange::to(RunState::Abandoned)
            };
            let mut history = History::new(first()).unwrap();
            let record = history.next(Event::State(change.clone()), 200);
            let bytes = encode(&record).unwrap();
            history.add(decode(&bytes).unwrap()).unwrap();
            assert_eq!(history.states(), [change]);
        }
    }
}
