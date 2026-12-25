//! Finds out everything about a folder before any of it goes. One doubt is enough to
//! leave all of it.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::env::var_os;
use std::ffi::{CString, OsStr};
use std::io::ErrorKind;
use std::mem::take;
use std::ops::ControlFlow;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{AtFlags, CWD, FlockOperation, Mode, OFlags, flock, fstat, openat, statat};
use rustix::io::Errno;
use sha2::{Digest as _, Sha256};

use super::super::entry::{Entry, Kind, Nanos, device};
use super::super::find::{Category, Lasting, Sight, find};
use super::super::item::{self, Item, LinkRoom};
use super::super::volumes::Disk;
use super::super::walk::{allow_open_folders, seals};
use super::{Places, git, refuse, system};
use crate::config::Location;
use crate::error::{Error, ErrorCode, quoted};
use crate::look::Progress;
use crate::measure::clock;
use crate::model::{Digest, FolderTask, Millis};
use crate::operate::Ask;

/// What changed less than this ago is probably in use.
const QUIET_MS: Millis = 10 * 60_000;
/// With more than this in it, the memory for it is no longer small.
const MOST: usize = 2_000_000;
/// macOS cannot tell the path of an open folder that is longer than 1024 bytes.
const LONGEST: usize = 1000;
/// Cargo has one of these locked while it builds.
const CARGO_LOCKS: [&[u8]; 3] = [
    b".cargo-lock",
    b".cargo-build-lock",
    b".cargo-artifact-lock",
];

/// What is in a folder, for whoever judges whether it can go.
pub struct Contents {
    pub volume: String,
    pub device: u64,
    pub inode: u64,
    pub files: u64,
    pub folders: u64,
    pub disk_bytes: u64,
    pub at_least_freed_bytes: Option<u64>,
    pub snapshots: Option<u64>,
    pub changed_at_ms: Millis,
    pub contents: Digest,
}

/// A folder that can go, held open since everything about it was found out.
pub struct Held {
    /// The folder that it is in.
    pub above: OwnedFd,
    pub folder: OwnedFd,
    pub path: PathBuf,
    pub device: u64,
    pub stamps: Stamps,
    /// By these it is known. Without them the same command could not go on with what is
    /// left of it.
    pub signs: BTreeSet<PathBuf>,
    /// Nobody else can build in it as long as these are open.
    _locks: Vec<OwnedFd>,
}

impl Held {
    pub fn name(&self) -> &OsStr {
        self.path.file_name().unwrap_or_default()
    }

    pub fn is_sign(&self, path: &Path) -> bool {
        let below = path.strip_prefix(&self.path);
        below.is_ok_and(|below| self.signs.contains(below))
    }

    /// An error if the path does not lead to this folder any more, or if something changed
    /// about its disk since it was opened.
    pub fn is_in_place(&self) -> Result<(), Error> {
        let is_same = || {
            let (disk, there) = system::look_at(self.above.as_fd(), self.name())?;
            let here = fstat(&self.folder)?;
            let is_there = (disk, there.inode) == (device(&here), here.st_ino);
            Ok::<_, Errno>(
                is_there && !there.is_mount && system::path_of(self.folder.as_fd())? == self.path,
            )
        };
        if !is_same().unwrap_or(false) {
            return refuse(ErrorCode::OutdatedPlan, "it was moved or replaced just now");
        }
        disk(self.folder.as_fd(), &self.path).map(|_| ())
    }
}

/// What tells whether something is still as it was, by the number of each file and
/// folder. Of a folder only that counts and when it was made, because emptying it changes
/// the rest.
#[derive(Default)]
pub struct Stamps(Vec<(u64, Stamp)>);

/// When it was made and, for all but a folder, when it changed. They stay apart, because
/// ext4 gives an old number to a new file, and nobody can set when that was made.
type Stamp = (Nanos, Nanos);

/// Nobody can set the time that anything of a file changed. But that also changes if
/// another name of it goes, so for a file with more names it is the time that somebody
/// wrote in it. The last bit says which of the two it is.
fn stamp(entry: &Entry<'_>, has_more_names: bool) -> Stamp {
    let changed = match entry.kind {
        Kind::Folder => 0,
        _ if has_more_names => (entry.written << 1) | 1,
        _ => entry.touched << 1,
    };
    (entry.born, changed)
}

