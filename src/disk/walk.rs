//! Goes through folders with a few threads and adds everything up. It opens
//! folders only, never a file, and follows no link.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, CString, OsStr};
use std::mem::take;
use std::ops::ControlFlow;
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rustix::fs::{AtFlags, CWD, Mode, OFlags, Stat, fstat, openat, statat};
use rustix::io::{Errno, retry_on_intr};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

use super::entry::{Entry, Kind, Links, Seen, device};
use super::find::{Lasting, Sight, find, is_sealed};
use super::item::{self, Item, LinkRoom, Suggestions};
use super::places::{DEEPEST, Identity, Root, Start, would_ask};
use super::{
    BigFile, Branch, Cloud, LEVELS, Listed, MOST_CACHES, MOST_FILES, MOST_FOLDERS, MOST_LISTED,
    MOST_SECRETS, MOST_SUGGESTIONS, Scan, Total, keep_largest, system,
};
use crate::error::{Error, ErrorCode};
use crate::look::Progress;
use crate::model::{Millis, Problems};

/// `docs/disk.md` has the measurement.
const THREADS: usize = 4;
/// How often it looks whether anybody still waits.
const TICK: Duration = Duration::from_millis(100);
/// Folders in folders. More than this is a mistake or a trap.
const DEEPEST_FOLDER: usize = 1000;

/// What a scan sees next to the sizes.
pub struct Watched {
    /// The last moment that something happened to any of it.
    pub newest_ms: Millis,
    /// Repositories and checkouts of Git below a root.
    pub repositories: Listed,
    pub secrets: Listed,
}

