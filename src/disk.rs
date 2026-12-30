//! Where the space on the disks of this computer goes. Reading a whole disk takes
//! long, so the last result is stored. `docs/disk.md` says what each number means.

pub mod clean;
mod entry;
mod find;
mod item;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod places;
mod volumes;
mod walk;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "macos")]
use macos as system;

use std::cmp::Reverse;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::contract::{MAX_MESSAGE_BYTES, Message, Room, Version, decode, encode};
use crate::error::{Error, ErrorCode};
use crate::look::{Here, Progress};
use crate::model::{ChangesSinceScan, Digest, Later, Millis, Problems, SinceScan, Source};
use crate::operate;
use crate::store::Store;

pub(crate) use entry::is_secret;
pub use find::{Category, WayBack};
pub use item::{Suggestion, Suggestions};
#[cfg(target_os = "linux")]
pub(crate) use system::{DELETES_ON, mount_of};
pub(crate) use system::{is_mount, open_exactly};
pub use volumes::Volume;
#[cfg(target_os = "linux")]
pub(crate) use volumes::{Mount, mounts, paths_of, places_of};

/// What to show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    /// Absolute paths of folders. Empty for the home folder.
    pub paths: Vec<String>,
    /// Reads the disk again. Without it this is what was stored.
    pub refresh: bool,
}

/// The answer to `fleet disk`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disk {
    pub now_ms: Millis,
    /// Always read at this moment.
    pub volumes: Source<Vec<Volume>>,
    /// The last scan of these folders. `None` if there never was one.
    pub scan: Option<Source<Scan>>,
}

impl Message for Disk {
    const SCHEMA: &'static str = "fleet.disk";
    /// 1.1: `since_scan` and `changes_since_scan`.
    const VERSION: Version = Version { major: 1, minor: 1 };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scan {
    pub took_ms: Millis,
    /// Everything together. No file and no folder counts twice.
    pub all: Total,
    /// Files of a cloud service that are not on this disk.
    pub cloud: Cloud,
    /// The folders where it began.
    pub roots: Vec<Branch>,
    pub largest_files: Vec<BigFile>,
    /// Where another file system begins. It did not look any further there.
    pub mount_points: Listed,
    /// Folders of which nobody knows what is in them.
    pub unread: Listed,
    /// What can be made or downloaded again. None is inside another one.
    pub suggestions: Suggestions,
    /// Only to know: nobody can say whether these can be missed.
    pub caches: Suggestions,
    /// How many snapshots there are of the disks that were scanned. Each can hold on
    /// to what is deleted. `None` if the system does not tell.
    pub snapshots: Option<u64>,
    /// What Fleet did after this scan. `None` in what is stored, and if an older Fleet
    /// answered, which does not look at that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_since_scan: Option<ChangesSinceScan>,
}

/// What is in a folder, with everything below it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Total {
    /// Everything that is not a folder.
    pub files: u64,
    pub folders: u64,
    /// The blocks that the files take on the disk.
    pub disk_bytes: u64,
    /// How long the files say they are.
    pub apparent_bytes: u64,
    /// The part of `disk_bytes` that a clone can hold too. `None` if the file system
    /// does not tell. What only a snapshot holds is not in it.
    pub shared_bytes: Option<u64>,
    /// Something in it could not be read, so there is more than this.
    pub is_at_least: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cloud {
    pub files: u64,
    /// Nobody looked in these, because that could download something.
    pub folders: u64,
    /// How long the files will be.
    pub apparent_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Branch {
    /// The name of the folder, and for a root the whole path.
    pub name: String,
    pub total: Total,
    /// The largest folders in it. The largest comes first.
    pub largest: Vec<Branch>,
    /// What is in no folder of `largest`. Together they are `total.disk_bytes`.
    pub rest_disk_bytes: u64,
    /// `None` if Fleet did nothing to it since then, see [`ChangesSinceScan`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_scan: Option<SinceScan>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BigFile {
    pub path: String,
    pub disk_bytes: u64,
    pub apparent_bytes: u64,
    pub changed_at_ms: Millis,
    /// `None` if Fleet did nothing to it since then, see [`ChangesSinceScan`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_scan: Option<SinceScan>,
}

/// The first of a list of paths, and how many there are more.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listed {
    pub paths: Vec<String>,
    pub others: u64,
}

impl Total {
    fn add(&mut self, more: &Self) {
        self.files += more.files;
        self.folders += more.folders;
        self.disk_bytes += more.disk_bytes;
        self.apparent_bytes += more.apparent_bytes;
        self.shared_bytes = self.shared_bytes.zip(more.shared_bytes).map(|(a, b)| a + b);
        self.is_at_least |= more.is_at_least;
    }

