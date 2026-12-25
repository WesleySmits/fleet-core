//! The same from Linux. It does not tell which blocks a file shares.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::os::fd::{AsRawFd as _, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use rustix::fs::{
    Access, AtFlags, CWD, FileType, Mode, OFlags, RawDir, ResolveFlags, Statx, StatxAttributes,
    StatxFlags, accessat, fstat, fstatvfs, lgetxattr, major, makedev, minor, openat2, readlinkat,
    statat, statvfs, statx,
};
use rustix::io::{Errno, retry_on_intr};

use super::entry::{Entry, Kind, device, millis, nanos};
use super::volumes::{Disk, Mount, Volume, Whereabouts, mounted, mounts};
use crate::error::{Error, ErrorCode};

/// Fleet deletes only on this, because it proved there that it can be certain. It is also
/// the kind of nearly every Ubuntu, and no two files share a block on it.
pub const DELETES_ON: (&str, &str) = ("ext4", "ext4");

const MOUNTS: &str = "/proc/self/mountinfo";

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
        let entry = ask(folder, name).map(|stat| {
            let mut entry = entry(name.to_bytes(), &stat);
            entry.is_mount |= (stat.stx_dev_major, stat.stx_dev_minor) != device;
            entry
        });
        if each(entry).is_break() {
            return Ok(());
        }
    }
    Ok(())
}

fn ask(folder: BorrowedFd<'_>, name: impl rustix::path::Arg) -> Result<Statx, Errno> {
    // Without this last flag, looking at a place could mount something there.
    let flags = AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT;
    statx(
        folder,
        name,
        flags,
        StatxFlags::BASIC_STATS | StatxFlags::BTIME,
    )
}

fn entry<'a>(name: &'a [u8], stat: &Statx) -> Entry<'a> {
    let is_known = stat.stx_mask & StatxFlags::BTIME.bits() != 0;
    let born = nanos(stat.stx_btime.tv_sec, stat.stx_btime.tv_nsec.into());
    Entry {
        name,
        kind: match FileType::from_raw_mode(stat.stx_mode.into()) {
            FileType::Directory => Kind::Folder,
            FileType::RegularFile => Kind::File,
            _ => Kind::Other,
        },
        inode: stat.stx_ino,
        links: stat.stx_nlink.into(),
        disk_bytes: stat.stx_blocks * 512,
        apparent_bytes: stat.stx_size,
        private_bytes: None,
        changed_at_ms: millis(stat.stx_mtime.tv_sec, stat.stx_mtime.tv_nsec.into()),
        is_cloud: false,
        is_mount: stat.stx_attributes.contains(StatxAttributes::MOUNT_ROOT),
        owner: stat.stx_uid,
        is_locked: stat
            .stx_attributes
            .intersects(StatxAttributes::IMMUTABLE | StatxAttributes::APPEND),
        has_rights: true,
        written: nanos(stat.stx_mtime.tv_sec, stat.stx_mtime.tv_nsec.into()),
        touched: nanos(stat.stx_ctime.tv_sec, stat.stx_ctime.tv_nsec.into()),
        born: if is_known { born } else { 0 },
        added_at_ms: None,
    }
}

/// What [`list`] leaves out, because only whoever deletes needs it and it costs a call for
/// each file. This is only for the disks of [`DELETES_ON`].
pub fn complete<'a>(folder: BorrowedFd<'_>, entry: Entry<'a>) -> Result<Entry<'a>, Errno> {
    // Its number is used again when it is gone, so without this nobody can know it.
    if entry.born == 0 {
        return Err(Errno::NOTSUP);
    }
    let path = Path::new("/proc/self/fd")
        .join(folder.as_raw_fd().to_string())
        .join(OsStr::from_bytes(entry.name));
    // Its size does not matter, so there is no room for it.
    let has = |name| match lgetxattr(&*path, name, &mut [0_u8; 0]) {
        Ok(_) | Err(Errno::RANGE) => Ok(true),
        Err(Errno::NODATA | Errno::NOTSUP) => Ok(false),
        Err(e) => Err(e),
    };
    let has_rights = entry.kind != Kind::Other && has("system.posix_acl_access")?
        || entry.kind == Kind::Folder && has("system.posix_acl_default")?;
    Ok(Entry {
        has_rights,
        private_bytes: Some(entry.disk_bytes),
        // Linux keeps no moment for this. But no name can come without changing this one.
        added_at_ms: Some(entry.touched_at_ms()),
        ..entry
    })
}