/// Scans everything below these folders. If `tell` gives an error it stops and
/// returns that.
pub fn scan(
    start: &Start,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<(Scan, Watched, Problems), Error> {
    scan_as(start, system::may_read_all(), tell)
}

fn scan_as(
    start: &Start,
    may_read_all: bool,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<(Scan, Watched, Problems), Error> {
    // Also finds out at once when nobody waits any more.
    tell(Progress::default())?;
    allow_open_folders();
    let walk = Walk::new(start, may_read_all);
    for (path, why) in &start.lost {
        lock(&walk.found).unread(path.to_string_lossy().into_owned(), why.clone());
    }
    let stopped = std::thread::scope(|threads| {
        for _ in 0..THREADS {
            threads.spawn(|| walk.work());
        }
        let mut queue = lock(&walk.queue);
        while queue.open > 0 && !walk.stop.load(Relaxed) {
            let waited = walk.done.wait_timeout(queue, TICK);
            drop(waited.unwrap_or_else(PoisonError::into_inner));
            if let Err(e) = tell(walk.progress()) {
                walk.end();
                return Some(e);
            }
            queue = lock(&walk.queue);
        }
        None
    });
    match stopped {
        Some(e) => Err(e),
        None => Ok(walk.result()),
    }
}

/// Every thread keeps the folders above its own one open. macOS gives a program
/// only 256 at first.
pub fn allow_open_folders() {
    let most = 8192;
    let now = getrlimit(Resource::Nofile);
    if now.current.is_some_and(|current| current < most) {
        let current = Some(now.maximum.map_or(most, |maximum| maximum.min(most)));
        // If this fails, folders that are too deep are told as unread.
        let _ = setrlimit(Resource::Nofile, Rlimit { current, ..now });
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A folder that was found and is not added up yet.
struct Folder {
    parent: Option<Arc<Folder>>,
    /// The whole path for a root.
    name: Box<[u8]>,
    /// How far it is below its root.
    level: usize,
    /// Its path from the home folder, if it is close enough to matter.
    below: Option<PathBuf>,
    /// What can go as a whole, if this folder is it or is in it.
    item: Option<Arc<Item>>,
    /// It is in something that was installed, so nothing in it can go.
    is_sealed: bool,
    sum: Mutex<Sum>,
}

struct Sum {
    total: Total,
    /// The folders in it that are ready, or the largest of them.
    folders: Vec<Branch>,
    /// How many are not ready, and one more for the folder itself.
    left: usize,
}

impl Folder {
    fn path(&self) -> PathBuf {
        let mut names = vec![&*self.name];
        let mut above = &self.parent;
        while let Some(folder) = above {
            names.push(&folder.name);
            above = &folder.parent;
        }
        names
            .iter()
            .rev()
            .map(|name| OsStr::from_bytes(name))
            .collect()
    }

    fn path_text(&self) -> String {
        self.path().to_string_lossy().into_owned()
    }

    fn path_of(&self, name: &[u8]) -> String {
        let path = self.path().join(OsStr::from_bytes(name));
        path.to_string_lossy().into_owned()
    }
}

/// Folders in the same folder that nobody opened yet.
struct Batch {
    /// Closed when the last one of these was opened.
    inside: Option<Arc<OwnedFd>>,
    parent: Option<Arc<Folder>>,
    root: usize,
    /// Each ends with a zero byte. One text for all of them, because there can be a
    /// million.
    names: Vec<u8>,
}

struct Queue {
    batches: Vec<Batch>,
    /// How many folders are not added up yet.
    open: usize,
}

struct Walk<'a> {
    start: &'a Start,
    may_read_all: bool,
    queue: Mutex<Queue>,
    /// There are more folders to open, or it is over.
    changed: Condvar,
    /// It is over. Only the one that tells how far it is waits for this.
    done: Condvar,
    stop: AtomicBool,
    /// Only for the progress. These count each name.
    items: AtomicU64,
    bytes: AtomicU64,
    wants_place: AtomicBool,
    place: Mutex<Option<String>>,
    /// By device, because the number of a file means nothing on another one.
    links: BTreeMap<u64, Mutex<Links>>,
    /// A file smaller than this is not one of the largest.
    bar: AtomicU64,
    /// Every folder where the scan begins was opened, and is on the disk that it was on.
    has_all_roots: AtomicBool,
    /// For the links in items.
    link_room: LinkRoom,
    found: Mutex<Found>,
}

#[derive(Default)]
struct Found {
    roots: Vec<Branch>,
    files: Vec<BigFile>,
    cloud: Cloud,
    mount_points: BTreeSet<String>,
    unread: BTreeSet<String>,
    suggestions: Suggestions,
    caches: Suggestions,
    /// Folders below a root that are one.
    repositories: BTreeSet<String>,
    secrets: BTreeSet<String>,
    /// What did not fit in these three, which keep the first of the alphabet.
    others: [u64; 4],
    newest_ms: Millis,
    problems: Problems,
}

impl Found {
    fn mount_point(&mut self, path: String) {
        remember(
            &mut self.mount_points,
            &mut self.others[0],
            path,
            MOST_LISTED,
        );
    }

    fn unread(&mut self, path: String, why: Error) {
        remember(&mut self.unread, &mut self.others[1], path, MOST_LISTED);
        self.problems.add(why);
    }
}

/// Keeps the first paths of the alphabet, so that the same disk gives the same.
fn remember(paths: &mut BTreeSet<String>, others: &mut u64, path: String, most: usize) {
    paths.insert(path);
    if paths.len() > most {
        paths.pop_last();
        *others += 1;
    }
}

/// A folder that it is time to open.
struct Next {
    inside: Option<Arc<OwnedFd>>,
    parent: Option<Arc<Folder>>,
    root: usize,
    name: CString,
}

/// What is directly in one folder, and the folder itself.
struct Contents {
    total: Total,
    /// The same for the item that it is in. There a file with more names counts even
    /// if one of those was seen somewhere else.
    item: item::Sum,
    newest_ms: Millis,
    /// The folders in it, as in [`Batch`].
    names: Vec<u8>,
    folders: usize,
    lasting: Lasting,
}

impl Contents {
    /// The folder itself.
    fn folder(&mut self, entry: &Entry<'_>) {
        self.total = entry.total();
        self.item.add(entry);
    }
}

/// Whether this folder can go as a whole.
fn item(folder: &Folder, opened: &OwnedFd, identity: Identity) -> Option<Arc<Item>> {
    if folder.is_sealed {
        return None;
    }
    let category = find(&Sight {
        name: std::str::from_utf8(last(&folder.name)).ok()?,
        below: folder.below.as_deref(),
        at: &|path| {
            let stat = statat(opened, path, AtFlags::SYMLINK_NOFOLLOW).ok()?;
            Some(Entry::from_stat(b"", &stat).kind)
        },
    })?;
    Some(Arc::new(Item::new(category, identity)))
}

/// The last name of a path.
fn last(path: &[u8]) -> &[u8] {
    path.rsplit(|byte| *byte == b'/').next().unwrap_or(path)
}

/// Whether one of the folders of this path is sealed, or the last one itself.
pub fn seals(path: &[u8]) -> bool {
    let mut above = Cow::default();
    path.split(|byte| *byte == b'/').any(|name| {
        let name = String::from_utf8_lossy(name);
        let is_one = is_sealed(&above, &name);
        above = name;
        is_one
    })
}

/// Why a folder could not be read. Without its name, so that the same reason
/// counts up.
fn unreadable(e: Errno) -> Error {
    match e {
        Errno::ACCESS | Errno::PERM => {
            let message = "a folder may not be read, so what is in it does not count";
            Error::new(ErrorCode::Unreadable, message)
        }
        e => Error::new(ErrorCode::Internal, format!("a folder cannot be read: {e}")),
    }
}

impl<'a> Walk<'a> {
    fn new(start: &'a Start, may_read_all: bool) -> Self {
        let batch = |(at, root): (usize, &Root)| Batch {
            inside: None,
            parent: None,
            root: at,
            names: [root.path.as_os_str().as_bytes(), b"\0"].concat(),
        };
        let batches: Vec<_> = start.roots.iter().enumerate().map(batch).collect();
        Self {
            start,
            may_read_all,
            queue: Mutex::new(Queue {
                open: batches.len(),
                batches,
            }),
            changed: Condvar::new(),
            done: Condvar::new(),
            stop: AtomicBool::new(false),
            items: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            wants_place: AtomicBool::new(true),
            place: Mutex::default(),
            links: start
                .roots
                .iter()
                .map(|root| (root.device, Mutex::default()))
                .collect(),
            bar: AtomicU64::new(1),
            has_all_roots: AtomicBool::new(start.lost.is_empty()),
            link_room: LinkRoom::default(),
            found: Mutex::default(),
        }
    }

    fn progress(&self) -> Progress {
        self.wants_place.store(true, Relaxed);
        Progress {
            items: self.items.load(Relaxed),
            bytes: self.bytes.load(Relaxed),
            at: lock(&self.place).clone(),
        }
    }

    fn end(&self) {
        self.stop.store(true, Relaxed);
        // With the lock, so that nobody starts to wait right after this.
        let _queue = lock(&self.queue);
        self.changed.notify_all();
        self.done.notify_all();
    }

    fn work(&self) {
        // Otherwise the others wait forever for what this one had.
        struct Guard<'a, 'b>(&'a Walk<'b>);
        impl Drop for Guard<'_, '_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    self.0.end();
                }
            }
        }
        let _guard = Guard(self);
        system::stay_local();
        let mut buffer = system::Buffer::default();
        while let Some(next) = self.next() {
            self.visit(next, &mut buffer);
        }
    }

    fn next(&self) -> Option<Next> {
        let mut queue = lock(&self.queue);
        loop {
            if self.stop.load(Relaxed) || queue.open == 0 {
                return None;
            }
            // The newest first, so that few folders are open at the same time.
            if let Some(batch) = queue.batches.last_mut() {
                let names = &mut batch.names;
                let end = names.len() - 1;
                let start = names[..end].iter().rposition(|byte| *byte == 0);
                let name = names.split_off(start.map_or(0, |at| at + 1));
                let next = Next {
                    inside: batch.inside.clone(),
                    parent: batch.parent.clone(),
                    root: batch.root,
                    name: CString::from_vec_with_nul(name).unwrap_or_default(),
                };
                if names.is_empty() {
                    queue.batches.pop();
                }
                return Some(next);
            }
            let woken = self.changed.wait(queue);
            queue = woken.unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn visit(&self, next: Next, buffer: &mut system::Buffer) {
        let root = &self.start.roots[next.root];
        let mut folder = self.folder(&next, root);
        if self.wants_place.swap(false, Relaxed) {
            *lock(&self.place) = Some(folder.path_text());
        }
        let inside = next.inside.as_ref().map_or(CWD, |inside| inside.as_fd());
        let mut contents = Contents {
            total: Total::NONE,
            item: item::Sum::default(),
            newest_ms: 0,
            names: Vec::new(),
            folders: 0,
            lasting: Lasting::default(),
        };
        match self.open(&folder, root, inside, &next.name) {
            // It went away after its name was read.
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) if folder.level > 0 => {
                self.leave(folder.parent);
            }
            Err(e) => {
                let stat = statat(inside, &next.name, AtFlags::SYMLINK_NOFOLLOW);
                if let Ok(stat) = stat {
                    contents.folder(&Entry::from_stat(&folder.name, &stat));
                }
                contents.total.is_at_least = true;
                self.is_unknown(&folder);
                let why = match e {
                    WOULD_ASK => would_be_asked(),
                    e => unreadable(e),
                };
                lock(&self.found).unread(folder.path_text(), why);
                self.add(folder, contents, None, next.root);
            }
            Ok((opened, stat)) => {
                let device = device(&stat);
                if device != root.device {
                    lock(&self.found).mount_point(folder.path_text());
                    self.is_unknown(&folder);
                    return self.leave(folder.parent);
                }
                let own = Entry::from_stat(&folder.name, &stat);
                contents.folder(&own);
                contents.newest_ms = own.active_at_ms();
                let home = self.start.home.as_ref();
                if home.is_some_and(|home| home.identity == (device, stat.st_ino)) {
                    folder.below = Some(PathBuf::new());
                }
                if folder.item.is_none() {
                    folder.item = item(&folder, &opened, (device, stat.st_ino));
                }
                if let Err(e) = self.list(&folder, root, &opened, &mut contents, buffer) {
                    contents.total.is_at_least = true;
                    self.is_unknown(&folder);
                    lock(&self.found).unread(folder.path_text(), unreadable(e));
                }
                self.add(folder, contents, Some(opened), next.root);
            }
        }
    }

    /// Something in this folder could not be read, and that can be anything.
    fn is_unknown(&self, folder: &Folder) {
        match &folder.item {
            Some(item) => item.is_unfit(),
            None if folder.level == 0 => self.has_all_roots.store(false, Relaxed),
            None => {}
        }
    }

    fn folder(&self, next: &Next, root: &Root) -> Folder {
        let name = next.name.to_bytes();
        let below = match &next.parent {
            // The scan can begin somewhere inside the home folder.
            None => self.start.home.as_ref().and_then(|home| {
                let below = root.path.strip_prefix(&home.path).ok()?;
                Some(below.to_owned())
            }),
            Some(parent) => parent.below.as_ref().and_then(|above| {
                let is_close = above.components().count() < DEEPEST;
                is_close.then(|| above.join(OsStr::from_bytes(name)))
            }),
        };
        Folder {
            parent: next.parent.clone(),
            name: name.into(),
            level: next.parent.as_ref().map_or(0, |parent| parent.level + 1),
            below,
            item: next.parent.as_ref().and_then(|parent| parent.item.clone()),
            is_sealed: match &next.parent {
                None => seals(name),
                Some(parent) => {
                    let above = String::from_utf8_lossy(last(&parent.name));
                    parent.is_sealed || is_sealed(&above, &String::from_utf8_lossy(name))
                }
            },
            sum: Mutex::new(Sum {
                total: Total::NONE,
                folders: Vec::new(),
                left: 1,
            }),
        }
    }

    fn open(
        &self,
        folder: &Folder,
        root: &Root,
        inside: BorrowedFd<'_>,
        name: &CStr,
    ) -> Result<(OwnedFd, Stat), Errno> {
        if folder.level > DEEPEST_FOLDER {
            return Err(Errno::NAMETOOLONG);
        }
        let below = folder.below.as_ref().and_then(|below| below.to_str());
        // It asks about external disks and those of the network too.
        let home = self.start.home.as_ref();
        let is_other_disk =
            folder.level == 0 && home.is_some_and(|home| home.identity.0 != root.device);
        if !self.may_read_all && (is_other_disk || below.is_some_and(would_ask)) {
            let stat = statat(inside, name, AtFlags::SYMLINK_NOFOLLOW)?;
            // Who names a folder wants it to be read.
            if !self.start.named.contains(&(device(&stat), stat.st_ino)) {
                return Err(WOULD_ASK);
            }
        }
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let opened = retry_on_intr(|| openat(inside, name, flags, Mode::empty()))?;
        let stat = fstat(&opened)?;
        Ok((opened, stat))
    }

    /// Adds up what is directly in this folder.
    fn list(
        &self,
        folder: &Folder,
        root: &Root,
        opened: &OwnedFd,
        contents: &mut Contents,
        buffer: &mut system::Buffer,
    ) -> Result<(), Errno> {
        let (mut items, mut bytes) = (0, 0);
        let result = system::list(opened.as_fd(), buffer, &mut |entry| {
            items += 1;
            match entry {
                Ok(entry) => {
                    bytes += entry.disk_bytes;
                    self.count(folder, root, &entry, contents);
                }
                // It went away in the meantime.
                Err(Errno::NOENT) => {}
                Err(e) => {
                    contents.total.is_at_least = true;
                    self.is_unknown(folder);
                    let message = format!("something in a folder cannot be measured: {e}");
                    let error = Error::new(ErrorCode::Unreadable, message);
                    lock(&self.found).problems.add(error);
                }
            }
            match self.stop.load(Relaxed) {
                true => ControlFlow::Break(()),
                false => ControlFlow::Continue(()),
            }
        });
        self.items.fetch_add(items, Relaxed);
        self.bytes.fetch_add(bytes, Relaxed);
        result
    }

    fn secret(&self, path: PathBuf) {
        let is_package = path
            .components()
            .any(|part| part.as_os_str() == "node_modules");
        // The certificates that everybody has, which come with a package.
        let is_public = ["certifi/cacert.pem", "ca-bundle/res/cacert.pem"];
        if is_package || is_public.iter().any(|end| path.ends_with(end)) {
            return;
        }
        let mut found = lock(&self.found);
        let Found {
            secrets, others, ..
        } = &mut *found;
        let path = path.to_string_lossy().into_owned();
        remember(secrets, &mut others[3], path, MOST_SECRETS);
    }

    fn count(&self, folder: &Folder, root: &Root, entry: &Entry<'_>, contents: &mut Contents) {
        contents.newest_ms = contents.newest_ms.max(entry.active_at_ms());
        let is_repository = contents.lasting.is_repository(entry);
        // What is in the cloud goes there too if somebody deletes it here.
        if let Some(item) = &folder.item
            && (entry.is_mount
                || entry.is_cloud
                || contents.lasting.is_shown_by(item.category(), entry))
        {
            item.is_unfit();
        }
        // In a `.git` is what makes the folder around it one, and that was counted.
        let is_inside = last(&folder.name).eq_ignore_ascii_case(b".git");
        if is_repository && !is_inside && folder.level > 0 {
            let mut found = lock(&self.found);
            let Found {
                repositories,
                others,
                ..
            } = &mut *found;
            let path = folder.path_text();
            remember(repositories, &mut others[2], path, MOST_LISTED);
        }
        if entry.is_secret() {
            self.secret(folder.path().join(OsStr::from_bytes(entry.name)));
        }
        if entry.is_mount {
            return lock(&self.found).mount_point(folder.path_of(entry.name));
        }
        if entry.kind == Kind::Folder && !entry.is_cloud {
            contents.names.extend(entry.name);
            contents.names.push(0);
            contents.folders += 1;
            return;
        }
        let has_links = entry.links > 1 && entry.kind != Kind::Folder;
        match &folder.item {
            Some(item) if has_links => {
                if !item.link(entry, &self.link_room) {
                    lock(&self.found).problems.add(too_many_links());
                }
            }
            Some(_) => contents.item.add(entry),
            None => {}
        }
        if has_links {
            match lock(&self.links[&root.device]).see(entry) {
                Seen::First => {}
                Seen::Again => return,
                Seen::Forgotten => lock(&self.found).problems.add(too_many_links()),
            }
        }
        contents.total.add(&entry.total());
        if entry.is_cloud {
            let cloud = &mut lock(&self.found).cloud;
            match entry.kind {
                Kind::Folder => cloud.folders += 1,
                _ => {
                    cloud.files += 1;
                    cloud.apparent_bytes += entry.apparent_bytes;
                }
            }
        }
        if entry.kind == Kind::File && entry.disk_bytes >= self.bar.load(Relaxed) {
            self.keep_file(BigFile {
                path: folder.path_of(entry.name),
                disk_bytes: entry.disk_bytes,
                apparent_bytes: entry.apparent_bytes,
                changed_at_ms: entry.changed_at_ms,
                since_scan: None,
            });
        }
    }

    fn keep_file(&self, file: BigFile) {
        let mut found = lock(&self.found);
        found.files.push(file);
        if found.files.len() >= 2 * MOST_FILES {
            keep_largest(&mut found.files, MOST_FILES, BigFile::key);
            let smallest = found.files.last().map_or(1, |file| file.disk_bytes);
            self.bar.store(smallest, Relaxed);
        }
    }

    /// Adds what is directly in the folder, and lets others open the folders in it.
    fn add(&self, folder: Folder, contents: Contents, inside: Option<OwnedFd>, root: usize) {
        let mut contents = contents;
        contents.item.total.is_at_least = contents.total.is_at_least;
        if let Some(item) = &folder.item {
            item.add(contents.item);
        }
        let folder = Arc::new(folder);
        {
            let mut found = lock(&self.found);
            found.newest_ms = found.newest_ms.max(contents.newest_ms);
        }
        {
            let mut sum = lock(&folder.sum);
            sum.total = contents.total;
            sum.left += contents.folders;
        }
        if contents.folders > 0 {
            let mut queue = lock(&self.queue);
            queue.open += contents.folders;
            queue.batches.push(Batch {
                inside: inside.map(Arc::new),
                parent: Some(folder.clone()),
                root,
                names: contents.names,
            });
            self.changed.notify_all();
        }
        self.ready(folder);
    }

    /// A folder that does not count after all.
    fn leave(&self, parent: Option<Arc<Folder>>) {
        if let Some(parent) = parent {
            self.ready(parent);
        }
        self.close();
    }

    /// Something that this folder waited for is ready. After the last of those it is
    /// ready too, and then the folder above it can be.
    fn ready(&self, mut folder: Arc<Folder>) {
        loop {
            let (total, folders) = {
                let mut sum = lock(&folder.sum);
                sum.left -= 1;
                if sum.left > 0 {
                    return;
                }
                (sum.total, take(&mut sum.folders))
            };
            self.keep_item(&folder);
            let name = || String::from_utf8_lossy(&folder.name).into_owned();
            let branch = (folder.level <= LEVELS).then(|| Branch::new(name(), total, folders));
            let Some(parent) = folder.parent.clone() else {
                lock(&self.found).roots.extend(branch);
                return self.close();
            };
            {
                let mut sum = lock(&parent.sum);
                sum.total.add(&total);
                sum.folders.extend(branch);
                if sum.folders.len() >= 4 * MOST_FOLDERS {
                    keep_largest(&mut sum.folders, MOST_FOLDERS, Branch::key);
                }
            }
            self.close();
            folder = parent;
        }
    }

    /// Everything in this folder is ready. If it is one that can go, keep it.
    fn keep_item(&self, folder: &Folder) {
        let is_inside = folder.parent.as_ref().is_some_and(|one| one.item.is_some());
        let Some(item) = folder.item.as_ref().filter(|_| !is_inside) else {
            return;
        };
        let one = item.result(folder.path_text(), &self.link_room);
        if one.total.disk_bytes == 0 {
            return;
        }
        let mut found = lock(&self.found);
        match one.category.is_advised() {
            true => found.suggestions.add(one, MOST_SUGGESTIONS),
            false => found.caches.add(one, MOST_CACHES),
        }
    }

    /// One folder less to wait for.
    fn close(&self) {
        let mut queue = lock(&self.queue);
        queue.open -= 1;
        if queue.open == 0 {
            self.changed.notify_all();
            self.done.notify_all();
        }
    }

    fn result(self) -> (Scan, Watched, Problems) {
        let found = self.found.into_inner();
        let mut found = found.unwrap_or_else(PoisonError::into_inner);
        let mut all = Total::NONE;
        found.roots.iter().for_each(|root| all.add(&root.total));
        all.is_at_least |= !self.start.lost.is_empty();
        let most = found.roots.len();
        keep_largest(&mut found.roots, most, Branch::key);
        keep_largest(&mut found.files, MOST_FILES, BigFile::key);
        found.suggestions.keep(MOST_SUGGESTIONS);
        found.caches.keep(MOST_CACHES);
        let listed = |paths: BTreeSet<String>, others| Listed {
            paths: paths.into_iter().collect(),
            others,
        };
        // It opens the disks, which one that was left out does not want either.
        let snapshots = || system::snapshots(self.start.roots.iter().map(|root| &*root.path));
        let scan = Scan {
            took_ms: 0,
            all,
            cloud: found.cloud,
            roots: found.roots,
            largest_files: found.files,
            mount_points: listed(found.mount_points, found.others[0]),
            unread: listed(found.unread, found.others[1]),
            suggestions: found.suggestions,
            caches: found.caches,
            snapshots: self.has_all_roots.into_inner().then(snapshots).flatten(),
            changes_since_scan: None,
        };
        let watched = Watched {
            newest_ms: found.newest_ms,
            repositories: listed(found.repositories, found.others[2]),
            secrets: listed(found.secrets, found.others[3]),
        };
        (scan, watched, found.problems)
    }
}

/// No system call for a folder gives this one.
const WOULD_ASK: Errno = Errno::ALREADY;

fn would_be_asked() -> Error {
    let message = "macOS would ask for permission to read a folder or disk, so it was left out; name it \
                   with --path, or give the program in which you run Fleet full disk access";
    Error::new(ErrorCode::NotPermitted, message)
}

fn too_many_links() -> Error {
    let message = "there are too many files with more than one name to remember, so some of them \
                   count more than once";
    Error::new(ErrorCode::Internal, message)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::super::find::Category;
    use super::super::places::start;
    use super::*;

    fn paths(scan: &Scan) -> Vec<&str> {
        let paths = scan.unread.paths.iter();
        paths.map(|path| path.rsplit('/').next().unwrap()).collect()
    }

    /// Without full access to the disk, macOS would ask the user about these.
    #[test]
    fn it_does_not_make_macos_ask_for_a_folder_that_nobody_named() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().canonicalize().unwrap();
        for folder in ["Documents/deep", "Library/Containers", "Projects/Documents"] {
            fs::create_dir_all(home.join(folder)).unwrap();
            fs::write(home.join(folder).join("file"), "x").unwrap();
        }
        let scan = |paths: &[&Path], may_read_all| {
            let paths: Vec<_> = paths.iter().map(|p| p.to_str().unwrap().into()).collect();
            let start = start(&paths, Some(&home)).unwrap();
            let (scan, _, problems) = scan_as(&start, may_read_all, &mut |_| Ok(())).unwrap();
            (scan, problems)
        };
        let (all, problems) = scan(&[], true);
        assert_eq!((all.all.files, all.all.folders), (3, 7));
        assert!(problems.is_empty() && !all.all.is_at_least);

        // The folders count, and what is in them is unknown.
        let (some, problems) = scan(&[], false);
        assert_eq!((some.all.files, some.all.folders), (1, 6));
        assert!(!problems.is_empty() && some.all.is_at_least);
        assert_eq!(paths(&some), ["Documents", "Containers"]);

        // Also if the scan begins above the home folder, or halfway.
        let above = scan(&[home.parent().unwrap()], false).0;
        assert!(above.unread.paths.len() + above.unread.others as usize >= 2);
        let library = scan(&[&home.join("Library")], false).0;
        assert_eq!(paths(&library), ["Containers"]);

        let documents = home.join("Documents");
        let named = scan(&[&home, &documents], false).0;
        assert_eq!(paths(&named), ["Containers"]);
        assert_eq!(scan(&[&documents], false).0.all.files, 1);
    }

    #[test]
    fn it_does_not_make_macos_ask_for_a_disk_that_nobody_named() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        for folder in ["home", "disk"] {
            fs::create_dir(top.join(folder)).unwrap();
            fs::write(top.join(folder).join("file"), "x").unwrap();
        }
        let (home, disk) = (top.join("home"), top.join("disk"));
        std::os::unix::fs::symlink(&disk, home.join("Projects")).unwrap();
        // As if it was another disk.
        let elsewhere = |mut start: Start| {
            let root = start.roots.iter_mut().find(|root| root.path == disk);
            root.unwrap().device += 1;
            scan_as(&start, false, &mut |_| Ok(())).unwrap()
        };
        let (scan, _, problems) = elsewhere(start(&[], Some(&home)).unwrap());
        assert_eq!(paths(&scan), ["disk"]);
        assert_eq!(scan.all.files, 2, "the file and the link");
        // Counting its snapshots would open it after all.
        assert_eq!(scan.snapshots, None);
        assert!(scan.all.is_at_least && !problems.is_empty());
        // Here it is tried, and then it turns out to be another disk than it was.
        let named = [disk.to_str().unwrap().into()];
        let (scan, _, _) = elsewhere(start(&named, Some(&home)).unwrap());
        assert!(scan.unread.paths.is_empty());
        assert_eq!(scan.mount_points.paths, named);
    }

    /// It can be mounted after the folder that it is in was read.
    #[test]
    fn a_disk_that_comes_in_a_suggestion_during_the_scan_makes_it_unfit() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        fs::create_dir(top.join("disk")).unwrap();
        let is_unfit = |is_other: bool| {
            let mut start = start(&[top.to_str().unwrap().into()], None).unwrap();
            start.roots[0].device += u64::from(is_other);
            let walk = Walk::new(&start, true);
            let next = walk.next().unwrap();
            let mut folder = walk.folder(&next, &start.roots[0]);
            let item = Arc::new(Item::new(Category::NodeModules, (1, 2)));
            folder.item = Some(item.clone());
            lock(&folder.sum).left = 2;
            let next = Next {
                parent: Some(Arc::new(folder)),
                name: CString::new(top.join("disk").to_str().unwrap()).unwrap(),
                ..next
            };
            walk.visit(next, &mut system::Buffer::default());
            let mounts = lock(&walk.found).mount_points.len();
            let result = item.result("/a".into(), &walk.link_room);
            (mounts, !result.category.is_advised())
        };
        assert_eq!(is_unfit(true), (1, true));
        assert_eq!(is_unfit(false), (0, false));
    }

    #[test]
    fn a_folder_that_is_too_deep_is_told() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        // A path as long as this only works step by step.
        let mut inside = rustix::fs::open(&top, OFlags::DIRECTORY, Mode::empty()).unwrap();
        for _ in 0..DEEPEST_FOLDER + 10 {
            rustix::fs::mkdirat(&inside, "a", Mode::RWXU).unwrap();
            inside = openat(&inside, "a", OFlags::DIRECTORY, Mode::empty()).unwrap();
        }
        let start = start(&[top.to_str().unwrap().into()], None).unwrap();
        let (scan, _, problems) = scan_as(&start, true, &mut |_| Ok(())).unwrap();
        assert_eq!(scan.unread.paths.len(), 1);
        assert_eq!(scan.all.folders as usize, DEEPEST_FOLDER + 2);
        assert!(scan.all.is_at_least && !problems.is_empty());
    }
}