    /// Nothing, which shares nothing.
    const NONE: Self = Self {
        files: 0,
        folders: 0,
        disk_bytes: 0,
        apparent_bytes: 0,
        shared_bytes: Some(0),
        is_at_least: false,
    };
}

/// The most folders in `largest`, and the most levels of them below a root.
const MOST_FOLDERS: usize = 10;
const LEVELS: usize = 3;
const MOST_FILES: usize = 20;
const MOST_LISTED: usize = 20;
/// What moves these to a backup has to know all of them.
const MOST_SECRETS: usize = 1000;
const MOST_SUGGESTIONS: usize = 500;
const MOST_CACHES: usize = 50;
/// A folder with less than this part of everything is in the rest.
const SMALLEST_PART: u64 = 200;
/// The most paths in one question.
const MOST_PATHS: usize = 20;

/// The most that the tree of folders takes in a message.
const MOST_TREE_BYTES: usize = MAX_MESSAGE_BYTES / 4;

/// Keeps the largest ones, in an order that is the same every time.
fn keep_largest<T>(list: &mut Vec<T>, most: usize, by: impl Fn(&T) -> (u64, &str)) {
    list.sort_by(|a, b| {
        let ((a, a_name), (b, b_name)) = (by(a), by(b));
        (Reverse(a), a_name).cmp(&(Reverse(b), b_name))
    });
    list.truncate(most);
}

impl Branch {
    /// `folders` is what there is in it, or at least the largest of them.
    fn new(name: String, total: Total, mut folders: Vec<Self>) -> Self {
        keep_largest(&mut folders, MOST_FOLDERS, Self::key);
        let mut branch = Self {
            name,
            total,
            largest: folders,
            rest_disk_bytes: 0,
            since_scan: None,
        };
        branch.sum();
        branch
    }

    fn key(&self) -> (u64, &str) {
        (self.total.disk_bytes, &self.name)
    }

    fn sum(&mut self) {
        let shown: u64 = self.largest.iter().map(|one| one.total.disk_bytes).sum();
        self.rest_disk_bytes = self.total.disk_bytes.saturating_sub(shown);
    }

