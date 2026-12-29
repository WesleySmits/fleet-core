//! Fleet's own files. A reader sees a complete old or a complete new value,
//! also when the writer is killed. `docs/storage.md` lists the guarantees.

pub(crate) mod dir;
mod journal;
mod packages;
mod scratch;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{self, AtFlags, FileType, FlockOperation, Mode, OFlags, RenameFlags};
use rustix::io::{Errno, retry_on_intr};

use crate::contract::MAX_MESSAGE_BYTES;
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::model::RunId;

pub(crate) use dir::sync;
pub(crate) use journal::unfinished;
pub use journal::{BrokenJournal, Journal};
pub use packages::{Difference, DifferenceKind};
pub(crate) use packages::{compare_theirs, copy_files};
pub use scratch::Scratch;

/// Where Fleet keeps its state. `env` looks up an environment variable.
pub fn state_root(env: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, Error> {
    if let Some(root) = env("FLEET_HOME") {
        return Ok(root.into());
    }
    let home = || {
        env("HOME").map(PathBuf::from).ok_or_else(|| {
            let message = "set HOME or FLEET_HOME, so Fleet knows where to keep its state";
            Error::new(ErrorCode::InvalidValue, message)
        })
    };
    if cfg!(target_os = "macos") {
        return Ok(home()?.join("Library/Application Support/fleet"));
    }
    // The XDG specification says to ignore a relative path.
    match env("XDG_STATE_HOME").map(PathBuf::from) {
        Some(state) if state.is_absolute() => Ok(state.join("fleet")),
        _ => Ok(home()?.join(".local/state/fleet")),
    }
}

/// The lock for everything that takes more than one step: building in a staging
/// folder, and what a run does. Whoever holds it is alone in both.
pub const STORE_LOCK: &str = "store";

/// What to do about a file of Fleet that cannot be used. No command repairs one.
pub(crate) const ADVICE: &str = "; docs/recovery.md says what to do about a damaged file";

/// An open state folder. Paths are relative to it, like `runs/x/000001.json`.
pub struct Store {
    root: OwnedFd,
    /// Only to tell people about.
    path: PathBuf,
}

/// Holds a lock until it is dropped or the process ends, however it ends.
#[must_use = "the lock is released when this value is dropped"]
pub struct Lock {
    file: OwnedFd,
}

impl Lock {
    /// Leaves word for whoever waits for this lock. It is not made durable, because after
    /// a restart of the computer nobody waits.
    pub(crate) fn set_done(&self, is_done: bool) -> Result<(), Error> {
        fs::ftruncate(&self.file, u64::from(is_done)).map_err(|e| failed("a lock", e))
    }

    /// What the last one left that did so.
    pub(crate) fn is_done(&self) -> Result<bool, Error> {
        let stat = fs::fstat(&self.file).map_err(|e| failed("a lock", e))?;
        Ok(stat.st_size > 0)
    }
}

impl Store {
    /// Opens the state folder and makes it if it is missing. An existing
    /// folder that others can use is refused, not repaired: they may already
    /// have read or changed what is in it.
    pub fn open(root: &Path) -> Result<Self, Error> {
        let (parent, name) = place(root)?;
        let opened = dir::make_path(parent).and_then(|parent| dir::make_dir(parent, name));
        Self::checked(root, opened)
    }

    /// For commands that only read. Makes nothing, and returns `None` if there
    /// is no state folder yet.
    pub fn open_existing(root: &Path) -> Result<Option<Self>, Error> {
        let (parent, name) = place(root)?;
        let opened =
            dir::open_path(parent).and_then(|parent| dir::open(parent, name, OFlags::DIRECTORY));
        match opened {
            Err(Errno::NOENT) => Ok(None),
            opened => Self::checked(root, opened).map(Some),
        }
    }

    /// Where the state folder is.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn checked(root: &Path, opened: Result<OwnedFd, Errno>) -> Result<Self, Error> {
        let at = root.display();
        let failed = |e| failed(&format!("the state folder {at}"), e);
        let opened = opened.map_err(failed)?;
        let stat = fs::fstat(&opened).map_err(failed)?;
        let problem = if stat.st_uid != rustix::process::geteuid().as_raw() {
            "belongs to another user"
        } else if stat.st_mode & 0o077 != 0 {
            "is open to other users; it needs mode 700"
        } else {
            return Ok(Self {
                root: opened,
                path: root.to_owned(),
            });
        };
        let message = format!("the state folder {at} {problem}");
        Err(Error::new(ErrorCode::UnsafeStorage, message))
    }

    /// The full path of something in it, for people.
    pub(crate) fn at(&self, path: &str) -> String {
        self.path.join(path).display().to_string()
    }

    /// Adds which file it is about to an error that says that it is damaged.
    pub(crate) fn name_file(&self, path: &str, e: Error) -> Error {
        match e.code {
            ErrorCode::DamagedPlan | ErrorCode::DamagedJournal => {
                let message = format!("{e}; the file is {}{ADVICE}", self.at(path));
                Error::new(e.code, message)
            }
            _ => e,
        }
    }

    /// Returns `None` if the file does not exist. What it returns may still be
    /// lost with the power, see [`Store::flush`].
    pub fn read(&self, path: &str) -> Result<Option<Vec<u8>>, Error> {
        let failed = |e| failed(path, e);
        let (folders, name) = split(path)?;
        let Some(dir) = self.find(&folders).map_err(failed)? else {
            return Ok(None);
        };
        // Without NONBLOCK, opening a named pipe would wait forever.
        let file = match dir::open(&dir, name, OFlags::NONBLOCK) {
            Err(Errno::NOENT) => return Ok(None),
            result => result.map_err(failed)?,
        };
        if !is_file(&fs::fstat(&file).map_err(failed)?) {
            return Err(not_a_file(path));
        }
        let mut bytes = Vec::new();
        File::from(file)
            .take(MAX_MESSAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| io_failed(path, e))?;
        check_size(path, &bytes)?;
        Ok(Some(bytes))
    }

    /// Writes a file, whether it exists or not. After `NotDurable` the new
    /// value is there; after any other error the old one is.
    pub fn replace(&self, path: &str, bytes: &[u8]) -> Result<(), Error> {
        self.write(path, bytes, RenameFlags::empty())
    }

    /// Writes a new file. If the name is taken it changes nothing and fails
    /// with `AlreadyExists`, also when two processes try at the same moment.
    /// `NotDurable` means that the file was made.
    pub fn create(&self, path: &str, bytes: &[u8]) -> Result<(), Error> {
        self.write(path, bytes, RenameFlags::NOREPLACE)
    }

    /// Removes a file. One that is already gone is fine. After `NotDurable` it
    /// is gone, but a loss of power can bring it back.
    pub fn remove(&self, path: &str) -> Result<(), Error> {
        let failed = |e| failed(path, e);
        let (folders, name) = split(path)?;
        let Some(dir) = self.find(&folders).map_err(failed)? else {
            return Ok(());
        };
        crash::point("before removing a file");
        match fs::unlinkat(&dir, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(e) => return Err(failed(e)),
        }
        crash::point("after removing a file");
        dir::sync(&dir).map_err(|_| not_durable(path))?;
        crash::point("after flushing the folder");
        Ok(())
    }

    /// Makes everything that is visible in a folder durable. A writer can have
    /// been killed between publishing a file and flushing its name. So do this
    /// before you act outside the state folder on what an earlier process wrote.
    pub fn flush(&self, path: &str) -> Result<(), Error> {
        match self.flush_if_there(path)? {
            true => Ok(()),
            false => Err(failed(path, Errno::NOENT)),
        }
    }

    /// The same for a folder that can be missing, which is `false`.
    pub(crate) fn flush_if_there(&self, path: &str) -> Result<bool, Error> {
        let failed = |e| failed(path, e);
        let (mut folders, name) = split(path)?;
        folders.push(name);
        let Some(dir) = self.find(&folders).map_err(failed)? else {
            return Ok(false);
        };
        dir::sync(&dir).map(|()| true).map_err(failed)
    }

    /// The names in one folder, sorted. A missing folder is empty. Names that
    /// Fleet cannot have written, such as temporary files, are left out.
    pub fn list(&self, path: &str) -> Result<Vec<String>, Error> {
        let failed = |e| failed(path, e);
        let (mut folders, name) = split(path)?;
        folders.push(name);
        let Some(dir) = self.find(&folders).map_err(failed)? else {
            return Ok(Vec::new());
        };
        let mut names = Vec::new();
        for entry in fs::Dir::read_from(&dir).map_err(failed)? {
            let entry = entry.map_err(failed)?;
            match entry.file_name().to_str() {
                Ok(name) if is_name(name) => names.push(name.to_owned()),
                _ => {}
            }
        }
        names.sort();
        Ok(names)
    }

    /// Waits until no other holder has this lock. Taking the same lock twice
    /// in one process waits forever.
    pub fn lock(&self, name: &str) -> Result<Lock, Error> {
        self.take_lock(name, FlockOperation::LockExclusive)
    }

    /// Fails with `Busy` if the lock is held.
    pub fn try_lock(&self, name: &str) -> Result<Lock, Error> {
        self.take_lock(name, FlockOperation::NonBlockingLockExclusive)
    }

    /// Refuses a lock with another name or of another state folder.
    fn require(&self, lock: &Lock) -> Result<(), Error> {
        let failed = |e| failed("the lock", e);
        let held = fs::fstat(&lock.file).map_err(failed)?;
        let name = format!(".lock-{STORE_LOCK}");
        match fs::statat(&self.root, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(ours) if (ours.st_dev, ours.st_ino) == (held.st_dev, held.st_ino) => Ok(()),
            Ok(_) | Err(Errno::NOENT) => {
                let message = format!("this needs the lock {STORE_LOCK} of the same state folder");
                Err(Error::new(ErrorCode::Internal, message))
            }
            Err(e) => Err(failed(e)),
        }
    }

    fn take_lock(&self, name: &str, operation: FlockOperation) -> Result<Lock, Error> {
        if !is_name(name) {
            return Err(invalid_path(name));
        }
        let failed = |e| failed(&format!("the lock {name}"), e);
        // The dot keeps lock files out of reach of `replace`. They are never
        // removed: a process that waits for a removed file and one that makes
        // a new file would both get the lock.
        let name_on_disk = format!(".lock-{name}");
        // Not in one call that opens or makes the file: if several processes do
        // that at the same moment, macOS tells some of them it does not exist.
        let file = match dir::make_private(&self.root, &name_on_disk) {
            // Without NONBLOCK, opening a named pipe would wait forever.
            Err(Errno::EXIST) => {
                let flags = OFlags::WRONLY | OFlags::NONBLOCK;
                dir::open(&self.root, &name_on_disk, flags)
            }
            result => result,
        }
        .map_err(failed)?;
        match retry_on_intr(|| fs::flock(&file, operation)) {
            Ok(()) => Ok(Lock { file }),
            Err(Errno::WOULDBLOCK) => {
                let message = format!("another Fleet process holds the lock {name}");
                Err(Error::new(ErrorCode::Busy, message))
            }
            Err(e) => Err(failed(e)),
        }
    }

    fn write(&self, path: &str, bytes: &[u8], flags: RenameFlags) -> Result<(), Error> {
        let failed = |e| failed(path, e);
        let (folders, name) = split(path)?;
        check_size(path, bytes)?;
        let dir = self.make_dirs(&folders).map_err(failed)?;
        if flags.is_empty() {
            // Renaming never follows a link, but it would silently remove one.
            match fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) if !is_file(&stat) => return Err(not_a_file(path)),
                Ok(_) | Err(Errno::NOENT) => {}
                Err(e) => return Err(failed(e)),
            }
        }
        match dir::publish(&dir, name, bytes, dir::PRIVATE_FILE, flags, || Ok(())) {
            Ok(true) => Ok(()),
            Ok(false) => Err(not_durable(path)),
            Err(e) => Err(io_failed(path, e)),
        }
    }

    /// Makes the folder for what this run takes over, and makes sure that it stays.
    pub(crate) fn make_kept(&self, run: &RunId) -> Result<(), Error> {
        let made = self.make_dirs(&["kept", run.as_str()]);
        made.and_then(dir::settle).map_err(|e| failed("kept", e))
    }

    /// The folder with what this run took over, if there is one.
    pub(crate) fn kept(&self, run: &RunId) -> Result<Option<OwnedFd>, Error> {
        let found = self.find(&["kept", run.as_str()]);
        found.map_err(|e| failed(&format!("kept/{run}"), e))
    }

    /// Removes that folder if nothing is in it. One that stays harms nobody.
    pub(crate) fn drop_kept(&self, run: &RunId) {
        if let Ok(Some(kept)) = self.find(&["kept"]) {
            let _ = fs::unlinkat(&kept, run.as_str(), AtFlags::REMOVEDIR);
        }
    }

    /// Opens a folder below the root and makes what is missing.
    fn make_dirs(&self, folders: &[&str]) -> Result<OwnedFd, Errno> {
        let mut dir = dir::descend(&self.root, [])?;
        for folder in folders {
            dir = dir::make_dir(&dir, *folder)?;
        }
        Ok(dir)
    }

    fn find(&self, folders: &[&str]) -> Result<Option<OwnedFd>, Errno> {
        match dir::descend(&self.root, folders.iter().copied()) {
            Err(Errno::NOENT) => Ok(None),
            dir => dir.map(Some),
        }
    }
}

