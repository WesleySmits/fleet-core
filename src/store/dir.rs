//! The steps that storage is built from, each relative to an open folder.
//! Working from descriptors means that nobody can swap a folder in between.

use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

use rustix::fs::{self, AtFlags, CWD, FileType, Mode, OFlags, RenameFlags};
use rustix::io::{Errno, Result, retry_on_intr};
use rustix::path::Arg;

use crate::crash;

pub const PRIVATE_FILE: Mode = Mode::RUSR.union(Mode::WUSR);
const PRIVATE_DIR: Mode = Mode::RWXU;

/// Opens a file or folder and refuses a symbolic link in its place.
pub fn open(dir: impl AsFd, name: impl Arg + Copy, flags: OFlags) -> Result<OwnedFd> {
    let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    retry_on_intr(|| fs::openat(&dir, name, flags, PRIVATE_FILE))
}

/// Opens a folder some levels down and follows no symbolic link on the way.
pub fn descend<'a>(dir: impl AsFd, folders: impl IntoIterator<Item = &'a str>) -> Result<OwnedFd> {
    let mut dir = open(dir, ".", OFlags::DIRECTORY)?;
    for folder in folders {
        dir = open(&dir, folder, OFlags::DIRECTORY)?;
    }
    Ok(dir)
}

/// Makes a private file and opens it for writing. Fails if the name is taken.
pub fn make_private(dir: impl AsFd, name: &str) -> Result<OwnedFd> {
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY;
    let file = open(dir, name, flags)?;
    // The umask can only take permissions away, but it may take ours.
    fs::fchmod(&file, PRIVATE_FILE)?;
    Ok(file)
}

/// Opens a folder and makes it if it is missing.
pub fn make_dir(dir: impl AsFd, name: impl Arg + Copy) -> Result<OwnedFd> {
    match open(&dir, name, OFlags::DIRECTORY) {
        Err(Errno::NOENT) => {}
        result => return result,
    }
    settle(&dir)?;
    crash::point("before making a folder");
    let is_new = match fs::mkdirat(&dir, name, PRIVATE_DIR) {
        Ok(()) => true,
        // Another process was first.
        Err(Errno::EXIST) => false,
        Err(e) => return Err(e),
    };
    crash::point("after making a folder");
    let folder = match open(&dir, name, OFlags::DIRECTORY) {
        // Only with a umask that takes permissions from the user too. This call
        // would follow a link, so it is not the normal way.
        Err(Errno::ACCESS) if is_new => {
            fs::chmodat(&dir, name, PRIVATE_DIR, AtFlags::empty())?;
            open(&dir, name, OFlags::DIRECTORY)?
        }
        result => result?,
    };
    if is_new {
        fs::fchmod(&folder, PRIVATE_DIR)?;
    }
    Ok(folder)
}

/// Opens a folder outside the root. It and the folders above it may be
/// symbolic links: they belong to the user.
pub fn open_path(path: &Path) -> Result<OwnedFd> {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
    retry_on_intr(|| fs::openat(CWD, path, flags, Mode::empty()))
}

/// Like `make_dir` for a whole path outside the root. Existing folders keep
/// their permissions.
pub fn make_path(path: &Path) -> Result<OwnedFd> {
    match open_path(path) {
        Err(Errno::NOENT) => {}
        result => return result,
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => make_dir(make_path(parent)?, name),
        _ => Err(Errno::NOENT),
    }
}

/// Makes the folder itself durable, before anything is put in it.
///
/// Flushing right after making a folder is not enough: a process can be killed
/// in between, and the next one finds the folder and cannot tell. This order
/// guarantees that a folder with contents is durable, and so are all above it.
pub fn settle(dir: impl AsFd) -> Result<()> {
    let flushed = open(dir, "..", OFlags::DIRECTORY).and_then(sync);
    match flushed {
        // Fleet cannot have made a folder in a place it may not read or that
        // cannot be written, such as the parent of a home folder or mount.
        Err(Errno::ACCESS | Errno::PERM | Errno::ROFS | Errno::INVAL) => Ok(()),
        result => result,
    }
}

