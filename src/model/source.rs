//! What a place that Fleet looks at gave. An empty list and a list that nobody
//! could read are never the same thing.

use serde::{Deserialize, Serialize};

use super::Millis;
use crate::error::{Error, ErrorCode};

/// How much one source gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceState {
    /// Everything there is. An empty list means that there is nothing.
    Complete,
    /// What is in `data` is right, but there is more, or some of it is unknown.
    Partial,
    /// This computer does not have it, so there is nothing to read. No failure.
    Absent,
    /// It is there, or can be, and nobody knows what is in it.
    Failed,
}

/// Something that could not be read, and how often for the same reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Problem {
    pub error: Error,
    pub count: u32,
}

/// The answer of one source at one moment. It only holds what is possible: data if
/// it is complete or partial, and a problem if it is anything but complete.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Untrusted<T>")]
pub struct Source<T> {
    state: SourceState,
    /// Before the reading began, on the clock of the computer that it is about. So
    /// nothing in it is older than it seems.
    read_at_ms: Millis,
    data: Option<T>,
    problems: Vec<Problem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Untrusted<T> {
    state: SourceState,
    read_at_ms: Millis,
    data: Option<T>,
    problems: Vec<Problem>,
}

impl<T> TryFrom<Untrusted<T>> for Source<T> {
    type Error = Error;

    fn try_from(from: Untrusted<T>) -> Result<Self, Error> {
        use SourceState::{Complete, Partial};
        let has_data = matches!(from.state, Complete | Partial);
        let has_problems = from.state != Complete;
        if from.data.is_some() != has_data || from.problems.is_empty() == has_problems {
            let message = "a source says something else than what it holds";
            return Err(Error::new(ErrorCode::InvalidMessage, message));
        }
        Ok(Self {
            state: from.state,
            read_at_ms: from.read_at_ms,
            data: from.data,
            problems: from.problems,
        })
    }
}

/// Collects what goes wrong while a source is read. The same error counts once.
#[derive(Debug, Default)]
pub struct Problems(Vec<Problem>);

/// More different errors than this say nothing more, and have to fit somewhere.
const MAX_PROBLEMS: usize = 20;

impl Problems {
    pub fn add(&mut self, error: Error) {
        let is_same = |known: &&mut Problem| known.error == error;
        if let Some(known) = self.0.iter_mut().find(is_same) {
            known.count = known.count.saturating_add(1);
        } else if self.0.len() < MAX_PROBLEMS {
            self.0.push(Problem { error, count: 1 });
        } else if let Some(last) = self.0.last_mut() {
            // The last one stands for all the others.
            let message = "there were other problems too";
            last.error = Error::new(ErrorCode::Internal, message);
            last.count = last.count.saturating_add(1);
        }
    }

    /// Keeps the value, or the reason why there is none.
    pub fn keep<T>(&mut self, result: Result<T, Error>) -> Option<T> {
        result.map_err(|e| self.add(e)).ok()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<T> Source<T> {
    /// Complete without problems, and partial with them.
    pub fn new(read_at_ms: Millis, data: T, problems: Problems) -> Self {
        let state = match problems.is_empty() {
            true => SourceState::Complete,
            false => SourceState::Partial,
        };
        Self {
            state,
            read_at_ms,
            data: Some(data),
            problems: problems.0,
        }
    }

    pub fn absent(read_at_ms: Millis, why: Error) -> Self {
        Self::nothing(SourceState::Absent, read_at_ms, why)
    }

    pub fn failed(read_at_ms: Millis, why: Error) -> Self {
        Self::nothing(SourceState::Failed, read_at_ms, why)
    }

    fn nothing(state: SourceState, read_at_ms: Millis, error: Error) -> Self {
        Self {
            state,
            read_at_ms,
            data: None,
            problems: vec![Problem { error, count: 1 }],
        }
    }

    pub fn state(&self) -> SourceState {
        self.state
    }

    pub fn read_at_ms(&self) -> Millis {
        self.read_at_ms
    }

    pub fn data(&self) -> Option<&T> {
        self.data.as_ref()
    }

    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }

    pub fn has_failed(&self) -> bool {
        self.state == SourceState::Failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> Error {
        Error::new(ErrorCode::Unreadable, text)
    }

    #[test]
    fn a_source_that_could_not_be_read_is_not_an_empty_list() {
        let empty = Source::new(5, Vec::<u8>::new(), Problems::default());
        assert_eq!(empty.state(), SourceState::Complete);
        assert_eq!(empty.data(), Some(&Vec::new()));
        for source in [
            Source::failed(5, error("no")),
            Source::<Vec<u8>>::absent(5, error("no")),
        ] {
            assert_eq!((source.data(), source.problems().len()), (None, 1));
            assert_ne!(source, empty);
        }
    }

    #[test]
    fn a_problem_makes_it_partial_and_the_same_one_counts_up() {
        let mut problems = Problems::default();
        assert_eq!(problems.keep(Ok(1)), Some(1));
        for text in ["a", "b", "a"] {
            assert_eq!(problems.keep(Err::<u8, _>(error(text))), None);
        }
        let source = Source::new(5, [1], problems);
        assert_eq!(source.state(), SourceState::Partial);
        let counts: Vec<_> = source.problems().iter().map(|p| p.count).collect();
        assert_eq!(counts, [2, 1]);

        let mut many = Problems::default();
        (0..100).for_each(|n| many.add(error(&n.to_string())));
        assert_eq!(many.0.len(), MAX_PROBLEMS);
        assert_eq!(many.0.iter().map(|p| p.count).sum::<u32>(), 100);
    }

    #[test]
    fn an_impossible_source_is_not_read() {
        let problem = r#"{"error":{"code":"busy","message":"x"},"count":1}"#;
        for (state, data, problems, is_right) in [
            ("complete", "[1]", "", true),
            ("complete", "[1]", problem, false),
            ("complete", "null", "", false),
            ("partial", "[1]", problem, true),
            ("partial", "[1]", "", false),
            ("partial", "null", problem, false),
            ("absent", "null", problem, true),
            ("absent", "[]", problem, false),
            ("failed", "null", problem, true),
            ("failed", "null", "", false),
            ("failed", "[]", problem, false),
        ] {
            let json = format!(
                r#"{{"state":"{state}","read_at_ms":5,"data":{data},"problems":[{problems}]}}"#
            );
            let read = serde_json::from_str::<Source<Vec<u8>>>(&json);
            assert_eq!(read.is_ok(), is_right, "{json}");
        }
    }
}