/// What is there now by this name, and the number of its disk.
pub fn look_at<'a>(folder: BorrowedFd<'_>, name: &'a OsStr) -> Result<(u64, Entry<'a>), Errno> {
    let stat = ask(folder, name)?;
    let device = makedev(stat.stx_dev_major, stat.stx_dev_minor);
    Ok((device, entry(name.as_bytes(), &stat)))
}

/// The ID of the mount that this leads to, if the system tells it, and the number of its
/// disk as [`Mount`] has it. It does not ask the disk itself, which can be one that is gone.
pub fn mount_of(link: &Path) -> Result<(Option<u64>, String), Errno> {
    let wanted = StatxFlags::TYPE | StatxFlags::MNT_ID;
    let stat = statx(CWD, link, AtFlags::STATX_DONT_SYNC, wanted)?;
    let is_told = stat.stx_mask & StatxFlags::MNT_ID.bits() != 0;
    let device = format!("{}:{}", stat.stx_dev_major, stat.stx_dev_minor);
    Ok((is_told.then_some(stat.stx_mnt_id), device))
}

/// Whether something is mounted over this folder, also if that is on the same disk.
pub fn is_mount(folder: &Path) -> bool {
    ask(CWD, folder).is_ok_and(|stat| entry(b"", &stat).is_mount)
}

/// There every folder above another one is on the same disk, or it is where that
/// disk begins.
pub fn disk_of(_: &Path) -> Option<PathBuf> {
    None
}

/// Opens a folder by its whole path, and follows no link in any part of it.
pub fn open_exactly(path: &Path) -> Result<OwnedFd, Errno> {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
    let resolve = ResolveFlags::NO_SYMLINKS;
    retry_on_intr(|| openat2(CWD, path, flags, Mode::empty(), resolve))
}

/// Opens a folder in this one, and not what a link leads to or what is mounted there.
pub fn open_in(folder: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Errno> {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
    let resolve = ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV | ResolveFlags::BENEATH;
    retry_on_intr(|| openat2(folder, name, flags, Mode::empty(), resolve))
}

/// Whether this user can delete something of its own from this folder. Nothing is tried.
pub fn may_delete(above: BorrowedFd<'_>, _: &OsStr) -> bool {
    let is_locked = ask(above, ".").map(|stat| entry(b"", &stat).is_locked);
    let wanted = Access::WRITE_OK | Access::EXEC_OK;
    is_locked == Ok(false) && accessat(above, ".", wanted, AtFlags::EACCESS).is_ok()
}

/// Where this folder is now, also if it was moved after it was opened.
pub fn path_of(folder: BorrowedFd<'_>) -> Result<PathBuf, Errno> {
    if is_deleted(folder)? {
        return Err(Errno::NOENT);
    }
    let path = format!("/proc/self/fd/{}", folder.as_raw_fd());
    let path = readlinkat(CWD, path, Vec::new())?;
    Ok(OsString::from_vec(path.into_bytes()).into())
}

/// Whether nobody can come in this folder any more, wherever it went.
pub fn is_deleted(folder: BorrowedFd<'_>) -> Result<bool, Errno> {
    Ok(fstat(folder)?.st_nlink == 0)
}

fn read_mounts() -> Result<Vec<Mount>, Errno> {
    let text = std::fs::read(MOUNTS).map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO));
    Ok(mounts(&text?))
}

