//! Finds the backups that [`save`](super::save) made, and what is still in them.

use std::io::ErrorKind;
use std::path::Path;

use rustix::fs::{FileType, readlinkat};
use rustix::io::{Errno, retry_on_intr};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::tree::{Tree, failed};
use crate::contract::{self, Message, Room};
use crate::error::{Error, ErrorCode};
use crate::git;
use crate::look::Here;
use crate::model::{BackupRecord, Committed, Digest, Form, Manifest, Millis, RunId, SavedEntry};
use crate::status::load;
use crate::store::Store;

/// In the folder that all checkouts of a repository share. Git leaves it alone there,
/// and it stays when a worktree is removed.
pub const FOLDER: &str = "fleet-saved";
pub const MANIFEST: &str = "manifest.json";
/// What was in the worktree.
pub const FILES: &str = "files";
/// The versions of the commit that are not in the worktree.
pub const COMMITTED: &str = "committed";
/// More versions of the commit, if the worktree had one again before a restore. Nothing
/// needs them, but Fleet deletes nothing.
pub const TWICE: &str = "twice";

const RECORDS: &str = "backups";

/// The answer to `fleet worktrees saved`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backups {
    pub now_ms: Millis,
    /// The newest first.
    pub backups: Vec<BackupSeen>,
    pub left_out: u32,
}

impl Message for Backups {
    const SCHEMA: &'static str = "fleet.backups";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupSeen {
    pub backup: RunId,
    /// This and the next two are `None` if Fleet cannot read what it wrote down about it.
    pub saved_at_ms: Option<Millis>,
    /// Where it is.
    pub folder: Option<String>,
    /// The worktree that it came from. That can be gone.
    pub path: Option<String>,
    /// `None` if it could not be read, and `problem` says why.
    pub contents: Option<BackupContents>,
    pub problem: Option<Error>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupContents {
    pub branch: Option<String>,
    pub head: Option<String>,
    /// How many changes it was made for.
    pub changes: u32,
    /// How many of them it has now, and `restore` can put back.
    pub left: u32,
    /// What those took when they were saved.
    pub left_bytes: u64,
}

pub fn answer(here: &Here<'_>) -> Result<Backups, Error> {
    let mut backups = Vec::new();
    if let Some(store) = Store::open_existing(here.root)? {
        for name in store.list(RECORDS)? {
            let Some(Ok(run)) = name.strip_suffix(".json").map(str::parse::<RunId>) else {
                continue;
            };
            // One that is damaged hides no other.
            match find(&store, &run) {
                Ok(record) => backups.extend(record.map(seen)),
                Err(e) => backups.push(BackupSeen {
                    backup: run,
                    saved_at_ms: None,
                    folder: None,
                    path: None,
                    contents: None,
                    problem: Some(e),
                }),
            }
        }
    }
    backups.sort_by(|a, b| (b.saved_at_ms, &b.backup).cmp(&(a.saved_at_ms, &a.backup)));
    let left_out = Room::default().fit(&mut backups)?;
    Ok(Backups {
        now_ms: (here.clock)(),
        backups,
        left_out,
    })
}

fn seen(record: BackupRecord) -> BackupSeen {
    let contents = Backup::of(&record).and_then(|backup| backup.contents());
    let (contents, problem) = match contents {
        Ok(contents) => (Some(contents), None),
        Err(e) => (None, Some(e)),
    };
    BackupSeen {
        backup: record.backup,
        saved_at_ms: Some(record.saved_at_ms),
        folder: Some(record.folder),
        path: Some(record.path),
        contents,
        problem,
    }
}

pub(super) fn record_path(run: &RunId) -> String {
    format!("{RECORDS}/{run}.json")
}

/// `None` if Fleet made no backup with this ID here.
pub fn find(store: &Store, run: &RunId) -> Result<Option<BackupRecord>, Error> {
    let record = load::<BackupRecord>(store, &record_path(run)).and_then(|record| match record {
        Some(record) if record.backup != *run => {
            let message = format!("{} is about another backup", store.at(&record_path(run)));
            Err(Error::new(ErrorCode::ContentMismatch, message))
        }
        record => Ok(record.map(located)),
    });
    record.map_err(|e| {
        let message = format!("{e}. The backup itself {}", is_in(run));
        Error::new(e.code, message)
    })
}

/// Where somebody can look without Fleet.
fn is_in(run: &RunId) -> String {
    format!("is in '{FOLDER}/{run}' in the Git folder of its project")
}

/// The backup moves with the project. Then the worktree knows where that is.
fn located(mut record: BackupRecord) -> BackupRecord {
    let is_there = |path: &Path| path.symlink_metadata().is_ok();
    if !is_there(Path::new(&record.folder))
        && let Ok(dirs) = git::dirs(Path::new(&record.path))
    {
        let folder = dirs.shared.join(FOLDER).join(record.backup.as_str());
        if let Some(folder) = folder.to_str().filter(|_| is_there(&folder)) {
            record.folder = folder.into();
        }
    }
    record
}

type SeenVersion = (Form, u64, Digest);

/// What a file or link is, in the words of a manifest. `None` if there is nothing, or a
/// folder or something else that Git does not keep.
pub(super) fn version(tree: &Tree, path: &str) -> Result<Option<SeenVersion>, Errno> {
    let Some(stat) = tree.stat(path)? else {
        return Ok(None);
    };
    Ok(match FileType::from_raw_mode(stat.st_mode) {
        FileType::Symlink => {
            let spot = tree.spot(path)?;
            let leads_to = readlinkat(&spot.folder, spot.name, Vec::new())?.into_bytes();
            let bytes = leads_to.len() as u64;
            Some((Form::Link, bytes, Digest::of(&leads_to)))
        }
        FileType::RegularFile => {
            let form = match stat.st_mode & 0o100 {
                0 => Form::File,
                _ => Form::Program,
            };
            let mut file = tree.read(path)?;
            let (mut hash, mut bytes) = (Sha256::new(), 0);
            let mut part = vec![0; 64 * 1024];
            loop {
                let count = retry_on_intr(|| rustix::io::read(&mut file, &mut part[..]))?;
                if count == 0 {
                    break;
                }
                hash.update(&part[..count]);
                bytes += count as u64;
            }
            Some((form, bytes, Digest::finish(hash)))
        }
        _ => None,
    })
}

/// Whether this is the version of the commit, exactly as it came from Git.
pub(super) fn is_committed(tree: &Tree, path: &str, one: &Committed) -> Result<bool, Errno> {
    let seen = version(tree, path)?;
    Ok(seen.is_some_and(|(form, bytes, digest)| {
        (form, bytes, &digest) == (one.form, one.bytes, &one.digest)
    }))
}

/// One backup that is open.
pub struct Backup {
    pub manifest: Manifest,
    pub own: Tree,
    pub files: Tree,
    pub committed: Tree,
}

impl Backup {
    pub fn of(record: &BackupRecord) -> Result<Self, Error> {
        let folder = Path::new(&record.folder);
        let is_gone = folder
            .symlink_metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound);
        Self::open(folder, &record.backup, &record.path).map_err(|e| match is_gone {
            true => {
                let message = format!(
                    "{e}. If somebody moved the project instead, the backup {}. After 'git worktree \
                     repair' in the project Fleet finds it again",
                    is_in(&record.backup)
                );
                Error::new(e.code, message)
            }
            false => e,
        })
    }