/// Waits until the contents are on the disk itself. On macOS `fsync` alone
/// only hands them to the disk, which may lose them with the power.
pub fn sync(file: impl AsFd) -> Result<()> {
    if crash::flush_fails() {
        return Err(Errno::IO);
    }
    if crash::skips_flushes() {
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    match retry_on_intr(|| fs::fcntl_fullfsync(&file)) {
        Err(Errno::NOTSUP | Errno::NOTTY | Errno::INVAL) => {}
        result => return result,
    }
    retry_on_intr(|| fs::fsync(&file))
}

/// Gives something to the disk. What [`sync`] does on the same disk after this makes
/// it last too. For many files at once, because this is much faster on a Mac.
pub fn hand_over(file: impl AsFd) -> Result<()> {
    match crash::skips_flushes() {
        true => Ok(()),
        false => retry_on_intr(|| fs::fsync(&file)),
    }
}

/// Puts a complete file in place in one step, or changes nothing. An error from
/// `input` or `check` means that nothing is put in place. `check` comes directly
/// before that step. Returns whether the result is known to be durable.
pub fn publish(
    dir: &OwnedFd,
    name: &str,
    input: impl Read,
    mode: Mode,
    flags: RenameFlags,
    check: impl FnOnce() -> io::Result<()>,
) -> io::Result<bool> {
    settle(dir)?;
    crash::point("before making a temporary file");
    let (temporary, file) = make_temporary(dir)?;
    let filled = fs::fchmod(&file, mode).map_err(io::Error::from);
    let published = filled.and_then(|()| fill(&file, input)).and_then(|()| {
        crash::point("before publishing");
        check()?;
        Ok(fs::renameat_with(dir, &temporary, dir, name, flags)?)
    });
    if let Err(e) = published {
        // A failure here only leaves a file that nobody reads.
        let _ = fs::unlinkat(dir, &temporary, AtFlags::empty());
        return Err(e);
    }
    crash::point("after publishing");
    let durable = sync(dir).is_ok();
    crash::point("after flushing the folder");
    Ok(durable)
}

/// Writes everything that `input` gives to a new file and flushes it.
pub fn fill(file: &OwnedFd, mut input: impl Read) -> io::Result<()> {
    let mut file = File::from(file.try_clone()?);
    crash::point("after making a temporary file");
    // In parts, so that a test can also stop halfway.
    let mut part = vec![0; 64 * 1024];
    loop {
        match input.read(&mut part) {
            Ok(0) => return Ok(sync(&file)?),
            Ok(n) => file.write_all(&part[..n])?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
        crash::point("after writing a part");
    }
}

/// Removes a file, a link or a folder with everything in it. A link is removed
/// itself and never followed. Something that is already gone is fine.
pub fn remove_all(dir: impl AsFd, name: impl Arg + Copy) -> Result<()> {
    let is_folder = match fs::statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(()),
        stat => FileType::from_raw_mode(stat?.st_mode) == FileType::Directory,
    };
    let mut flags = AtFlags::empty();
    if is_folder {
        flags = AtFlags::REMOVEDIR;
        let folder = open(&dir, name, OFlags::DIRECTORY)?;
        // The folders of a release that was being built are read-only.
        fs::fchmod(&folder, PRIVATE_DIR)?;
        for entry in names(&folder)? {
            remove_all(&folder, entry.as_c_str())?;
        }
    }
    crash::point("before removing");
    fs::unlinkat(&dir, name, flags)?;
    crash::point("after removing");
    Ok(())
}

/// Everything in a folder, in no particular order.
pub fn names(dir: impl AsFd) -> Result<Vec<CString>> {
    let mut names = Vec::new();
    for entry in fs::Dir::read_from(dir)? {
        let name = entry?.file_name().to_owned();
        if !matches!(name.to_bytes(), b"." | b"..") {
            names.push(name);
        }
    }
    Ok(names)
}

/// The process number keeps running processes apart. `EXCL` guarantees it: a
/// file left by an earlier process with the same number is skipped, not used.
fn make_temporary(dir: &OwnedFd) -> Result<(String, OwnedFd)> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!(".tmp-{}-{number}", std::process::id());
        match make_private(dir, &name) {
            Err(Errno::EXIST) => {}
            result => return Ok((name, result?)),
        }
    }
}
