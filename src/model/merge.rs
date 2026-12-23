//! Whether the work of a checkout is in the default branch of the remote.
//! `docs/worktrees.md` explains the values.

use serde::{Deserialize, Serialize};

use crate::error::Error;

/// How the commits of a checkout got into another branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MergeState {
    /// The commit itself is in it.
    Ancestor,
    /// Each commit has one in it with the same changes, as after a rebase.
    SameChanges,
    /// Merging would change nothing, as after a squash.
    SameResult,
    NotMerged,
    /// `problem` says why.
    Unknown,
}

/// What Git knows on this computer, as it was last fetched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Merge {
    pub state: MergeState,
    /// The full name of the branch that this is about. `None` if nobody knows what
    /// the default branch is.
    pub into: Option<String>,
    /// How many commits are not in that branch. `None` if unknown.
    pub own_commits: Option<u32>,
    /// Nobody ever made a commit here, so `ancestor` does not mean that something was
    /// finished. `None` if nothing tells.
    pub is_unused: Option<bool>,
    pub problem: Option<Error>,
}

impl Merge {
    pub fn unknown(problem: Error) -> Self {
        Self {
            state: MergeState::Unknown,
            into: None,
            own_commits: None,
            is_unused: None,
            problem: Some(problem),
        }
    }
}
