//! Files in a checkout that no commit has. `docs/worktrees.md` explains the values.

use serde::{Deserialize, Serialize};

/// One file, or a folder that is new as a whole. Never what is in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unsaved {
    /// Below the checkout.
    pub path: String,
    pub kind: UnsavedKind,
    pub is_folder: bool,
    pub staged: Staged,
    /// Of what is there now. `None` if there is nothing.
    pub disk_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnsavedKind {
    /// The commit has another version of it.
    Changed,
    /// The commit has it, and the checkout has not.
    Deleted,
    /// The commit does not have it.
    New,
    /// The same, and a rule tells Git to leave it alone. Only what no program can make
    /// again.
    Ignored,
    /// Git waits for somebody to choose between versions.
    Conflicted,
}

/// What the index says about it, which is what the next commit gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Staged {
    /// The same as the commit.
    No,
    /// What is in the checkout.
    Yes,
    /// A version that is neither in the commit nor in the checkout.
    Other,
}
