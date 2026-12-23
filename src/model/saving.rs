//! The two operations on a worktree that has to stay: moving what no commit has to a
//! backup, and putting it back.

use serde::{Deserialize, Serialize};

use super::{CheckoutId, Digest, Millis, RunId, UnsavedKind};
use crate::error::{Error, ErrorCode, quoted};

/// How many paths a plan names. `fleet worktrees changes` has all of them.
pub const MAX_NAMED: usize = 10;

/// The name of the backup is the ID of the operation that makes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveTask {
    pub worktree: CheckoutId,
    pub path: String,
    /// What Git keeps for all checkouts of the repository. The backup is in there.
    pub git_dir: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub moved: Moved,
    /// How many of these were ready for the next commit. They will not be any more.
    pub staged: u32,
    /// Of everything that moves, and when it changed.
    pub contents: Digest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreTask {
    pub backup: RunId,
    pub saved_at_ms: Millis,
    /// Where it is.
    pub folder: String,
    /// The worktree that gets it.
    pub path: String,
    pub moved: Moved,
    /// Of everything that moves, and what is in its place now.
    pub contents: Digest,
}

/// What goes from one place to the other.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Moved {
    pub changed: u32,
    pub deleted: u32,
    pub new: u32,
    pub ignored: u32,
    pub disk_bytes: u64,
    pub first: Vec<String>,
}

impl Moved {
    pub fn count(&self) -> u32 {
        self.changed + self.deleted + self.new + self.ignored
    }

    pub fn add(&mut self, path: &str, kind: UnsavedKind, disk_bytes: Option<u64>) {
        *match kind {
            UnsavedKind::Changed | UnsavedKind::Conflicted => &mut self.changed,
            UnsavedKind::Deleted => &mut self.deleted,
            UnsavedKind::New => &mut self.new,
            UnsavedKind::Ignored => &mut self.ignored,
        } += 1;
        self.disk_bytes += disk_bytes.unwrap_or(0);
        if self.first.len() < MAX_NAMED {
            self.first.push(path.into());
        }
    }

    fn is_good(&self) -> bool {
        let counts = [self.changed, self.deleted, self.new, self.ignored];
        let count = counts
            .iter()
            .try_fold(0_u32, |sum, one| sum.checked_add(*one));
        count.is_some_and(|count| self.first.len() == MAX_NAMED.min(count as usize))
            && !self.first.is_empty()
    }
}

impl SaveTask {
    pub(super) fn check(&self) -> Result<(), Error> {
        let is_good = self.worktree == CheckoutId::of(&self.path)
            && is_whole(&self.git_dir)
            // First, so that the sum of these numbers is one.
            && self.moved.is_good()
            && self.staged <= self.moved.count();
        check(&self.path, &self.moved, is_good)
    }
}

impl RestoreTask {
    pub(super) fn check(&self) -> Result<(), Error> {
        check(&self.path, &self.moved, is_whole(&self.folder))
    }
}

fn is_whole(path: &str) -> bool {
    path.starts_with('/') && !path.contains('\0')
}

fn check(path: &str, moved: &Moved, is_good: bool) -> Result<(), Error> {
    if is_good && is_whole(path) && moved.is_good() {
        return Ok(());
    }
    let message = format!("Fleet would never plan this for {}", quoted(path));
    Err(Error::new(ErrorCode::InvalidValue, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plan_that_fleet_would_never_make_is_refused() {
        let mut moved = Moved::default();
        for number in 0..12 {
            moved.add(&number.to_string(), UnsavedKind::New, Some(1));
        }
        let path = "/work/side".to_owned();
        let good = SaveTask {
            worktree: CheckoutId::of(&path),
            path,
            git_dir: "/work/main/.git".into(),
            branch: None,
            head: None,
            moved,
            staged: 12,
            contents: Digest::of(b""),
        };
        assert_eq!(good.check(), Ok(()));
        let wrong = |change: fn(&mut SaveTask)| {
            let mut task = good.clone();
            change(&mut task);
            assert!(task.check().is_err(), "{task:?}");
        };
        wrong(|task| task.path = "/work/other".into());
        wrong(|task| task.git_dir = "main/.git".into());
        wrong(|task| task.staged = 13);
        wrong(|task| task.moved = Moved::default());
        wrong(|task| task.moved.new = 2);
        wrong(|task| task.moved.changed = u32::MAX);
        wrong(|task| task.moved.first.truncate(9));
    }
}