impl Stamps {
    pub fn is_same(&self, now: &Entry<'_>) -> bool {
        let at = self.0.binary_search_by_key(&now.inode, |(inode, _)| *inode);
        at.is_ok_and(|at| {
            let known = self.0[at].1;
            known == stamp(now, known.1 & 1 == 1)
        })
    }

    fn digest(&self, folders: &[(u64, Nanos)]) -> Digest {
        let mut hash = Sha256::new();
        for (inode, (born, changed)) in &self.0 {
            hash.update(inode.to_be_bytes());
            hash.update(born.to_be_bytes());
            hash.update(changed.to_be_bytes());
        }
        for (inode, moment) in folders {
            hash.update(inode.to_be_bytes());
            hash.update(moment.to_be_bytes());
        }
        Digest::finish(hash)
    }
}

/// With the path last, because a long message loses its end.
fn wrong<T>(code: ErrorCode, message: &str, path: &Path) -> Result<T, Error> {
    refuse(
        code,
        format!("{message}: {}", quoted(&path.to_string_lossy())),
    )
}

fn unopened<T>(e: Errno, path: &Path) -> Result<T, Error> {
    let (code, message) = match e {
        Errno::NOENT => (ErrorCode::MissingFile, "it is not there".into()),
        Errno::LOOP | Errno::NOTDIR => (
            ErrorCode::UnsafePath,
            "a link or something else came in the place of a folder".into(),
        ),
        Errno::XDEV => (ErrorCode::NotPermitted, "something is mounted there".into()),
        Errno::ACCESS | Errno::PERM => (ErrorCode::Unreadable, "Fleet may not read it".into()),
        e => (ErrorCode::Unreadable, format!("it cannot be opened ({e})")),
    };
    wrong(code, &message, path)
}

/// The whole path of the folder that somebody named, without a link in it.
pub fn real(asked: &str) -> Result<PathBuf, Error> {
    let named = Path::new(asked);
    if asked.contains('\u{fffd}') {
        let message = "a part of this path cannot be written as text, so nobody can tell which \
                       folder it is. Fleet cannot delete it";
        return refuse(ErrorCode::InvalidValue, message);
    }
    let is_up = named.components().any(|part| part == Component::ParentDir);
    if !named.is_absolute() || is_up || asked.contains('\0') {
        let message = "this has to be a whole path from '/', without '..'";
        return refuse(ErrorCode::InvalidValue, message);
    }
    let (Some(above), Some(name)) = (named.parent(), named.file_name()) else {
        return refuse(ErrorCode::NotPermitted, "this is the whole computer");
    };
    let failed = |e: std::io::Error| match e.kind() {
        ErrorKind::NotFound => Error::new(ErrorCode::MissingFile, "it is not there"),
        _ => Error::new(ErrorCode::Unreadable, format!("cannot look at it: {e}")),
    };
    let above = above.canonicalize().map_err(failed)?;
    let there = above.join(name).symlink_metadata().map_err(failed)?;
    if there.is_symlink() {
        let message = "it is a link; name the folder that it leads to";
        return refuse(ErrorCode::UnsafePath, message);
    }
    if !there.is_dir() {
        return refuse(ErrorCode::InvalidValue, "it is no folder");
    }
    // As the disk has it. Somebody can have typed other capitals.
    let opened =
        system::open_exactly(&above).and_then(|above| system::open_in(above.as_fd(), name));
    let path = opened.and_then(|folder| system::path_of(folder.as_fd()));
    let path = path.or_else(|e| unopened(e, named))?;
    match path.to_str() {
        Some(text) if !text.contains('\u{fffd}') => Ok(path),
        _ => refuse(
            ErrorCode::InvalidValue,
            "its real path cannot be written as text, so Fleet cannot delete it",
        ),
    }
}