    /// Moves to the rest what is smaller than this or more levels down.
    fn cut(&mut self, smallest: u64, levels: usize) {
        let is_shown = |one: &Self| levels > 0 && one.total.disk_bytes >= smallest;
        self.largest.retain(is_shown);
        self.largest
            .iter_mut()
            .for_each(|one| one.cut(smallest, levels.saturating_sub(1)));
        self.sum();
    }
}

impl BigFile {
    fn key(&self) -> (u64, &str) {
        (self.disk_bytes, &self.path)
    }
}

impl Listed {
    fn fit(&mut self, room: &mut Room) -> Result<(), Error> {
        self.others += u64::from(room.fit(&mut self.paths)?);
        Ok(())
    }
}

impl Scan {
    /// Leaves out what says little, and then what does not fit. A path can have a
    /// thousand names in it.
    fn cut(&mut self, problems: &mut Problems) -> Result<(), Error> {
        let smallest = self.all.disk_bytes.div_ceil(SMALLEST_PART).max(1);
        for levels in (0..=LEVELS).rev() {
            self.roots
                .iter_mut()
                .for_each(|root| root.cut(smallest, levels));
            let bytes = serde_json::to_vec(&self.roots)
                .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
            if bytes.len() <= MOST_TREE_BYTES {
                break;
            }
        }
        let mut room = Room::default();
        let gone = room.fit(&mut self.roots)? + room.fit(&mut self.largest_files)?;
        if gone > 0 {
            let message = "some folders or files have too long a path to show";
            problems.add(Error::new(ErrorCode::MessageTooLarge, message));
        }
        self.mount_points.fit(&mut room)?;
        self.unread.fit(&mut room)?;
        self.suggestions.fit(&mut room)?;
        self.caches.fit(&mut room)
    }
}

/// Shows what is stored, or scans first and stores that. A scan that was stopped
/// by `tell` stores nothing.
pub fn read(
    ask: &Ask,
    here: &Here<'_>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Disk, Error> {
    let paths = checked(&ask.paths)?;
    let mut scan = match ask.refresh {
        true => Some(refresh(paths, here, tell)?),
        false => stored(&paths, here)?,
    };
    if let Some(source) = &mut scan {
        mark(here, source);
    }
    let volumes = volumes::read((here.clock)());
    Ok(Disk {
        now_ms: (here.clock)(),
        volumes,
        scan,
    })
}

/// Says what Fleet did to these folders after the scan, also if that was during it.
fn mark(here: &Here<'_>, source: &mut Source<Scan>) {
    fn branches(later: &Later, all: &mut [Branch], around: &Path, at: Millis) -> bool {
        let mut has_marks = false;
        for one in all {
            // The name of a root is its whole path, which replaces the one around it.
            let path = around.join(&one.name);
            one.since_scan = later.of(&path, at);
            // What is around something that changed has changed too.
            if one.since_scan.is_some() {
                branches(later, &mut one.largest, &path, at);
                has_marks = true;
            }
        }
        has_marks
    }
    let at = source.read_at_ms();
    let Some(scan) = source.data_mut() else {
        return;
    };
    let later = operate::since(here, (at, at));
    let mut has_marks = branches(&later, &mut scan.roots, Path::new(""), at);
    // Not each of these is in one of the folders that fitted.
    for one in &mut scan.largest_files {
        one.since_scan = later.of(Path::new(&one.path), at);
        has_marks |= one.since_scan.is_some();
    }
    for list in [&mut scan.suggestions, &mut scan.caches] {
        for one in &mut list.largest {
            one.since_scan = later.of(Path::new(&one.path), at);
            has_marks |= one.since_scan.is_some();
        }
    }
    scan.changes_since_scan = Some(later.sum(has_marks));
}

/// What there is in one folder, for a decision about it. Nothing of this is stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contents {
    pub total: Total,
    /// False if something in it could not be read, or is not on this disk.
    pub is_whole: bool,
    /// The last moment that a file or folder in it was changed, moved or renamed.
    pub newest_ms: Millis,
    /// Folders below it that are a repository or a checkout themselves.
    pub repositories: Listed,
    pub mount_points: Listed,
    /// Files that by their name hold passwords or a private key. Not those of a package
    /// in `node_modules`, which come from the internet.
    pub secrets: Listed,
}

/// The last moment that something happened to one file or folder.
pub(crate) fn active_at_ms(stat: &std::fs::Metadata) -> Millis {
    let changed = entry::millis(stat.mtime(), stat.mtime_nsec());
    changed.max(entry::millis(stat.ctime(), stat.ctime_nsec()))
}

/// Reads all names in one folder.
pub fn contents(
    path: &str,
    home: Option<&Path>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<(Contents, Problems), Error> {
    let start = places::start(&checked(&[path.to_owned()])?, home)?;
    let (scan, watched, problems) = walk::scan(&start, tell)?;
    let is_cloud = scan.cloud != Cloud::default();
    let contents = Contents {
        total: scan.all,
        is_whole: !scan.all.is_at_least && !is_cloud && problems.is_empty(),
        newest_ms: watched.newest_ms,
        repositories: watched.repositories,
        mount_points: scan.mount_points,
        secrets: watched.secrets,
    };
    Ok((contents, problems))
}

/// The same folders in another order or with a slash at the end are the same
/// question.
fn checked(paths: &[String]) -> Result<Vec<String>, Error> {
    let invalid = |message: String| Err(Error::new(ErrorCode::InvalidValue, message));
    if paths.len() > MOST_PATHS {
        return invalid(format!("at most {MOST_PATHS} paths in one question"));
    }
    let mut checked = Vec::new();
    for text in paths {
        let path = Path::new(text);
        let is_plain = |part| !matches!(part, Component::ParentDir);
        if !path.is_absolute() || !path.components().all(is_plain) || text.contains('\0') {
            return invalid(format!("{text:?} is not an absolute path without '..'"));
        }
        let path: std::path::PathBuf = path.components().collect();
        checked.push(path.to_string_lossy().into_owned());
    }
    checked.sort();
    checked.dedup();
    Ok(checked)
}

/// How a scan is stored.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    paths: Vec<String>,
    scan: Source<Scan>,
}

