//! What `fleet worktrees save` writes down about a backup, before it moves anything.
//! `docs/worktrees.md` explains the folder that it is in.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{CheckoutId, Digest, Millis, RunId, UnsavedKind};
use crate::contract::Message;
use crate::error::{Error, ErrorCode, quoted};

/// More could not be judged by anybody, and would make this file too large.
pub const MAX_SAVED: usize = 2000;

/// For somebody who finds the folder and has no Fleet.
pub const ABOUT: &str = "Fleet moved files of a Git worktree to this folder. 'files' has them, \
                         with the paths that they had below 'path'. An entry that is not there \
                         was not moved, or was put back. 'committed' has the versions from Git \
                         that are not in the worktree at this moment.";

/// It is complete before the first file moves, and never changes after that. What
/// became of each entry shows only from where its file is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub about: String,
    pub backup: RunId,
    pub saved_at_ms: Millis,
    pub worktree: CheckoutId,
    /// Where the worktree was.
    pub path: String,
    pub branch: Option<String>,
    pub head: Option<String>,
    pub entries: Vec<SavedEntry>,
}

impl Message for Manifest {
    const SCHEMA: &'static str = "fleet.backup";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedEntry {
    /// Below the worktree, and the same below `files`.
    pub path: String,
    pub kind: UnsavedKind,
    pub is_folder: bool,
    /// It was ready for the next commit. Putting it back does not do that again.
    pub was_staged: bool,
    pub disk_bytes: Option<u64>,
    /// What came in its place. `None` if the commit does not have it.
    pub committed: Option<Committed>,
}

impl SavedEntry {
    /// Whether there was a file to move. If not, only the version of the commit moved.
    pub fn has_file(&self) -> bool {
        self.kind != UnsavedKind::Deleted
    }
}

/// The version of the last commit, exactly as Git keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Committed {
    pub object: String,
    pub form: Form,
    pub bytes: u64,
    /// Of its contents, or of where the link leads.
    pub digest: Digest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Form {
    File,
    Program,
    Link,
}

impl Manifest {
    /// Refuses one that could lead anywhere else than into the worktree and the backup.
    /// Any program can change a file in a repository.
    pub fn check(&self, backup: &RunId) -> Result<(), Error> {
        let wrong = |what: &str| {
            let message = format!("the manifest of the backup {backup} {what}");
            Err(Error::new(ErrorCode::ContentMismatch, message))
        };
        if self.backup != *backup {
            return wrong("is about another backup");
        }
        if self.worktree != CheckoutId::of(&self.path) || !self.path.starts_with('/') {
            return wrong("is about another worktree");
        }
        if self.entries.len() > MAX_SAVED {
            return wrong("has too many entries");
        }
        for pair in self.entries.windows(2) {
            if Path::new(&pair[0].path) >= Path::new(&pair[1].path) {
                return wrong("is not in order");
            }
        }
        for one in &self.entries {
            if !is_inside(&one.path) {
                return wrong(&format!(
                    "has a path that Fleet does not write: {}",
                    quoted(&one.path)
                ));
            }
            if one.has_file() == (one.disk_bytes.is_none())
                || !one.has_file() && one.committed.is_none()
            {
                return wrong(&format!("contradicts itself about {}", quoted(&one.path)));
            }
        }
        match clash(self.entries.iter().map(|one| &*one.path)) {
            Some((_, below)) => wrong(&format!("has a path in another one: {}", quoted(below))),
            None => Ok(()),
        }
    }
}

/// Only names, and never what Git itself keeps in a checkout.
fn is_inside(path: &str) -> bool {
    let parts: Vec<_> = Path::new(path).components().collect();
    let is_name = |part: &Component<'_>| matches!(part, Component::Normal(_));
    let is_git = |part: &Component<'_>| part.as_os_str().eq_ignore_ascii_case(".git");
    let plain: PathBuf = parts.iter().collect();
    !parts.is_empty()
        && parts.iter().all(is_name)
        && !is_git(&parts[0])
        && plain.as_os_str() == path
        && !path.contains('\0')
}

/// The first path that is in another one of these. They have to be sorted.
pub fn clash<'a>(paths: impl Iterator<Item = &'a str>) -> Option<(&'a str, &'a str)> {
    let mut known = BTreeSet::<&str>::new();
    for path in paths {
        let above = Path::new(path).ancestors().skip(1);
        for above in above.filter_map(Path::to_str) {
            if let Some(above) = known.get(above) {
                return Some((above, path));
            }
        }
        known.insert(path);
    }
    None
}

/// How Fleet finds a backup again. It is in the state folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupRecord {
    pub backup: RunId,
    /// The folder with everything in it.
    pub folder: String,
    /// The worktree that it came from.
    pub path: String,
    pub saved_at_ms: Millis,
}

impl Message for BackupRecord {
    const SCHEMA: &'static str = "fleet.backup-record";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        let entry = |path: &str, kind, committed| SavedEntry {
            path: path.into(),
            kind,
            is_folder: false,
            was_staged: false,
            disk_bytes: (kind != UnsavedKind::Deleted).then_some(1),
            committed,
        };
        let committed = || {
            Some(Committed {
                object: "1a".into(),
                form: Form::File,
                bytes: 1,
                digest: Digest::of(b"a"),
            })
        };
        Manifest {
            about: ABOUT.into(),
            backup: RunId::from_random([1; 16]),
            saved_at_ms: 1,
            worktree: CheckoutId::of("/home/example/side"),
            path: "/home/example/side".into(),
            branch: None,
            head: None,
            entries: vec![
                entry("a", UnsavedKind::Deleted, committed()),
                entry("a.b", UnsavedKind::New, None),
                entry("b/c", UnsavedKind::Changed, committed()),
            ],
        }
    }

    #[test]
    fn only_a_manifest_that_fleet_could_have_written_is_used() {
        let run = RunId::from_random([1; 16]);
        manifest().check(&run).unwrap();
        assert!(manifest().check(&RunId::from_random([2; 16])).is_err());
        type Change = fn(&mut Manifest);
        let changes: [Change; 14] = [
            |one| one.path = "/home/example/other".into(),
            |one| {
                one.path = "side".into();
                one.worktree = CheckoutId::of("side");
            },
            |one| one.entries[2].path = "/b/c".into(),
            |one| one.entries[2].path = "b/../../c".into(),
            |one| one.entries[2].path = "b//c".into(),
            |one| one.entries[2].path = "b/./c".into(),
            |one| one.entries[2].path = "b/c/".into(),
            |one| one.entries[2].path = "b\0".into(),
            |one| one.entries[0].path = ".GIT/config".into(),
            |one| one.entries[0].path = String::new(),
            |one| one.entries.swap(0, 1),
            |one| one.entries[1].path = "a/c".into(),
            |one| one.entries[0].committed = None,
            |one| one.entries[1].disk_bytes = None,
        ];
        for (at, change) in changes.iter().enumerate() {
            let mut one = manifest();
            change(&mut one);
            assert!(one.check(&run).is_err(), "{at}");
        }
    }
}
