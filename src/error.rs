use std::fmt;

use serde::{Deserialize, Serialize};

/// A stable, machine-readable reason. Texts may change; codes may not.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ErrorCode {
    /// A failure inside Fleet or the operating system.
    Internal,
    /// The command line is wrong.
    Usage,
    /// A name, digest or other value has the wrong form.
    InvalidValue,
    /// The message is not valid for its schema.
    InvalidMessage,
    MessageTooLarge,
    DuplicateKey,
    /// The message has another schema than the reader asked for.
    UnexpectedSchema,
    /// The message is from a version that this program cannot read.
    UnsupportedVersion,
    /// The configuration is not valid TOML.
    InvalidSyntax,
    UnknownField,
    MissingField,
    /// A target uses a profile that does not exist.
    UnknownProfile,
    /// A path could lead outside the folder it belongs to.
    UnsafePath,
    /// Two things would get the same name in the same place.
    NameConflict,
    /// A package is pinned more than once.
    DuplicatePin,
    /// A package is used but not pinned.
    MissingPin,
    /// Packages require each other in a circle.
    DependencyCycle,
    MissingFile,
    /// It exists, but the operating system does not let Fleet read it.
    Unreadable,
    PackageTooLarge,
    /// The bytes are not the ones that the digest and size promise.
    ContentMismatch,
    /// Contents that Fleet should have stored are not there.
    MissingObject,
    /// Stored contents changed after Fleet checked them.
    DamagedObject,
    MissingRelease,
    /// An installed package folder is not as Fleet built it.
    ModifiedRelease,
    /// Another run has to be finished or reconciled first.
    UnsettledRun,
    /// The run was started before. Its journal says how it went.
    RunExists,
    UnknownRun,
    /// The start of a run ID fits more than one run.
    AmbiguousRun,
    /// A record of a run is missing, damaged or impossible.
    DamagedJournal,
    /// A stored plan is not as Fleet made it.
    DamagedPlan,
    /// A run cannot move between these two states.
    InvalidTransition,
    /// The resource belongs to another owner.
    ForeignOwner,
    /// The work is meant for another computer than this one.
    WrongTarget,
    NotPermitted,
    GrantExpired,
    /// A plan can only be carried out for a short time.
    ExpiredPlan,
    /// Nobody said yes to it, and there is no terminal to ask in.
    ApprovalRequired,
    /// The answer was not `yes`, or it was a yes to something else.
    NotApproved,
    /// What is there is not what the plan was made for.
    OutdatedPlan,
    /// A run stopped halfway, or its outcome could not be told. Its journal says
    /// how far it came.
    OutcomeUnknown,
    /// Another process is using it. Trying again later can work.
    Busy,
    AlreadyExists,
    /// Something that Fleet did not make is in the way.
    NotManaged,
    /// It was written, but a loss of power can undo it.
    NotDurable,
    /// The process of a run ended before the run did. What it changed was put
    /// back.
    Interrupted,
    /// A plan was taken back before anybody carried it out.
    Withdrawn,
    /// Only a run that ended as `committed` can be rolled back.
    NothingToRollBack,
    /// Going back would take away what another skill needs.
    StillRequired,
    /// There was no connection with another computer, or it was lost.
    NotReachable,
    /// The two computers do not know each other, or not any more.
    NotPaired,
    /// The program or service that has to answer is not on this computer.
    NotInstalled,
    /// Something on this computer gave no answer in time.
    TimedOut,
    /// Nobody offers a pairing here, or the offer cannot be used any more.
    NoOffer,
    /// Something in or around the state folder is not as Fleet leaves it, such
    /// as a symbolic link or permissions for others.
    UnsafeStorage,
}