/// Everything about the folder at this path. It has no link in it.
pub fn look(
    places: Places<'_>,
    asked: &str,
    path: &Path,
    tell: &mut Ask<'_>,
) -> Result<(FolderTask, Held), Error> {
    allow_open_folders();
    system::stay_local();
    let opened = open(path)?;
    let disk = disk(opened.folder.as_fd(), &opened.path)?;
    is_nobodys_home(places, &opened)?;
    let (category, signs) = self::category(places, path, &opened.folder)?;
    let (found, held) = read(opened, disk, Some(category), signs, tell)?;
    // This takes longest, so it comes last.
    git::is_free(path, (found.device, found.inode), tell)?;
    let task = FolderTask {
        asked: asked.into(),
        path: path.to_string_lossy().into_owned(),
        category,
        way_back: category.way_back(),
        volume: found.volume,
        device: found.device,
        inode: found.inode,
        files: found.files,
        folders: found.folders,
        disk_bytes: found.disk_bytes,
        at_least_freed_bytes: found.at_least_freed_bytes,
        snapshots: found.snapshots,
        changed_at_ms: found.changed_at_ms,
        contents: found.contents,
    };
    held.is_in_place()?;
    // All of that can take a while, and what is next to it was not in it.
    match self::category(places, &held.path, &held.folder)? {
        (now, _) if now == category => Ok((task, held)),
        _ => refuse(ErrorCode::OutdatedPlan, "it became another kind of folder"),
    }
}

/// Takes hold of a folder of which somebody else judges whether it can go. It only
/// refuses what Fleet cannot delete safely. `last` is what goes last in it.
pub fn hold(
    places: Places<'_>,
    path: &Path,
    last: &str,
    tell: &mut Ask<'_>,
) -> Result<(Contents, Held), Error> {
    allow_open_folders();
    system::stay_local();
    let opened = open(path)?;
    let disk = disk(opened.folder.as_fd(), &opened.path)?;
    is_nobodys_home(places, &opened)?;
    let (found, held) = read(opened, disk, None, BTreeSet::from([last.into()]), tell)?;
    held.is_in_place()?;
    Ok((found, held))
}

/// Reads all of it. Without a category somebody else judges what is in it.
fn read(
    opened: Opened,
    disk: Disk,
    category: Option<Category>,
    signs: BTreeSet<PathBuf>,
    tell: &mut Ask<'_>,
) -> Result<(Contents, Held), Error> {
    let identity = (opened.device, opened.inode);
    let mut all = Inventory {
        device: opened.device,
        owner: rustix::process::geteuid().as_raw(),
        now: clock(),
        category,
        item: Item::new(category.unwrap_or(Category::OtherCache), identity),
        room: LinkRoom::default(),
        stamps: Vec::new(),
        touched: Vec::new(),
        locks: Vec::new(),
        seen: Progress::default(),
        tell,
    };
    all.everything(&opened)?;
    let (stamps, locks) = (Stamps(take(&mut all.stamps)), take(&mut all.locks));
    let found = all.item.result(String::new(), &all.room);
    let contents = Contents {
        snapshots: system::snapshots_on(&disk),
        volume: disk.id,
        device: opened.device,
        inode: opened.inode,
        files: found.total.files,
        folders: found.total.folders,
        disk_bytes: found.total.disk_bytes,
        at_least_freed_bytes: found.at_least_freed_bytes,
        changed_at_ms: found.changed_at_ms,
        contents: stamps.digest(&all.touched),
    };
    let held = Held {
        above: opened.above,
        folder: opened.folder,
        path: opened.path,
        device: opened.device,
        stamps,
        signs,
        _locks: locks,
    };
    Ok((contents, held))
}

struct Opened {
    above: OwnedFd,
    folder: OwnedFd,
    path: PathBuf,
    device: u64,
    inode: u64,
}

fn open(path: &Path) -> Result<Opened, Error> {
    let (Some(up), Some(name)) = (path.parent(), path.file_name()) else {
        return refuse(ErrorCode::NotPermitted, "this is the whole computer");
    };
    let above = system::open_exactly(up).or_else(|e| unopened(e, up))?;
    let folder = system::open_in(above.as_fd(), name).or_else(|e| unopened(e, path))?;
    let stats = fstat(&above).and_then(|up| Ok((up, fstat(&folder)?)));
    let (up, stat) = stats.or_else(|e| unopened(e, path))?;
    let device = device(&stat);
    if device != super::super::entry::device(&up) {
        let message = "this is where a disk begins";
        return refuse(ErrorCode::NotPermitted, message);
    }
    if !system::may_delete(above.as_fd(), name) {
        let message = "Fleet may not delete this folder from the one that it is in";
        return refuse(ErrorCode::NotPermitted, message);
    }
    Ok(Opened {
        above,
        folder,
        path: path.into(),
        device,
        inode: stat.st_ino,
    })
}