impl Message for Stored {
    const SCHEMA: &'static str = "fleet.disk-scan";
}

const HOME: &str = "disk/home.json";
/// How many results of other folders than the home folder are kept.
const MOST_KEPT: usize = 5;

fn file(paths: &[String]) -> String {
    match paths {
        [] => HOME.into(),
        paths => format!(
            "disk/{}.json",
            Digest::of(paths.join("\0").as_bytes()).hex()
        ),
    }
}

fn load(store: &Store, file: &str) -> Result<Option<Stored>, Error> {
    let Some(bytes) = store.read(file)? else {
        return Ok(None);
    };
    decode(&bytes).map(Some).map_err(|e| {
        let at = store.at(file);
        let advice = match e.code {
            ErrorCode::UnsupportedVersion => "a newer Fleet made it, so update this one",
            _ => "--refresh replaces it",
        };
        let message = format!("cannot use the stored {at}: {e}; {advice}");
        Error::new(e.code, message)
    })
}

/// Waits for no scan that is going on.
fn stored(paths: &[String], here: &Here<'_>) -> Result<Option<Source<Scan>>, Error> {
    let Some(store) = Store::open_existing(here.root)? else {
        return Ok(None);
    };
    match load(&store, &file(paths)) {
        Ok(stored) => Ok(stored.map(|stored| stored.scan)),
        Err(e) => Ok(Some(Source::failed((here.clock)(), e))),
    }
}

fn refresh(
    paths: Vec<String>,
    here: &Here<'_>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Source<Scan>, Error> {
    let start = places::start(&paths, here.home)?;
    let store = Store::open(here.root)?;
    // Two scans at once only make each other slow.
    let _lock = store.try_lock("disk").map_err(|e| match e.code {
        ErrorCode::Busy => Error::new(e.code, "another scan of this computer is going on"),
        _ => e,
    })?;
    let (at, began) = ((here.clock)(), Instant::now());
    let (mut scan, _, mut problems) = walk::scan(&start, tell)?;
    scan.took_ms = began.elapsed().as_millis() as Millis;
    scan.cut(&mut problems)?;
    let stored = Stored {
        scan: Source::new(at, scan, problems),
        paths,
    };
    let told = |code, message| Ok(stored.scan.clone().with(Error::new(code, message)));
    let before = load(&store, &file(&stored.paths)).err();
    if let Some(e) = &before
        && e.code == ErrorCode::UnsupportedVersion
    {
        return told(e.code, format!("this result was not stored: {e}"));
    }
    let kept = encode(&stored)
        .and_then(|bytes| store.replace(&file(&stored.paths), &bytes))
        .and_then(|()| forget_old(&store));
    match (kept, before) {
        (Ok(()), None) => Ok(stored.scan),
        (Ok(()), Some(e)) => {
            let message = format!("the earlier result was damaged, and this one replaced it: {e}");
            told(e.code, message)
        }
        // A full disk is a likely reason to ask, and then this fails.
        (Err(e), _) => told(
            e.code,
            format!("this result could not be stored as it should: {e}"),
        ),
    }
}

