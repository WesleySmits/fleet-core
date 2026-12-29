//! What a command that failed says: the error, and what that means for what it was
//! asked to do. The code alone cannot tell: the same one can come before the first
//! change and after it.

use serde::{Deserialize, Serialize};

use crate::contract::{Message, Version};
use crate::error::{Error, ErrorCode};

/// Whether this command began with what it was asked to change. What it stores for itself,
/// such as a plan or a measurement, does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Began {
    No,
    Yes,
    /// It can have done nothing, a part or all of it.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub began: Began,
    /// Whether the same command can be given again without harm: what was done already is
    /// left as it is or replaced by the same, and only the rest is done. That does not say
    /// that it works then.
    pub can_repeat: bool,
}

impl Action {
    /// What an error means that comes before the first change. If it can come after it too,
    /// nobody knows from the code.
    pub fn after(code: ErrorCode) -> Self {
        use ErrorCode::*;
        // Without a wildcard, so that somebody has to think about a new one.
        let began = match code {
            OutcomeUnknown | UnsettledRun | RunExists | InvalidTransition | NotDurable
            | Interrupted => Began::Unknown,
            Internal | Usage | InvalidValue | InvalidMessage | MessageTooLarge | DuplicateKey
            | UnexpectedSchema | UnsupportedVersion | InvalidSyntax | UnknownField
            | MissingField | UnknownProfile | UnsafePath | NameConflict | DuplicatePin
            | MissingPin | DependencyCycle | MissingFile | Unreadable | PackageTooLarge
            | ContentMismatch | MissingObject | DamagedObject | MissingRelease
            | ModifiedRelease | UnknownRun | AmbiguousRun | DamagedJournal | DamagedPlan
            | ForeignOwner | WrongTarget | NotPermitted | GrantExpired | ExpiredPlan
            | ApprovalRequired | NotApproved | OutdatedPlan | Busy | AlreadyExists | NotManaged
            | Withdrawn | NothingToRollBack | StillRequired | NotReachable | NotPaired
            | NotInstalled | TimedOut | NoOffer | UnsafeStorage => Began::No,
        };
        Self {
            began,
            can_repeat: began == Began::No,
        }
    }
}

/// `fleet.error`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    #[serde(flatten)]
    pub error: Error,
    /// `None` if nobody said it, as in a Fleet before 0.5.0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
}

impl Message for Failure {
    const SCHEMA: &'static str = "fleet.error";
    /// 1.1: `not-installed` and `timed-out`. 1.2: `action`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

/// Only for an error that [`Action::after`] is right about. A command that changes
/// something without that promise has to use [`Failure::during`] from its first change on.
impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let action = Some(Action::after(error.code));
        Self { error, action }
    }
}

impl Failure {
    /// For an error after the first change can have been made, whatever its code is.
    pub fn during(error: Error, began: Began, can_repeat: bool) -> Self {
        let action = Some(Action { began, can_repeat });
        Self { error, action }
    }

    /// For a command that only looks or plans, for one run, and for an operation. Whatever
    /// else went wrong, such as with storing what it saw, or with an earlier run that is in the
    /// way, it says `OutcomeUnknown` if it can have begun.
    pub fn told(error: Error) -> Self {
        match error.code {
            ErrorCode::OutcomeUnknown => error.into(),
            _ => Self::during(error, Began::No, true),
        }
    }

    /// Like [`Failure::during`], for a command that does only what is still to be done when it
    /// is given again. If the outcome is unknown, somebody has to look at that first. And
    /// what may not survive a loss of power looks done to the next one, which would go on
    /// with it, also on another computer.
    pub fn resumable(error: Error, began: Began) -> Self {
        match error.code {
            ErrorCode::OutcomeUnknown => error.into(),
            ErrorCode::NotDurable => Self::during(error, began, false),
            _ => Self::during(error, began, true),
        }
    }
}

