//! The same from Linux. It does not tell which blocks a file shares.

use std::ffi::OsStr;
use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};

use rustix::fs::{
    AtFlags, FileType, RawDir, StatxAttributes, StatxFlags, fstat, major, minor, statvfs, statx,
};
use rustix::io::Errno;

use super::entry::{Entry, Kind, millis, nanos};
use super::volumes::{Disk, Volume, mounted};
use crate::error::{Error, ErrorCode};

/// Linux downloads nothing by itself and has no permission dialogs.
pub fn stay_local() {}

pub fn may_read_all() -> bool {
    true
}

pub struct Buffer(Vec<MaybeUninit<u8>>);

impl Default for Buffer {
    fn default() -> Self {
        Self(vec![MaybeUninit::uninit(); 64 * 1024])
    }
}

/// Tells about everything in a folder, without opening any of it.
pub fn list(
    folder: BorrowedFd<'_>,
    Buffer(buffer): &mut Buffer,
    each: &mut dyn FnMut(Result<Entry<'_>, Errno>) -> ControlFlow<()>,
) -> Result<(), Errno> {
    let device = fstat(folder)?.st_dev;
    let device = (major(device), minor(device));
    let mut names = RawDir::new(folder, buffer);
    while let Some(found) = names.next() {
        let found = found?;
        let name = found.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        // Without this last flag, looking at a place could mount something there.
        let flags = AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT;
        let entry = statx(folder, name, flags, StatxFlags::BASIC_STATS).map(|stat| {
            let kind = match FileType::from_raw_mode(stat.stx_mode.into()) {
                FileType::Directory => Kind::Folder,
                FileType::RegularFile => Kind::File,
                _ => Kind::Other,
            };
            Entry {
                name: name.to_bytes(),
                kind,
                inode: stat.stx_ino,
                links: stat.stx_nlink.into(),
                disk_bytes: stat.stx_blocks * 512,
                apparent_bytes: stat.stx_size,
                private_bytes: None,
                changed_at_ms: millis(stat.stx_mtime.tv_sec, stat.stx_mtime.tv_nsec.into()),
                is_cloud: false,
                is_mount: (stat.stx_dev_major, stat.stx_dev_minor) != device
                    || stat.stx_attributes.contains(StatxAttributes::MOUNT_ROOT),
                owner: stat.stx_uid,
                is_locked: stat
                    .stx_attributes
                    .intersects(StatxAttributes::IMMUTABLE | StatxAttributes::APPEND),
                has_rights: true,
                written: nanos(stat.stx_mtime.tv_sec, stat.stx_mtime.tv_nsec.into()),
                touched: nanos(stat.stx_ctime.tv_sec, stat.stx_ctime.tv_nsec.into()),
                added_at_ms: None,
            }
        });
        if each(entry).is_break() {
            return Ok(());
        }
    }
    Ok(())
}

/// There every folder above another one is on the same disk, or it is where that
/// disk begins.
pub fn disk_of(_: &Path) -> Option<PathBuf> {
    None
}

/// Nothing is deleted there yet, so this is never asked. `ENOSYS` says so.
pub fn open_exactly(_: &Path) -> Result<OwnedFd, Errno> {
    Err(Errno::NOSYS)
}

pub fn may_delete(_: BorrowedFd<'_>, _: &OsStr) -> bool {
    false
}

pub fn path_of(_: BorrowedFd<'_>) -> Result<PathBuf, Errno> {
    Err(Errno::NOSYS)
}

pub fn disk(_: BorrowedFd<'_>) -> Result<Disk, Errno> {
    Err(Errno::NOSYS)
}

pub fn device_of(_: &str, _: u64) -> Result<Option<u64>, Errno> {
    Err(Errno::NOSYS)
}

pub fn is_there(_: u64, _: u64) -> Result<bool, Errno> {
    Err(Errno::NOSYS)
}

/// Each file system has its own way, or none.
pub fn snapshots<'a>(_: impl Iterator<Item = &'a Path>) -> Option<u64> {
    None
}

pub fn volumes() -> Result<Vec<Volume>, Error> {
    let path = "/proc/self/mountinfo";
    let text = std::fs::read(path)
        .map_err(|e| Error::new(ErrorCode::Unreadable, format!("{path}: {e}")))?;
    let volume = |one: &super::volumes::Mount| {
        // One that is gone already, or that nobody may see, has no numbers.
        let space = statvfs(&*one.path).ok()?;
        let bytes = [space.f_blocks, space.f_bavail];
        let bytes = bytes.map(|blocks| blocks.saturating_mul(space.f_frsize));
        Volume::new(&one.path, &one.kind, one.is_read_only, bytes)
    };
    Ok(mounted(&String::from_utf8_lossy(&text))
        .iter()
        .filter_map(volume)
        .collect())
}
