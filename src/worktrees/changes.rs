//! What is in one worktree that no commit has. The same look serves a person who
//! asks, and [`save`](super::save), which moves all of it to a backup.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::ops::Bound;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirEntryExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rustix::fs::Stat;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::look::{LIMIT, Made, at, cannot_read, is_in_made, local_files, quiet};
use super::made::Rules;
use super::{FILE, Worktrees};
use crate::contract::{Message, Room};
use crate::disk;
use crate::error::{Error, ErrorCode, quoted};
use crate::git::{Change, Git};
use crate::look::{Here, Progress, each};
use crate::model::worktree::Paths;
use crate::model::{
    CheckoutId, Digest, Millis, Problems, Source, Staged, Unsaved, UnsavedKind, is_inside,
};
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

    /// The same number belongs to the same file.
    pub fn file(&self) -> (u64, u64) {
        self.file
    }

    pub fn has_other_names(&self) -> bool {
        self.names > 1
    }

    /// A new name alone can change the rest.
    pub fn has_same_contents(&self, other: &Self) -> bool {
        (self.file, self.bytes, self.written) == (other.file, other.bytes, other.written)
    }
}

/// The types differ from one system to the other.
#[allow(clippy::unnecessary_cast)]
impl From<Stat> for Stamp {
    fn from(stat: Stat) -> Self {
        Self {
            file: (stat.st_dev as u64, stat.st_ino as u64),
            names: stat.st_nlink as u64,
            bytes: stat.st_size as u64,
            written: (stat.st_mtime as i64, stat.st_mtime_nsec as i64),
            touched: (stat.st_ctime as i64, stat.st_ctime_nsec as i64),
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
    let rules = Rules::read(home)?;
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
    for path in local_files(folder, &found.ignored, &rules, &mut made)? {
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

    let replaced = replaced(folder, &paths, &mut problems)?;
    let (mut pieces, mut unnamed) = (Vec::<Piece>::new(), 0);
    for (path, mut change) in paths {
        let is_from_git = change.committed.is_some() || change.staged.is_some();
        if is_from_git && path.to_str().is_some_and(|path| !is_inside(path)) {
            let message = format!(
                "the commit or the index has {}, a name that Git itself never gives a file",
                quoted(&path.to_string_lossy())
            );
            problems.push(Error::new(ErrorCode::UnsafePath, message));
            continue;
        }
        if replaced.contains(&path) {
            (change.is_gone, change.is_changed) = (false, true);
        }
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

/// The files that are gone for Git, while something else has their place now.
fn replaced(
    folder: &Path,
    paths: &BTreeMap<PathBuf, Change>,
    problems: &mut Vec<Error>,
) -> Result<BTreeSet<PathBuf>, Error> {
    // Git only says that the file is gone, and nothing about what came for it. Unless the
    // index has something in there: then Git looks at each file in it.
    let is_known = |change: &Change| change.is_staged || change.staged.is_some();
    let has_known_below = |path: &Path| {
        let after = (Bound::Excluded(path), Bound::Unbounded);
        let below = paths.range::<Path, _>(after);
        let mut below = below.take_while(|(one, _)| one.starts_with(path));
        below.any(|(_, change)| is_known(change))
    };
    let mut replaced = BTreeSet::new();
    for (path, _) in paths.iter().filter(|(_, change)| change.is_gone) {
        let is_name = path.to_str().is_some_and(is_inside);
        // What is in a new folder is told with that.
        let mut above = path.ancestors().skip(1);
        let is_told = above.any(|above| paths.get(above).is_some_and(|change| change.is_new));
        if !is_name || is_told || has_known_below(path) {
            continue;
        }
        match in_its_place(folder, path)? {
            InPlace::Nothing => {}
            InPlace::Same => drop(replaced.insert(path.clone())),
            InPlace::Other(real) => {
                let mut around = real.ancestors().skip(1);
                let is_new = |one: &Change| one.is_new;
                if paths.contains_key(&real) || around.any(|one| paths.get(one).is_some_and(is_new))
                {
                    continue;
                }
                let message = format!(
                    "{} is gone, but {} came in its place, which is the same name for this disk. \
                     Git says nothing about that one",
                    quoted(&path.to_string_lossy()),
                    quoted(&real.to_string_lossy())
                );
                problems.push(Error::new(ErrorCode::NameConflict, message));
            }
        }
    }
    Ok(replaced)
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

/// What is in the place of a file that Git calls gone.
pub enum InPlace {
    /// Also if the way there is a link: that leads to somewhere else.
    Nothing,
    /// Something with exactly this name, such as a folder.
    Same,
    /// On most disks of a Mac `Side` answers to `side`, and one spelling of an accent to
    /// the other. This is the path as the disk has it.
    Other(PathBuf),
}

pub fn in_its_place(folder: &Path, path: &Path) -> Result<InPlace, Error> {
    let whole = folder.join(path);
    let Some(there) = at(&whole)? else {
        return Ok(InPlace::Nothing);
    };
    let (Some(above), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(InPlace::Nothing);
    };
    for one in above.ancestors().filter(|one| !one.as_os_str().is_empty()) {
        if at(&folder.join(one))?.is_none_or(|stat| !stat.is_dir()) {
            return Ok(InPlace::Nothing);
        }
    }
    let wrong = |e: std::io::Error| cannot_read(&whole, &e);
    // Only the disk knows how it writes a name.
    let root = folder.canonicalize().map_err(wrong)?;
    let real = root.join(above).canonicalize().map_err(wrong)?;
    let Ok(inside) = real.strip_prefix(&root) else {
        return Ok(InPlace::Nothing);
    };
    let mut other = None;
    for entry in fs::read_dir(&real).map_err(wrong)? {
        let entry = entry.map_err(wrong)?;
        if entry.file_name() == name {
            return Ok(match inside == above {
                true => InPlace::Same,
                false => InPlace::Other(inside.join(name)),
            });
        }
        if entry.ino() == there.ino() {
            other = Some(inside.join(entry.file_name()));
        }
    }
    Ok(other.map_or(InPlace::Nothing, InPlace::Other))
}

/// Of everything below a folder, and when it changed. Git calls a new folder one change, and its
/// own stamp stays the same if a file deeper in it changes. What cannot be read counts as that.
pub fn below(
    folder: &Path,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Digest, Error> {
    let mut hash = Sha256::new();
    let mut add = |path: &Path, what: String| {
        let path = path.as_os_str().as_bytes();
        for part in [path, what.as_bytes()] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
    };
    let (mut left, mut items) = (vec![folder.to_owned()], 0);
    while let Some(next) = left.pop() {
        tell(Progress {
            items,
            ..Progress::default()
        })?;
        let read = fs::read_dir(&next).and_then(Iterator::collect::<Result<Vec<_>, _>>);
        let mut entries = match read {
            Ok(entries) => entries,
            Err(e) => {
                add(&next, format!("{:?}", e.kind()));
                continue;
            }
        };
        // A disk can give them in another order each time.
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries {
            let path = entry.path();
            items += 1;
            match entry.metadata() {
                Ok(stat) => {
                    add(&path, format!("{:?}", Stamp::of(&stat)));
                    if stat.is_dir() {
                        left.push(path);
                    }
                }
                Err(e) => add(&path, format!("{:?}", e.kind())),
            }
        }
    }
    Ok(Digest::finish(hash))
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
    if there.is_none() && !is_known && !change.is_conflicted && !change.is_gone {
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
    let is_announced = change.committed.is_none() && change.staged.is_none();
    let is_other = match is_announced {
        true => change.is_gone,
        false => change.is_changed && change.staged.is_some(),
    };
    let staged = match (change.is_staged, is_other) {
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

/// How a message names a path.
pub fn shown(folder: &Path, path: &str) -> String {
    quoted(&folder.join(path).to_string_lossy())
}