/// Of several things that went wrong in one command, the one to report: whatever may not
/// last comes first, because [`Failure::resumable`] looks at the code.
pub(crate) fn foremost(errors: impl IntoIterator<Item = Error>) -> Option<Error> {
    errors
        .into_iter()
        .min_by_key(|e| e.code != ErrorCode::NotDurable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{decode, encode};
    use crate::error::CODES;

    /// A program may offer to do it again only because of this. So a code that also comes
    /// after something began is never one of the safe ones.
    #[test]
    fn every_code_says_whether_something_can_have_begun() {
        let mut uncertain = Vec::new();
        for (code, name, exit) in CODES {
            let action = Action::after(code);
            assert_eq!(action.can_repeat, action.began == Began::No, "{name}");
            assert_ne!(action.began, Began::Yes, "{name}");
            // Which says that nobody knows how something ended.
            assert!(exit != 6 || !action.can_repeat, "{name}");
            if !action.can_repeat {
                uncertain.push(name);
            }
        }
        uncertain.sort_unstable();
        assert_eq!(
            uncertain,
            [
                "interrupted",
                "invalid-transition",
                "not-durable",
                "outcome-unknown",
                "run-exists",
                "unsettled-run",
            ]
        );
    }

    #[test]
    fn every_code_can_be_read_back_with_every_action() {
        for (code, name, _) in CODES {
            let error = || Error::new(code, "why");
            for (began, word) in [
                (Began::No, "no"),
                (Began::Yes, "yes"),
                (Began::Unknown, "unknown"),
            ] {
                for can_repeat in [true, false] {
                    let failure = Failure::during(error(), began, can_repeat);
                    let bytes = encode(&failure).unwrap();
                    assert_eq!(decode::<Failure>(&bytes).unwrap(), failure);
                    let written: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    let action = serde_json::json!({"began": word, "can_repeat": can_repeat});
                    assert_eq!(written["data"]["action"], action);
                    assert_eq!(written["data"]["code"], name);
                }
            }
            // As a Fleet before 0.5.0 writes it.
            let data = serde_json::json!({"code": name, "message": "why"});
            let old = serde_json::json!({
                "schema": "fleet.error", "version": {"major": 1, "minor": 1}, "data": data,
            });
            let old: Failure = decode(old.to_string().as_bytes()).unwrap();
            assert_eq!((old.error, old.action), (error(), None));
        }
    }

    /// `Failure` cannot refuse a field by itself, because it takes in those of an error.
    #[test]
    fn a_field_that_nobody_knows_is_refused() {
        let action = r#"{"began":"no","can_repeat":true}"#;
        for (action, more) in [
            (action, r#","new":1"#),
            (r#"{"began":"no","can_repeat":true,"new":1}"#, ""),
            (r#"{"began":"no"}"#, ""),
            (r#"{"began":"maybe","can_repeat":true}"#, ""),
        ] {
            let text = format!(
                r#"{{"schema":"fleet.error","version":{{"major":1,"minor":2}},"data":{{"code":"busy","message":"why","action":{action}{more}}}}}"#
            );
            assert!(decode::<Failure>(text.as_bytes()).is_err(), "{text}");
        }
    }

    /// Such as a plan that could not be stored for certain, or an earlier run in the way.
    #[test]
    fn only_an_unknown_outcome_says_that_a_run_or_an_operation_can_have_begun() {
        for (code, name, _) in CODES {
            let action = Failure::told(Error::new(code, "why")).action;
            let is_known = code != ErrorCode::OutcomeUnknown;
            let began = if is_known { Began::No } else { Began::Unknown };
            let can_repeat = is_known;
            assert_eq!(action, Some(Action { began, can_repeat }), "{name}");
        }
    }

    #[test]
    fn what_may_not_last_is_never_hidden_by_another_error() {
        let codes = |codes: &[ErrorCode]| {
            let errors: Vec<_> = codes.iter().map(|code| Error::new(*code, "why")).collect();
            foremost(errors).map(|e| e.code)
        };
        let (other, lost) = (ErrorCode::Internal, ErrorCode::NotDurable);
        assert_eq!(codes(&[other, lost]), Some(lost));
        assert_eq!(codes(&[lost, other]), Some(lost));
        assert_eq!(codes(&[ErrorCode::Busy, other]), Some(ErrorCode::Busy));
        assert_eq!(codes(&[]), None);
    }

    #[test]
    fn work_that_can_go_on_still_waits_for_what_is_unknown_or_may_not_last() {
        for (code, name, _) in CODES {
            let action = Failure::resumable(Error::new(code, "why"), Began::Yes).action;
            let (began, can_repeat) = match code {
                ErrorCode::OutcomeUnknown => (Began::Unknown, false),
                ErrorCode::NotDurable => (Began::Yes, false),
                _ => (Began::Yes, true),
            };
            assert_eq!(action, Some(Action { began, can_repeat }), "{name}");
        }
    }
}