/// Another file system can do without what the checks here stand on, such as a number
/// for each file that never comes back.
fn disk(folder: BorrowedFd<'_>, path: &Path) -> Result<Disk, Error> {
    let disk = system::disk(folder).or_else(|e| unopened(e, path))?;
    let (kind, name) = system::DELETES_ON;
    if disk.kind != kind {
        let message = format!(
            "it is on a disk with {}, and Fleet deletes only on {name}",
            quoted(&disk.kind)
        );
        return refuse(ErrorCode::WrongTarget, message);
    }
    if disk.is_read_only {
        return refuse(ErrorCode::NotPermitted, "its disk can only be read");
    }
    if Path::new(&disk.path) == path {
        return refuse(ErrorCode::NotPermitted, "this is where a disk begins");
    }
    if let Some(doubt) = &disk.doubt {
        return refuse(ErrorCode::NotPermitted, doubt.clone());
    }
    Ok(disk)
}

/// Refuses a folder that holds something that nobody wants to lose with it.
fn is_nobodys_home(places: Places<'_>, opened: &Opened) -> Result<(), Error> {
    let home = places.home.map(Path::to_path_buf);
    let config = Location::choose(None, var_os("FLEET_CONFIG"), home.clone().map(Into::into));
    let kept = [
        (home, "your home folder"),
        (Some(places.root.to_path_buf()), "the state of Fleet"),
        (
            config.ok().map(|config| config.path.into()),
            "the configuration of Fleet",
        ),
        (std::env::current_exe().ok(), "Fleet itself"),
    ];
    for (path, what) in kept {
        let Some(path) = path else { continue };
        let real = path.canonicalize().unwrap_or_else(|_| path.clone());
        let is_in = [&path, &real].iter().any(|path| {
            let mut above = path
                .ancestors()
                .filter_map(|above| statat(CWD, above, AtFlags::empty()).ok());
            above.any(|above| (device(&above), above.st_ino) == (opened.device, opened.inode))
        });
        if is_in {
            return refuse(ErrorCode::NotPermitted, format!("{what} is in it"));
        }
        if what == "the state of Fleet" && opened.path.starts_with(&real) {
            return refuse(
                ErrorCode::NotPermitted,
                "it is a part of the state of Fleet",
            );
        }
    }
    Ok(())
}

/// What kind of folder it is by the rules of now, and by what this is known.
fn category(
    places: Places<'_>,
    path: &Path,
    folder: &OwnedFd,
) -> Result<(Category, BTreeSet<PathBuf>), Error> {
    let home = places.home.and_then(|home| home.canonicalize().ok());
    let sort = |path: &Path, at: &dyn Fn(&str) -> Option<Kind>| {
        let below = home.as_ref().and_then(|home| path.strip_prefix(home).ok());
        find(&Sight {
            name: path.file_name()?.to_str()?,
            below,
            at,
        })
    };
    let kind = |folder: BorrowedFd<'_>, path: &Path| {
        let stat = statat(folder, path, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        Some(Entry::from_stat(b"", &stat).kind)
    };
    if seals(path.as_os_str().as_bytes()) {
        let message = "it is a part of a program that was installed, so it cannot be made again";
        return refuse(ErrorCode::NotPermitted, message);
    }
    for above in path.ancestors().skip(1) {
        if sort(above, &|wanted| kind(CWD, &above.join(wanted))).is_some() {
            let message = "it is a part of a folder that goes as a whole or not at all";
            return wrong(ErrorCode::NotPermitted, message, above);
        }
    }
    let signs = RefCell::new(BTreeSet::new());
    let found = sort(path, &|wanted| {
        let wanted = Path::new(wanted);
        let found = kind(folder.as_fd(), wanted)?;
        // What is next to it stays anyway.
        if !wanted.starts_with("..") {
            let parts = wanted.ancestors().filter(|part| *part != Path::new(""));
            // Over a link it is in another place, and says nothing about this folder.
            let mut above = parts.clone().skip(1);
            if !above.all(|part| kind(folder.as_fd(), part) == Some(Kind::Folder)) {
                return None;
            }
            signs.borrow_mut().extend(parts.map(Path::to_path_buf));
        }
        Some(found)
    });
    match found {
        Some(category) if category.is_advised() => Ok((category, signs.into_inner())),
        _ if is_only_a_rest(folder) => refuse(
            ErrorCode::NotPermitted,
            "almost nothing is in it, so there is nothing to win. It can be the end of what Fleet \
             deleted before, but Fleet cannot tell. Look at it, and delete it yourself if you \
             do not need it",
        ),
        Some(_) => refuse(
            ErrorCode::NotPermitted,
            "some program keeps this, and Fleet does not know whether it can be missed; look \
             first at what it is",
        ),
        None => refuse(
            ErrorCode::NotPermitted,
            "Fleet does not know that this can be made or downloaded again; 'fleet disk' shows \
             what can",
        ),
    }
}

