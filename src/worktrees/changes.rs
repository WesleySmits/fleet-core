//! What is in one worktree that no commit has, for a person who asks.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

use super::look::{LIMIT, Made, at, is_in_made, local_files, quiet};
use super::{FILE, Worktrees};
use crate::contract::{Message, Room};
use crate::disk;
use crate::error::{Error, ErrorCode};
use crate::git::{Change, Git};
use crate::look::{Here, Progress, each};
use crate::model::worktree::Paths;
use crate::model::{CheckoutId, Millis, Problems, Source, Staged, Unsaved, UnsavedKind};
use crate::projects;
use crate::status::load;
use crate::store::Store;

/// The answer to `fleet worktrees changes`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeChanges {
    pub now_ms: Millis,
    pub worktree: CheckoutId,
    pub path: String,
    pub changes: Source<ChangeList>,
}

impl Message for WorktreeChanges {
    const SCHEMA: &'static str = "fleet.worktree-changes";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangeList {
    /// `None` if it is detached.
    pub branch: Option<String>,
    /// The commit that all of this is compared with.
    pub head: Option<String>,
    /// Sorted by path.
    pub changes: Vec<Unsaved>,
    /// How many did not fit in this list.
    pub left_out: u32,
    /// Of all of them together.
    pub disk_bytes: u64,
    /// Files and submodules of which Git does not say what changed. Nobody else does
    /// either, so they are not in `changes`.
    pub hidden: Paths,
}

/// Looks at this moment, and stores nothing.
pub fn answer(
    here: &Here<'_>,
    id: &CheckoutId,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<WorktreeChanges, Error> {
    let path = path_of(here.root, id)?;
    let read_at_ms = (here.clock)();
    let found = gather(Path::new(&path), here.home, tell);
    // Nobody waits any more, which says nothing about the worktree.
    tell(Progress::default())?;
    let mut problems = Problems::default();
    let list = problems.keep(found).map(|found| {
        found.problems.into_iter().for_each(|e| problems.add(e));
        let changes: Vec<_> = found.pieces.into_iter().map(|one| one.unsaved).collect();
        ChangeList {
            branch: found.branch,
            head: found.head,
            left_out: 0,
            disk_bytes: changes.iter().filter_map(|one| one.disk_bytes).sum(),
            hidden: found.hidden,
            changes,
        }
    });
    let list = match list {
        Some(mut list) => {
            list.left_out = Room::default().fit(&mut list.changes)?;
            if list.left_out > 0 {
                let message = format!("{} more do not fit in one answer", list.left_out);
                problems.add(Error::new(ErrorCode::MessageTooLarge, message));
            }
            Some(list)
        }
        None => None,
    };
    Ok(WorktreeChanges {
        now_ms: (here.clock)(),
        worktree: id.clone(),
        path,
        changes: Source::known(read_at_ms, list, problems),
    })
}

/// Where the worktree with this ID is, as far as somebody looked before.
pub fn path_of(root: &Path, id: &CheckoutId) -> Result<String, Error> {
    let store = Store::open_existing(root)?;
    let known = match &store {
        Some(store) => load::<Worktrees>(store, FILE)?,
        None => None,
    };
    let source = known.and_then(|known| known.worktrees);
    let list = source.as_ref().and_then(Source::data);
    let one = list.and_then(|list| list.worktrees.iter().find(|one| one.id == *id));
    one.map(|one| one.path.clone()).ok_or_else(|| {
        let message = format!(
            "there is no worktree {id} in the last list; 'fleet worktrees --refresh' makes a new \
             one"
        );
        Error::new(ErrorCode::InvalidValue, message)
    })
}

/// What tells whether a file is still the same one, and nobody wrote in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    file: (u64, u64),
    names: u64,
    bytes: u64,
    written: (i64, i64),
    touched: (i64, i64),
}

impl Stamp {
    pub fn of(stat: &std::fs::Metadata) -> Self {
        Self {
            file: (stat.dev(), stat.ino()),
            names: stat.nlink(),
            bytes: stat.size(),
            written: (stat.mtime(), stat.mtime_nsec()),
            touched: (stat.ctime(), stat.ctime_nsec()),
        }
    }
}

/// One thing that no commit has, with all that it takes to move it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub unsaved: Unsaved,
    pub change: Change,
    /// From after Git looked. `None` if there is nothing.
    pub stamp: Option<Stamp>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gathered {
    pub branch: Option<String>,
    pub head: Option<String>,
    /// Sorted by path. What is in a new folder is not in here itself.
    pub pieces: Vec<Piece>,
    /// Files and submodules of which Git does not say what changed.
    pub hidden: Paths,
    /// Why there can be more.
    pub problems: Vec<Error>,
}