impl Drop for Lock {
    /// Closing the file is not enough if this process is starting another one
    /// at this moment: until that one runs, it has a copy of the descriptor.
    fn drop(&mut self) {
        let _ = fs::flock(&self.file, FlockOperation::Unlock);
    }
}

/// The folder that holds the state folder, and its name in there. Taking the
/// name apart also drops a final slash, which would make the system follow a
/// symbolic link.
fn place(root: &Path) -> Result<(&Path, &OsStr), Error> {
    match (root.is_absolute(), root.parent(), root.file_name()) {
        (true, Some(parent), Some(name)) => Ok((parent, name)),
        _ => {
            let message = format!("the state folder {root:?} is not an absolute path to a folder");
            Err(Error::new(ErrorCode::InvalidValue, message))
        }
    }
}

/// Lowercase only, because macOS sees `A` and `a` as the same file. A dot at
/// the start is reserved for temporary files and locks and rules out `..`.
fn is_name(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && !text.starts_with('.')
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}

/// Separates the folders from the name of the file.
fn split(path: &str) -> Result<(Vec<&str>, &str), Error> {
    let mut parts: Vec<&str> = path.split('/').collect();
    if !parts.iter().all(|part| is_name(part)) {
        return Err(invalid_path(path));
    }
    let name = parts.pop().ok_or_else(|| invalid_path(path))?;
    Ok((parts, name))
}