/// Whether there is no more in this folder than a few empty folders and small files.
fn is_only_a_rest(folder: &OwnedFd) -> bool {
    let is_empty = |name: &[u8]| {
        let mut is_empty = true;
        let opened = system::open_in(folder.as_fd(), OsStr::from_bytes(name));
        let listed = opened.and_then(|opened| {
            system::list(opened.as_fd(), &mut system::Buffer::default(), &mut |_| {
                is_empty = false;
                ControlFlow::Break(())
            })
        });
        listed.is_ok() && is_empty
    };
    let (mut count, mut is_rest) = (0, true);
    let listed = system::open_in(folder.as_fd(), OsStr::new(".")).and_then(|folder| {
        system::list(
            folder.as_fd(),
            &mut system::Buffer::default(),
            &mut |entry| {
                count += 1;
                is_rest = count <= 3
                    && entry.is_ok_and(|entry| match entry.kind {
                        Kind::Folder => is_empty(entry.name),
                        _ => entry.disk_bytes <= 16 * 1024,
                    });
                match is_rest {
                    true => ControlFlow::Continue(()),
                    false => ControlFlow::Break(()),
                }
            },
        )
    });
    listed.is_ok() && is_rest
}

/// Everything in the folder, one by one. It stops at the first thing that is a reason
/// to leave it.
struct Inventory<'a, 'b> {
    device: u64,
    owner: u32,
    now: Millis,
    category: Option<Category>,
    item: Item,
    room: LinkRoom,
    stamps: Vec<(u64, Stamp)>,
    /// When each folder changed, if somebody else judges the whole one. A part of a
    /// cache can go before the rest, so there it says nothing.
    touched: Vec<(u64, Nanos)>,
    locks: Vec<OwnedFd>,
    seen: Progress,
    tell: &'a mut Ask<'b>,
}

/// What is being looked at in one folder.
struct Inside<'a> {
    folder: &'a OwnedFd,
    path: &'a Path,
    sum: item::Sum,
    lasting: Lasting,
    /// The folders in it, with their numbers.
    folders: Vec<(CString, u64)>,
}

impl Inventory<'_, '_> {
    fn everything(&mut self, top: &Opened) -> Result<(), Error> {
        let (name, mut found) = (top.path.file_name().unwrap_or_default(), None);
        let mut buffer = system::Buffer::default();
        // Only the folder above tells everything about this one.
        let listed = system::list(top.above.as_fd(), &mut buffer, &mut |entry| match entry {
            Ok(entry) if entry.name == name.as_bytes() => {
                let all = system::complete(top.above.as_fd(), entry);
                let all = all.or_else(|e| unopened(e, &top.path));
                found = Some(all.and_then(|entry| self.is_ours(&entry, &top.path)));
                ControlFlow::Break(())
            }
            _ => ControlFlow::Continue(()),
        });
        listed.or_else(|e| unopened(e, &top.path))?;
        found.unwrap_or_else(|| unopened(Errno::NOENT, &top.path))?;
        self.folder(&top.folder, top.inode, &mut top.path.clone(), &mut buffer)?;
        self.stamps.sort_unstable();
        self.touched.sort_unstable();
        Ok(())
    }