/// Removes the oldest results of other folders if there are too many. One that cannot
/// be read stays, because a newer Fleet can have made it.
fn forget_old(store: &Store) -> Result<(), Error> {
    let mut kept = Vec::new();
    for name in store.list("disk")? {
        let file = format!("disk/{name}");
        if file != HOME {
            let at = load(store, &file).ok().flatten();
            kept.extend(at.map(|stored| (stored.scan.read_at_ms(), file)));
        }
    }
    kept.sort();
    let old = kept.len().saturating_sub(MOST_KEPT);
    kept.iter()
        .take(old)
        .try_for_each(|(_, file)| store.remove(file))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn branch(name: &str, bytes: u64, folders: Vec<Branch>) -> Branch {
        let total = Total {
            disk_bytes: bytes,
            ..Total::NONE
        };
        Branch::new(name.into(), total, folders)
    }

    fn is_right(branch: &Branch) -> bool {
        let shown: u64 = branch.largest.iter().map(|one| one.total.disk_bytes).sum();
        shown + branch.rest_disk_bytes == branch.total.disk_bytes
            && branch.largest.iter().all(is_right)
    }

    #[test]
    fn the_largest_and_the_rest_are_everything() {
        let folders = |range: std::ops::Range<u64>| {
            range
                .map(|n| branch(&format!("{n:02}"), n, vec![branch("x", n / 2, vec![])]))
                .collect::<Vec<_>>()
        };
        let mut root = branch("/", 1000, folders(0..15));
        let names: Vec<_> = root.largest.iter().map(|one| one.name.clone()).collect();
        assert_eq!(names.len(), MOST_FOLDERS);
        assert_eq!((&*names[0], &*names[9]), ("14", "05"));
        assert!(is_right(&root));
        root.cut(7, LEVELS);
        assert_eq!(root.largest.len(), 8);
        assert_eq!(root.largest[0].largest.len(), 1);
        assert!(root.largest[7].largest.is_empty());
        assert!(is_right(&root));
        root.cut(7, 0);
        assert!(root.largest.is_empty() && root.rest_disk_bytes == 1000);
    }

    #[test]
    fn folders_of_the_same_size_keep_their_order() {
        let mut list = ["b", "c", "a"].map(|name| branch(name, 5, vec![])).to_vec();
        keep_largest(&mut list, 2, Branch::key);
        assert_eq!((&*list[0].name, &*list[1].name), ("a", "b"));
    }

    #[test]
    fn a_result_fits_in_a_message_whatever_the_names_are() {
        let name = "\u{1}".repeat(255);
        fn deep(name: &str, levels: usize) -> Branch {
            let below = |_| deep(name, levels - 1);
            let folders = match levels {
                0 => Vec::new(),
                _ => (0..MOST_FOLDERS).map(below).collect(),
            };
            branch(name, 10_u64.pow(levels as u32), folders)
        }
        let roots: Vec<_> = (0..3).map(|_| deep(&name, LEVELS)).collect();
        let mut scan = Scan {
            took_ms: 0,
            all: Total::NONE,
            cloud: Cloud::default(),
            roots,
            largest_files: Vec::new(),
            mount_points: Listed::default(),
            unread: Listed {
                paths: vec!["\u{1}/".repeat(20_000); MOST_LISTED],
                others: 3,
            },
            suggestions: Suggestions::default(),
            caches: Suggestions::default(),
            snapshots: None,
            changes_since_scan: None,
        };
        let mut problems = Problems::default();
        scan.cut(&mut problems).unwrap();
        assert!(problems.is_empty());
        let unread = &scan.unread;
        assert!(!unread.paths.is_empty() && unread.others > 3);
        assert_eq!(unread.paths.len() as u64 + unread.others, 23);
        assert!(scan.roots.iter().all(is_right));
        assert!(!scan.roots[0].largest.is_empty());
        let paths = Vec::new();
        let scan = Source::new(0, scan, problems);
        assert!(encode(&Stored { paths, scan }).is_ok());
    }

    #[test]
    fn the_same_folders_are_the_same_question() {
        let list = |paths: &[&str]| paths.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        let one = checked(&list(&["/b/", "/a/./c", "/b"])).unwrap();
        assert_eq!(one, ["/a/c", "/b"]);
        assert_eq!(file(&[]), HOME);
        assert_ne!(file(&list(&["/a", "/b"])), file(&list(&["/a/b"])));
        for wrong in ["a", "", "/a/../b", "/a\0b"] {
            let error = checked(&list(&[wrong])).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidValue, "{wrong:?}");
        }
        assert!(checked(&vec!["/a".to_owned(); MOST_PATHS + 1]).is_err());
    }
}
