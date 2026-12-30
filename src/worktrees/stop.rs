//! What stops Fleet from changing something in a worktree.

use std::path::Path;

use serde_json::Value;

use super::examine;
use crate::error::{Error, ErrorCode};
use crate::look::Here;
use crate::model::worktree::{Reason, Verdict, Worktree};
use crate::operate::Ask;

/// Somebody works in it, or it is not known what is in it. That it has changes or
/// commits of its own is why somebody saves it.
pub const TO_SAVE: &[Reason] = &[
    Reason::MainCheckout,
    Reason::FolderMissing,
    Reason::Locked,
    Reason::TaskActive,
    Reason::InUse,
    Reason::RecentlyActive,
    Reason::Conflicted,
    Reason::OperationInProgress,
    Reason::HiddenChanges,
    Reason::Submodules,
    Reason::NestedRepository,
    Reason::OtherDisk,
    Reason::ActivityUnknown,
    Reason::Incomplete,
];

/// Putting something back replaces nothing, so what nobody knows does not stop it. Who
/// just saved it can change their mind at once.
pub const TO_RESTORE: &[Reason] = &[
    Reason::MainCheckout,
    Reason::FolderMissing,
    Reason::TaskActive,
    Reason::InUse,
    Reason::Conflicted,
    Reason::OperationInProgress,
];

/// Looks at this worktree at this moment. An error if one of these reasons is there.
pub fn nobody_works_in(
    here: &Here<'_>,
    path: &str,
    stops: &[Reason],
    tell: &mut Ask<'_>,
) -> Result<Worktree, Error> {
    let found = examine(here, Path::new(path), tell)?;
    if found.path != path {
        let message = format!("the way to this worktree has a link in it now: {path}");
        return Err(Error::new(ErrorCode::UnsafePath, message));
    }
    let reasons = match &found.verdict {
        Verdict::Protected { reasons } => &reasons[..],
        Verdict::Removable => &[],
    };
    let stops: Vec<_> = reasons.iter().filter(|one| stops.contains(one)).collect();
    if stops.is_empty() {
        return Ok(found);
    }
    let names: Vec<_> = stops.iter().map(|reason| name(reason)).collect();
    let mut message = format!(
        "Fleet leaves this worktree alone, because of: {}",
        names.join(", ")
    );
    if stops.contains(&&Reason::InUse) {
        message += ". A terminal that is in the folder counts too";
        if let Some(told) = found.facts.told_of_use() {
            message += &format!(". {told}");
        }
    }
    if let Some(problem) = found.problems.first() {
        message += &format!(". {problem}");
    }
    Err(Error::new(ErrorCode::NotPermitted, message))
}

/// As it is in JSON and in the documentation.
fn name(reason: &Reason) -> String {
    match serde_json::to_value(reason) {
        Ok(Value::String(name)) => name,
        _ => "?".into(),
    }
}

/// The first one, and how many there are.
pub fn together(troubles: Vec<Error>) -> Option<Error> {
    let more = troubles.len().saturating_sub(1);
    let first = troubles.into_iter().next()?;
    Some(match more {
        0 => first,
        _ => Error::new(first.code, format!("{first}; and {more} more like this")),
    })
}