impl ErrorCode {
    /// Exit codes group errors by what the caller should do next.
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Internal | Self::InvalidTransition | Self::NotDurable | Self::TimedOut => 1,
            Self::Usage => 2,
            Self::InvalidValue
            | Self::InvalidMessage
            | Self::MessageTooLarge
            | Self::DuplicateKey
            | Self::UnexpectedSchema
            | Self::UnsupportedVersion
            | Self::InvalidSyntax
            | Self::UnknownField
            | Self::MissingField
            | Self::UnknownProfile
            | Self::UnsafePath
            | Self::NameConflict
            | Self::DuplicatePin
            | Self::MissingPin
            | Self::DependencyCycle
            | Self::MissingFile
            | Self::Unreadable
            | Self::PackageTooLarge
            | Self::ContentMismatch
            | Self::UnknownRun
            | Self::AmbiguousRun => 3,
            Self::ForeignOwner
            | Self::WrongTarget
            | Self::NotPermitted
            | Self::GrantExpired
            | Self::ExpiredPlan
            | Self::ApprovalRequired
            | Self::NotApproved
            | Self::NotPaired
            | Self::NoOffer => 4,
            Self::Busy
            | Self::AlreadyExists
            | Self::UnsafeStorage
            | Self::MissingObject
            | Self::DamagedObject
            | Self::MissingRelease
            | Self::ModifiedRelease
            | Self::OutdatedPlan
            | Self::RunExists
            | Self::DamagedJournal
            | Self::DamagedPlan
            | Self::NotManaged
            | Self::Interrupted
            | Self::Withdrawn
            | Self::NothingToRollBack
            | Self::StillRequired
            | Self::NotReachable
            | Self::NotInstalled => 5,
            Self::OutcomeUnknown | Self::UnsettledRun => 6,
        }
    }
}

/// The same name as in JSON.
impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.serialize(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Untrusted")]
pub struct Error {
    pub code: ErrorCode,
    /// For people. Never contains file contents or secrets.
    message: String,
}

/// An error from another program goes through `Error::new` like our own.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Untrusted {
    code: ErrorCode,
    message: String,
}

impl From<Untrusted> for Error {
    fn from(error: Untrusted) -> Self {
        Self::new(error.code, error.message)
    }
}

const MAX_MESSAGE_CHARS: usize = 1000;

/// For untrusted text that people will see. Escapes what could steer a
/// terminal, start a new line or make text look different from what it is, and
/// keeps the length reasonable.
pub fn printable(text: &str) -> String {
    let mut out = String::new();
    let mut length = 0;
    for c in text.chars() {
        let hidden = matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
        let piece = if hidden || c.is_control() {
            c.escape_unicode().to_string()
        } else {
            c.to_string()
        };
        length += piece.chars().count();
        if length >= MAX_MESSAGE_CHARS {
            out.push('…');
            break;
        }
        out += &piece;
    }
    out
}

/// For free text next to what Fleet says itself: without the quotes, a license
/// could contain what looks like a fact about the package. Put it at the end of
/// its line, because some scripts change the order of what follows them.
pub fn quoted(text: &str) -> String {
    printable(&format!("{text:?}"))
}

impl Error {
    pub fn new(code: ErrorCode, message: impl AsRef<str>) -> Self {
        Self {
            code,
            message: printable(message.as_ref()),
        }
    }
}