    fn folder(
        &mut self,
        folder: &OwnedFd,
        inode: u64,
        path: &mut PathBuf,
        buffer: &mut system::Buffer,
    ) -> Result<(), Error> {
        (self.tell)(Progress {
            at: Some(path.to_string_lossy().into_owned()),
            ..self.seen.clone()
        })?;
        let stat = fstat(folder).or_else(|e| unopened(e, path))?;
        if (device(&stat), stat.st_ino) != (self.device, inode) {
            let message = "a folder was replaced while Fleet looked";
            return wrong(ErrorCode::OutdatedPlan, message, path);
        }
        if stat.st_mode & 0o700 != 0o700 {
            let message = "Fleet may not change one of the folders in it";
            return wrong(ErrorCode::NotPermitted, message, path);
        }
        if path.as_os_str().len() > LONGEST {
            let message = "a path in it is too long for Fleet to delete it safely";
            return wrong(ErrorCode::UnsafePath, message, path);
        }
        let mut inside = Inside {
            folder,
            path,
            sum: item::Sum::default(),
            lasting: Lasting::default(),
            folders: Vec::new(),
        };
        inside.sum.add(&Entry::from_stat(b"", &stat));
        let mut result = Ok(());
        let listed = system::list(folder.as_fd(), buffer, &mut |entry| {
            result = match entry {
                Ok(entry) => self.add(entry, &mut inside),
                Err(e) => unopened(e, inside.path),
            };
            match result {
                Ok(()) => ControlFlow::Continue(()),
                Err(_) => ControlFlow::Break(()),
            }
        });
        result?;
        let Inside { sum, folders, .. } = inside;
        listed.or_else(|e| unopened(e, path))?;
        self.item.add(sum);
        for (name, inode) in folders {
            let name = OsStr::from_bytes(name.as_bytes());
            path.push(name);
            let below = system::open_in(folder.as_fd(), name).or_else(|e| unopened(e, path))?;
            self.folder(&below, inode, path, buffer)?;
            path.pop();
        }
        Ok(())
    }

    fn add(&mut self, entry: Entry<'_>, inside: &mut Inside<'_>) -> Result<(), Error> {
        let path = || inside.path.join(OsStr::from_bytes(entry.name));
        let all = system::complete(inside.folder.as_fd(), entry);
        let entry = &all.or_else(|e| unopened(e, &path()))?;
        self.is_ours(entry, &path())?;
        if let Some(category) = self.category
            && inside.lasting.is_shown_by(category, entry)
        {
            let message = "a repository or a result is in it that nobody can make again";
            return wrong(ErrorCode::NotPermitted, message, &path());
        }
        let is_new = self.now.saturating_sub(self.newest(entry)) < QUIET_MS;
        if self.category.is_some() && is_new {
            let message = "something in it changed less than 10 minutes ago, so it is probably in \
                           use; try again later";
            return wrong(ErrorCode::Busy, message, &path());
        }
        if self.stamps.len() >= MOST {
            let message = format!("more than {MOST} files and folders are in it");
            return refuse(ErrorCode::MessageTooLarge, message);
        }
        self.stamps
            .push((entry.inode, stamp(entry, entry.links > 1)));
        self.seen.items += 1;
        self.seen.bytes += entry.disk_bytes;
        if self.seen.items.is_multiple_of(4096) {
            (self.tell)(self.seen.clone())?;
        }
        if entry.kind == Kind::Folder {
            if self.category.is_none() {
                self.touched.push((entry.inode, entry.touched));
            }
            let name = CString::new(entry.name).unwrap_or_default();
            inside.folders.push((name, entry.inode));
            return Ok(());
        }
        let can_be_cargo = self.category.is_none_or(|one| one == Category::RustTarget);
        if can_be_cargo && CARGO_LOCKS.contains(&entry.name) {
            self.lock(inside.folder, entry.name, &path())?;
        }
        match entry.links {
            0 | 1 => inside.sum.add(entry),
            // Without room it counts for less than it is, and never as free.
            _ => drop(self.item.link(entry, &self.room)),
        }
        Ok(())
    }

    /// Refuses what this user cannot delete, or not just like that.
    fn is_ours(&self, entry: &Entry<'_>, path: &Path) -> Result<(), Error> {
        let message = if entry.is_mount {
            "something is mounted in it"
        } else if entry.is_cloud {
            "something in it is in the cloud"
        } else if entry.owner != self.owner {
            "something in it belongs to another user"
        } else if entry.is_locked {
            "something in it is locked"
        } else if entry.has_rights {
            "something in it has special access rights"
        } else {
            return Ok(());
        };
        wrong(ErrorCode::NotPermitted, message, path)
    }