/// Everything in this checkout that no commit has.
pub fn gather(
    folder: &Path,
    home: Option<&Path>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Gathered, Error> {
    let stop = Arc::new(AtomicBool::new(false));
    let git = Git::find(stop.clone())?;
    let ask = |git: &Git| {
        let git = git.within(LIMIT);
        let found = git.changes(folder)?;
        let (mut hidden, submodules) = quiet(&git, folder)?;
        hidden.join(submodules);
        Ok::<_, Error>((found, hidden))
    };
    // Git can take a while, and somebody can stop waiting for it.
    let asked = each(&stop, &[git], ask, |_| tell(Progress::default()))?;
    let (found, hidden) = asked.into_iter().next().unwrap_or_else(|| {
        let message = "Git was not asked";
        Err(Error::new(ErrorCode::Internal, message))
    })?;
    let mut problems = Vec::new();
    let mut paths = found.paths;
    let mut ignored = BTreeMap::new();
    let mut made = Made::new();
    for path in local_files(folder, &found.ignored, &mut made)? {
        ignored.insert(path.components().collect::<PathBuf>(), Change::default());
    }
    if !made.is_empty() {
        for path in secrets(folder, home, &made, &mut problems, tell)? {
            ignored.insert(path, Change::default());
        }
    }
    // Git can stop following a file that a rule ignores. Then it is in both.
    ignored.retain(|path, _| !paths.contains_key(path));
    let is_ignored = |path: &Path| ignored.contains_key(path);
    paths.extend(ignored.clone());

    let (mut pieces, mut unnamed) = (Vec::<Piece>::new(), 0);
    for (path, change) in paths {
        let is_unknown = change.committed.is_none() && change.staged.is_none();
        let around = pieces
            .last()
            .filter(|_| is_unknown && !change.is_conflicted);
        let is_inside = |one: &Piece| one.unsaved.is_folder && path.starts_with(&one.unsaved.path);
        if around.is_some_and(is_inside) {
            continue;
        }
        match piece(folder, &path, change, is_ignored(&path), home, tell)? {
            Some(Ok(piece)) => pieces.push(piece),
            Some(Err(())) => unnamed += 1,
            // It went away since Git looked.
            None => {}
        }
    }
    if unnamed > 0 {
        let message = format!("{unnamed} changes have a name that is not UTF-8");
        problems.push(Error::new(ErrorCode::InvalidValue, message));
    }
    Ok(Gathered {
        branch: found.branch,
        head: found.head,
        pieces,
        hidden,
        problems,
    })
}

/// Files with a password or key in a folder that can be made again.
fn secrets(
    folder: &Path,
    home: Option<&Path>,
    made: &Made,
    problems: &mut Vec<Error>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Vec<PathBuf>, Error> {
    let (contents, _) = disk::contents(&projects::text(folder)?, home, tell)?;
    if contents.secrets.others > 0 {
        let message =
            "there are too many files with the name of a password or key to know them all";
        problems.push(Error::new(ErrorCode::MessageTooLarge, message));
    }
    let all = contents.secrets.paths.iter();
    let inside = all.filter_map(|path| Path::new(path).strip_prefix(folder).ok());
    let inside = inside.filter(|path| is_in_made(folder, path, made));
    Ok(inside.map(Path::to_owned).collect())
}

type Named = Result<Piece, ()>;

/// `None` if there is nothing to tell, and an error inside for a name that is no text.
fn piece(
    folder: &Path,
    path: &Path,
    change: Change,
    is_ignored: bool,
    home: Option<&Path>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Option<Named>, Error> {
    let whole = folder.join(path);
    let there = at(&whole)?.filter(|_| !change.is_gone);
    let is_known = change.committed.is_some() || change.staged.is_some();
    if there.is_none() && !is_known && !change.is_conflicted {
        return Ok(None);
    }
    let Some(name) = path.to_str() else {
        return Ok(Some(Err(())));
    };
    let is_folder = there.as_ref().is_some_and(|stat| stat.is_dir());
    let disk_bytes = match &there {
        Some(_) if is_folder => {
            let (contents, _) = disk::contents(&projects::text(&whole)?, home, tell)?;
            Some(contents.total.disk_bytes)
        }
        there => there.as_ref().map(|stat| stat.blocks() * 512),
    };
    let kind = match (change.committed.is_some(), there.is_some()) {
        _ if change.is_conflicted => UnsavedKind::Conflicted,
        (true, true) => UnsavedKind::Changed,
        (true, false) => UnsavedKind::Deleted,
        (false, _) if is_ignored => UnsavedKind::Ignored,
        (false, _) => UnsavedKind::New,
    };
    // Without a version in the index there is nothing that only the index has.
    let staged = match (
        change.is_staged,
        change.is_changed && change.staged.is_some(),
    ) {
        (false, _) => Staged::No,
        (true, false) => Staged::Yes,
        (true, true) => Staged::Other,
    };
    Ok(Some(Ok(Piece {
        unsaved: Unsaved {
            path: name.into(),
            kind,
            is_folder,
            staged,
            disk_bytes,
        },
        change,
        stamp: there.as_ref().map(Stamp::of),
    })))
}