impl Error {
    /// The same with a message of at most this many characters. One that lost its
    /// end shows that.
    pub fn shortened(&self, most: usize) -> Self {
        let mut short = self.clone();
        if short.message.chars().count() > most {
            let kept = short.message.chars().take(most - 1);
            short.message = kept.chain(['…']).collect();
        }
        short
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_text_cannot_steer_the_terminal_or_hide() {
        let error = Error::new(ErrorCode::Usage, "a\u{1b}[2J\r\nfleet: done é");
        assert_eq!(error.message, "a\\u{1b}[2J\\u{d}\\u{a}fleet: done é");
        for hidden in [
            '\u{61c}',
            '\u{200b}',
            '\u{202e}',
            '\u{2066}',
            '\u{feff}',
            '\u{e0041}',
        ] {
            let error = Error::new(ErrorCode::Usage, hidden.to_string());
            assert!(error.message.is_ascii(), "{error:?}");
        }
    }

    #[test]
    fn an_error_from_another_program_is_escaped_too() {
        let json = r#"{"code":"usage","message":"a\u001bb"}"#;
        let error: Error = serde_json::from_str(json).unwrap();
        assert_eq!(error.message, "a\\u{1b}b");
    }

    #[test]
    fn messages_stay_short_and_are_not_changed_twice() {
        let once = Error::new(ErrorCode::Usage, "\u{1b}é".repeat(100_000));
        assert!(once.message.chars().count() <= MAX_MESSAGE_CHARS);
        assert_eq!(Error::new(ErrorCode::Usage, &once.message), once);
    }

    #[test]
    fn a_shorter_message_shows_that_something_is_gone() {
        let error = Error::new(ErrorCode::Busy, "één twee");
        assert_eq!(error.shortened(8), error);
        let short = error.shortened(4);
        assert_eq!((short.code, &*short.message), (ErrorCode::Busy, "één…"));
    }

    /// Codes and exit codes are a promise to scripts.
    #[test]
    fn codes_keep_their_name_and_exit_code() {
        use ErrorCode::*;
        for (code, name, exit) in [
            (Internal, "internal", 1),
            (InvalidTransition, "invalid-transition", 1),
            (Usage, "usage", 2),
            (InvalidValue, "invalid-value", 3),
            (InvalidMessage, "invalid-message", 3),
            (MessageTooLarge, "message-too-large", 3),
            (DuplicateKey, "duplicate-key", 3),
            (UnexpectedSchema, "unexpected-schema", 3),
            (UnsupportedVersion, "unsupported-version", 3),
            (InvalidSyntax, "invalid-syntax", 3),
            (UnknownField, "unknown-field", 3),
            (MissingField, "missing-field", 3),
            (UnknownProfile, "unknown-profile", 3),
            (UnsafePath, "unsafe-path", 3),
            (NameConflict, "name-conflict", 3),
            (DuplicatePin, "duplicate-pin", 3),
            (MissingPin, "missing-pin", 3),
            (DependencyCycle, "dependency-cycle", 3),
            (MissingFile, "missing-file", 3),
            (Unreadable, "unreadable", 3),
            (PackageTooLarge, "package-too-large", 3),
            (ContentMismatch, "content-mismatch", 3),
            (UnknownRun, "unknown-run", 3),
            (AmbiguousRun, "ambiguous-run", 3),
            (ForeignOwner, "foreign-owner", 4),
            (WrongTarget, "wrong-target", 4),
            (NotPermitted, "not-permitted", 4),
            (GrantExpired, "grant-expired", 4),
            (ExpiredPlan, "expired-plan", 4),
            (ApprovalRequired, "approval-required", 4),
            (NotApproved, "not-approved", 4),
            (OutdatedPlan, "outdated-plan", 5),
            (OutcomeUnknown, "outcome-unknown", 6),
            (Busy, "busy", 5),
            (AlreadyExists, "already-exists", 5),
            (NotDurable, "not-durable", 1),
            (UnsafeStorage, "unsafe-storage", 5),
            (MissingObject, "missing-object", 5),
            (DamagedObject, "damaged-object", 5),
            (MissingRelease, "missing-release", 5),
            (ModifiedRelease, "modified-release", 5),
            (UnsettledRun, "unsettled-run", 6),
            (RunExists, "run-exists", 5),
            (DamagedJournal, "damaged-journal", 5),
            (DamagedPlan, "damaged-plan", 5),
            (NotManaged, "not-managed", 5),
            (Interrupted, "interrupted", 5),
            (Withdrawn, "withdrawn", 5),
            (NothingToRollBack, "nothing-to-roll-back", 5),
            (StillRequired, "still-required", 5),
            (NotReachable, "not-reachable", 5),
            (NotPaired, "not-paired", 4),
            (NoOffer, "no-offer", 4),
            (NotInstalled, "not-installed", 5),
            (TimedOut, "timed-out", 1),
        ] {
            assert_eq!(serde_json::to_value(code).unwrap(), name);
            assert_eq!(code.exit_code(), exit, "{name}");
            assert_eq!(code.to_string(), name);
        }
    }
}