    /// `from` is the path of the worktree that it has to be of.
    pub fn open(path: &Path, run: &RunId, from: &str) -> Result<Self, Error> {
        let folder = Tree::open(path)?;
        let file = folder.read(MANIFEST);
        let file = file.map_err(|e| failed(&folder.at(MANIFEST), e))?;
        let manifest: Manifest = contract::read(file)
            .map_err(|e| Error::new(e.code, format!("{}: {e}", folder.at(MANIFEST).display())))?;
        manifest.check(run)?;
        if manifest.path != from {
            let message = format!("{} is about another worktree", path.display());
            return Err(Error::new(ErrorCode::ContentMismatch, message));
        }
        Ok(Self {
            manifest,
            files: Tree::open(&path.join(FILES))?,
            committed: Tree::open(&path.join(COMMITTED))?,
            own: folder,
        })
    }

    /// Whether this change is in the backup, and not in the worktree. For a file that was
    /// deleted this is so while the version of the commit is out of the backup.
    pub fn has(&self, entry: &SavedEntry) -> Result<bool, Error> {
        let (tree, is_there) = match entry.has_file() {
            true => (&self.files, true),
            false => (&self.committed, false),
        };
        let stat = tree.stat(&entry.path);
        let stat = stat.map_err(|e: Errno| failed(&tree.at(&entry.path), e))?;
        Ok(stat.is_some() == is_there)
    }

    fn contents(&self) -> Result<BackupContents, Error> {
        let (mut left, mut left_bytes) = (0, 0);
        for entry in &self.manifest.entries {
            if self.has(entry)? {
                left += 1;
                left_bytes += entry.disk_bytes.unwrap_or(0);
            }
        }
        Ok(BackupContents {
            branch: self.manifest.branch.clone(),
            head: self.manifest.head.clone(),
            changes: self.manifest.entries.len() as u32,
            left,
            left_bytes,
        })
    }
}