    /// When anything happened to it that a program does while it works. Not the time of
    /// a folder itself, because deleting a part of it changes that too.
    fn newest(&self, entry: &Entry<'_>) -> Millis {
        let added = entry.added_at_ms.unwrap_or(0);
        if entry.kind == Kind::Folder {
            return added;
        }
        // Some programs give a file a time that is still to come.
        let written = match entry.changed_at_ms <= self.now {
            true => entry.changed_at_ms,
            false => entry.touched_at_ms(),
        };
        written.max(added)
    }

    /// Keeps Cargo out from now on, or finds out that it is building.
    fn lock(&mut self, folder: &OwnedFd, name: &[u8], path: &Path) -> Result<(), Error> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = openat(folder, OsStr::from_bytes(name), flags, Mode::empty());
        let file = file.or_else(|e| unopened(e, path))?;
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => self.locks.push(file),
            Err(Errno::WOULDBLOCK) => {
                let message = "Cargo or another Fleet is busy in it; try again when that is done";
                return wrong(ErrorCode::Busy, message, path);
            }
            Err(e) => return unopened(e, path),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Another computer can ask this too, so it is not only the program that checks it.
    #[test]
    fn a_path_has_to_say_exactly_which_folder_it_is() {
        for path in [
            "",
            "target",
            "~/target",
            "/a/../b",
            "/tmp/a\0b",
            "/a/\u{fffd}",
        ] {
            assert_eq!(
                real(path).unwrap_err().code,
                ErrorCode::InvalidValue,
                "{path:?}"
            );
        }
        assert_eq!(real("/").unwrap_err().code, ErrorCode::NotPermitted);
        assert_eq!(real("/nowhere/a").unwrap_err().code, ErrorCode::MissingFile);
    }

    #[test]
    fn a_file_is_the_same_as_long_as_nobody_wrote_in_it() {
        let folder = tempfile::tempdir().unwrap();
        let (one, two) = (folder.path().join("one"), folder.path().join("two"));
        std::fs::write(&one, "a").unwrap();
        let known = |path: &Path| {
            let (_, entry) = system::look_at(CWD, path.as_os_str()).unwrap();
            Stamps(vec![(entry.inode, stamp(&entry, entry.links > 1))])
        };
        let is_same = |known: &Stamps, path: &Path| {
            known.is_same(&system::look_at(CWD, path.as_os_str()).unwrap().1)
        };
        let alone = known(&one);
        assert!(is_same(&alone, &one));
        // Another name came, so somebody else uses it now.
        std::fs::hard_link(&one, &two).unwrap();
        assert!(!is_same(&alone, &one));
        // With two names, one of them can go.
        let shared = known(&one);
        assert!(is_same(&shared, &two));
        std::fs::remove_file(&two).unwrap();
        assert!(is_same(&shared, &one));
        std::fs::write(&one, "b").unwrap();
        assert!(!is_same(&shared, &one));
        std::fs::write(&two, "a").unwrap();
        assert!(!is_same(&shared, &two));
    }

    /// Nobody wrote in either one after it was made, so the two moments of each are the same.
    #[test]
    fn a_new_file_with_an_old_number_is_not_the_same() {
        let folder = tempfile::tempdir().unwrap();
        let [one, two] = ["one", "two"].map(|name| {
            let path = folder.path().join(name);
            std::fs::File::create(&path).unwrap();
            std::fs::hard_link(&path, folder.path().join(format!("{name}-too"))).unwrap();
            // The clock of Linux for files stands still for some milliseconds.
            std::thread::sleep(std::time::Duration::from_millis(20));
            path
        });
        let (_, old) = system::look_at(CWD, one.as_os_str()).unwrap();
        let known = Stamps(vec![(old.inode, stamp(&old, true))]);
        assert!(known.is_same(&old));
        let (_, mut new) = system::look_at(CWD, two.as_os_str()).unwrap();
        new.inode = old.inode;
        assert!(!known.is_same(&new));
    }
}