fn is_file(stat: &fs::Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
}

fn check_size(path: &str, bytes: &[u8]) -> Result<(), Error> {
    if bytes.len() <= MAX_MESSAGE_BYTES {
        return Ok(());
    }
    let message = format!("{path} is larger than {MAX_MESSAGE_BYTES} bytes");
    Err(Error::new(ErrorCode::MessageTooLarge, message))
}

fn invalid_path(path: &str) -> Error {
    let message = format!("{path:?} is not a valid path in the state folder");
    Error::new(ErrorCode::InvalidValue, message)
}

fn not_a_file(path: &str) -> Error {
    let message = format!("{path} is not a regular file");
    Error::new(ErrorCode::UnsafeStorage, message)
}

pub(crate) fn not_durable(what: &str) -> Error {
    let message = format!("the change to {what} may not survive a loss of power");
    Error::new(ErrorCode::NotDurable, message)
}

/// Puts a file of the user in place in one step, outside the state folder,
/// unless `check` refuses it at the last moment.
pub(crate) fn publish(
    path: &Path,
    text: &str,
    mode: Mode,
    flags: RenameFlags,
    check: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    let what = path.display().to_string();
    let (Some(folder), Some(name)) = (path.parent(), path.file_name().and_then(OsStr::to_str))
    else {
        return Err(failed(&what, Errno::INVAL));
    };
    let folder = dir::open_path(folder).map_err(|e| failed(&what, e))?;
    match dir::publish(&folder, name, text.as_bytes(), mode, flags, || {
        check().map_err(io::Error::other)
    }) {
        Ok(true) => Ok(()),
        Ok(false) => Err(not_durable(&what)),
        Err(e) => Err(io_failed(&what, e)),
    }
}

/// A reader can only fail with an `io::Error`, which may carry one of ours.
fn io_failed(what: &str, e: io::Error) -> Error {
    match (Errno::from_io_error(&e), e.downcast::<Error>()) {
        (Some(errno), _) => failed(what, errno),
        (None, Ok(error)) => error,
        (None, Err(e)) => Error::new(ErrorCode::Internal, format!("{what}: {e}")),
    }
}

fn failed(what: &str, e: Errno) -> Error {
    match e {
        Errno::EXIST => Error::new(ErrorCode::AlreadyExists, format!("{what} already exists")),
        // What the system answers when a symbolic link may not be followed.
        Errno::LOOP | Errno::NOTDIR => {
            let message = format!("{what} is, or passes through, a symbolic link or a file");
            Error::new(ErrorCode::UnsafeStorage, message)
        }
        _ => Error::new(ErrorCode::Internal, format!("{what}: {e}")),
    }
}