pub fn disk(folder: BorrowedFd<'_>) -> Result<Disk, Errno> {
    let wanted = StatxFlags::BASIC_STATS | StatxFlags::BTIME | StatxFlags::MNT_ID;
    let stat = statx(folder, "", AtFlags::EMPTY_PATH, wanted)?;
    let is_told = |flag: StatxFlags| stat.stx_mask & flag.bits() != 0;
    if !is_told(StatxFlags::MNT_ID) {
        return Err(Errno::NOTSUP);
    }
    let all = read_mounts()?;
    let own = all.iter().find(|one| one.id == stat.stx_mnt_id);
    let own = own.ok_or(Errno::NOENT)?;
    let knows_mounts = stat
        .stx_attributes_mask
        .contains(StatxAttributes::MOUNT_ROOT);
    let doubt = if !is_told(StatxFlags::BTIME) || !knows_mounts {
        Some("its disk or this version of Linux does not tell enough about each file".into())
    } else if own.root != Path::new("/") {
        // Whoever looks there sees it by another path, which was not asked for.
        Some("its path leads over a folder that is mounted at a second place".into())
    } else {
        let path = path_of(folder)?;
        let below = path.strip_prefix(&own.path).map_err(|_| Errno::NOENT)?;
        let inner = Path::new("/").join(below);
        // All of it, a part of it, or something around it.
        let mut others = all
            .iter()
            .filter(|one| one.device == own.device && one.id != own.id);
        let other = others.find(|one| one.root.starts_with(&inner) || inner.starts_with(&one.root));
        other.map(|one| format!("it is also mounted at {}", one.path.display()))
    };
    Ok(Disk {
        id: format!("{:016x}", fstatvfs(folder)?.f_fsid),
        kind: own.kind.clone(),
        is_read_only: own.is_read_only,
        path: own.path.to_string_lossy().into_owned(),
        doubt,
    })
}

/// The number that the disk with this ID has now. `None` if it is not connected. ext4 makes
/// this ID from the one that it got when it was made, so a copy of a whole disk has the
/// same. `before` is its number when somebody looked last: with more than one only that one
/// is certain.
pub fn device_of(id: &str, before: u64) -> Result<Option<u64>, Errno> {
    let mut devices = BTreeSet::new();
    for one in read_mounts()? {
        // One of the others says nothing about this one.
        if one.kind != DELETES_ON.0
            || !statvfs(&*one.path).is_ok_and(|other| format!("{:016x}", other.f_fsid) == id)
        {
            continue;
        }
        devices.insert(device(&statat(CWD, &*one.path, AtFlags::SYMLINK_NOFOLLOW)?));
    }
    match devices.len() {
        _ if devices.contains(&before) => Ok(Some(before)),
        0 | 1 => Ok(devices.pop_first()),
        _ => Err(Errno::MLINK),
    }
}

/// Whether the folder with this number is still at its path. ext4 uses a number again, and
/// nobody but root can look for one. So without the folder itself nothing is certain, unless
/// somebody proved with [`is_deleted`] that it was deleted. A new folder can have its number.
pub fn whereabouts(
    device_of_it: u64,
    inode: u64,
    path: &Path,
    was_deleted: bool,
) -> Result<Whereabouts, Errno> {
    if was_deleted {
        return Ok(Whereabouts::Gone);
    }
    match statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if (device(&stat), stat.st_ino) == (device_of_it, inode) => Ok(Whereabouts::There),
        Ok(_) | Err(Errno::NOENT | Errno::NOTDIR) => Ok(Whereabouts::Unknown),
        Err(e) => Err(e),
    }
}

/// ext4 has none. What is below it can have some, but then the space on this disk still
/// becomes free.
pub fn snapshots_on(_: &Disk) -> Option<u64> {
    Some(0)
}

/// Each file system has its own way, or none.
pub fn snapshots<'a>(_: impl Iterator<Item = &'a Path>) -> Option<u64> {
    None
}

pub fn volumes() -> Result<Vec<Volume>, Error> {
    let text = std::fs::read(MOUNTS)
        .map_err(|e| Error::new(ErrorCode::Unreadable, format!("{MOUNTS}: {e}")))?;
    let volume = |one: &Mount| {
        // One that is gone already, or that nobody may see, has no numbers.
        let space = statvfs(&*one.path).ok()?;
        let bytes = [space.f_blocks, space.f_bavail];
        let bytes = bytes.map(|blocks| blocks.saturating_mul(space.f_frsize));
        Volume::new(
            &one.path.to_string_lossy(),
            &one.kind,
            one.is_read_only,
            bytes,
        )
    };
    Ok(mounted(&text).iter().filter_map(volume).collect())
}
