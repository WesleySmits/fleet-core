//! The calls into macOS that no safe library covers.
#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::ffi::{CStr, CString, OsStr, OsString, c_int, c_void};
use std::ops::ControlFlow;
use std::os::fd::{AsRawFd as _, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use libc::attrgroup_t;
use rustix::fs::{AtFlags, CWD, Mode, OFlags, fstatfs, getpath, openat, statat, statfs};
use rustix::io::{Errno, retry_on_intr};

use super::entry::{Entry, Kind, device, millis, nanos};
use super::volumes::{Disk, Volume, Whereabouts};
use crate::error::{Error, ErrorCode};

unsafe extern "C" {
    fn setiopolicy_np(kind: c_int, scope: c_int, policy: c_int) -> c_int;
    fn fs_snapshot_list(
        disk: c_int,
        wanted: *mut c_void,
        buffer: *mut c_void,
        size: usize,
        flags: u32,
    ) -> c_int;
}

/// Looking must never download anything. This is for the thread that calls it. If it
/// does not work the scan is still right: [`list`] opens nothing in the cloud.
///
/// A lower priority at the disk is not here on purpose. While something else uses
/// the disk too, a scan then takes ten times as long.
pub fn stay_local() {
    const DATALESS: c_int = 3;
    const THREAD: c_int = 1;
    const NEVER: c_int = 1;
    // SAFETY: this call takes three numbers and touches no memory.
    unsafe {
        setiopolicy_np(DATALESS, THREAD, NEVER);
    }
}

/// Whether macOS lets this program read everywhere. Without that, some folders of
/// the home folder make it ask the user. It never asks about this one.
pub fn may_read_all() -> bool {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
    let place = "/Library/Application Support/com.apple.TCC";
    openat(CWD, place, flags, Mode::empty()).is_ok()
}

const ERROR: attrgroup_t = 0x2000_0000;
const COMMON: attrgroup_t = libc::ATTR_CMN_RETURNED_ATTRS
    | libc::ATTR_CMN_NAME
    | ERROR
    | libc::ATTR_CMN_OBJTYPE
    | libc::ATTR_CMN_MODTIME
    | libc::ATTR_CMN_CHGTIME
    | libc::ATTR_CMN_OWNERID
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID;
/// Not everything has these.
const RIGHTS: attrgroup_t = libc::ATTR_CMN_EXTENDED_SECURITY;
const ADDED: attrgroup_t = libc::ATTR_CMN_ADDEDTIME;
/// The blocks are of all parts of a file, also of a resource fork. The length is only
/// of its contents, as every other program shows it.
const FILE: attrgroup_t =
    libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;
/// Set for something of which only the name is on this disk.
const DATALESS: u32 = 0x4000_0000;
/// Each of these keeps something from being changed or deleted, or needs a permission
/// of the system for it. The last two are `UF_DATAVAULT` and `SF_RESTRICTED`.
const LOCKED: u32 = libc::UF_IMMUTABLE
    | libc::UF_APPEND
    | libc::SF_IMMUTABLE
    | libc::SF_APPEND
    | 0x0010_0000 // SF_NOUNLINK
    | 0x80
    | 0x0008_0000;
/// The number of a folder and a file in the list of types.
const FOLDER: u32 = 2;
const REGULAR: u32 = 1;

pub struct Buffer(Vec<u8>);

impl Default for Buffer {
    fn default() -> Self {
        Self(vec![0; 256 * 1024])
    }
}

/// Fleet deletes only on this, because it proved there that it can be certain.
pub const DELETES_ON: (&str, &str) = ("apfs", "APFS");

/// Tells about everything in a folder, without opening any of it.
pub fn list(
    folder: BorrowedFd<'_>,
    Buffer(buffer): &mut Buffer,
    each: &mut dyn FnMut(Result<Entry<'_>, Errno>) -> ControlFlow<()>,
) -> Result<(), Errno> {
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: COMMON | RIGHTS | ADDED,
        volattr: 0,
        dirattr: libc::ATTR_DIR_MOUNTSTATUS,
        fileattr: FILE,
        // With the option below this group has other attributes than its name says.
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE | libc::ATTR_CMNEXT_EXT_FLAGS,
    };
    let options = libc::FSOPT_PACK_INVAL_ATTRS | libc::FSOPT_ATTR_CMN_EXTENDED;
    loop {
        // SAFETY: `wanted` is the struct that this call reads, and `buffer` has the
        // length that it gets, so nothing is written past it.
        let count = unsafe {
            let wanted: *mut c_void = (&raw mut wanted).cast();
            let into = buffer.as_mut_ptr().cast();
            libc::getattrlistbulk(
                folder.as_raw_fd(),
                wanted,
                into,
                buffer.len(),
                options.into(),
            )
        };
        if count < 0 {
            let error = std::io::Error::last_os_error();
            match Errno::from_io_error(&error) {
                Some(Errno::INTR) => continue,
                error => return Err(error.unwrap_or(Errno::IO)),
            }
        }
        if count == 0 {
            return Ok(());
        }
        let mut left = &buffer[..];
        for _ in 0..count {
            let length = left.first_chunk().map(|bytes| u32::from_ne_bytes(*bytes));
            let length = length.ok_or(Errno::IO)? as usize;
            let (record, next) = left.split_at_checked(length).ok_or(Errno::IO)?;
            left = next;
            let entry = parse(record).ok_or(Errno::IO)?;
            let entry = match entry {
                Found::Entry(entry) => Ok(entry),
                Found::Unknown(name) => ask(folder, name),
                Found::Error(error) => Err(error),
            };
            if each(entry).is_break() {
                return Ok(());
            }
        }
    }
}

enum Found<'a> {
    Entry(Entry<'a>),
    /// This file system does not tell enough this way.
    Unknown(&'a [u8]),
    Error(Errno),
}

/// The slow way, for file systems that are not from Apple.
fn ask<'a>(folder: BorrowedFd<'_>, name: &'a [u8]) -> Result<Entry<'a>, Errno> {
    let stat = statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(Entry::from_stat(name, &stat))
}

/// Takes the values in the order in which the manual of `getattrlist` has them.
struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn bytes<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (value, rest) = self.0.split_first_chunk()?;
        self.0 = rest;
        Some(*value)
    }

    fn short(&mut self) -> Option<u32> {
        self.bytes().map(u32::from_ne_bytes)
    }

    fn long(&mut self) -> Option<u64> {
        self.bytes().map(u64::from_ne_bytes)
    }
}

/// What no clone has too. The private size alone also leaves out what a snapshot holds,
/// so with a snapshot it is zero for everything from before that. A file that never had
/// a clone shares its blocks with nothing else than snapshots.
fn not_in_a_clone(disk_bytes: u64, private: Option<u64>, flags: Option<u64>) -> Option<u64> {
    // `EF_MAY_SHARE_BLOCKS`.
    const MAY_SHARE: u64 = 1;
    match flags {
        Some(flags) if flags & MAY_SHARE == 0 => Some(disk_bytes),
        _ => private,
    }
}

/// `None` if macOS wrote something else than it promises.
fn parse(record: &[u8]) -> Option<Found<'_>> {
    let mut fields = Fields(record.get(4..)?);
    let mut group = || fields.short();
    let [common, _, folder, file, extended] = [group()?, group()?, group()?, group()?, group()?];
    let error = fields.short()?;
    // Where the name is, counted from this field.
    let name = fields.0;
    let (start, length) = (fields.short()? as usize, fields.short()? as usize);
    let name = CStr::from_bytes_until_nul(name.get(start..start.checked_add(length)?)?);
    let name = name.ok()?.to_bytes();
    if common & ERROR != 0 && error != 0 {
        return Some(Found::Error(Errno::from_raw_os_error(error as i32)));
    }
    let kind = fields.short()?;
    let (seconds, nanos_of) = (fields.long()? as i64, fields.long()? as i64);
    let (changed, changed_nanos) = (fields.long()? as i64, fields.long()? as i64);
    let owner = fields.short()?;
    let flags = fields.short()?;
    let _rights = fields.long()?;
    let inode = fields.long()?;
    let (added, added_nanos) = (fields.long()? as i64, fields.long()? as i64);
    let is_folder = kind == FOLDER;
    let (mut mount, mut links, mut sizes) = (0, 1, [0; 2]);
    if is_folder {
        mount = fields.short()?;
    } else {
        links = fields.short()?;
        sizes = [fields.long()?, fields.long()?];
    }
    let (private, sharing) = (fields.long()?, fields.long()?);
    // What this gives says nothing about how much a folder itself takes. On APFS
    // that is nothing, and the walk asks for it when it opens the folder.
    let is_known = COMMON & !common == 0
        && (is_folder && folder & libc::ATTR_DIR_MOUNTSTATUS != 0
            || !is_folder && FILE & !file == 0);
    if !is_known {
        return Some(Found::Unknown(name));
    }
    Some(Found::Entry(Entry {
        name,
        kind: match kind {
            FOLDER => Kind::Folder,
            REGULAR => Kind::File,
            _ => Kind::Other,
        },
        inode,
        links: links.into(),
        disk_bytes: sizes[0],
        apparent_bytes: sizes[1],
        private_bytes: not_in_a_clone(
            sizes[0],
            (extended & libc::ATTR_CMNEXT_PRIVATESIZE != 0).then_some(private),
            (extended & libc::ATTR_CMNEXT_EXT_FLAGS != 0).then_some(sharing),
        ),
        changed_at_ms: millis(seconds, nanos_of),
        is_cloud: flags & DATALESS != 0,
        is_mount: mount != 0,
        owner,
        is_locked: flags & LOCKED != 0,
        has_rights: common & RIGHTS != 0,
        written: nanos(seconds, nanos_of),
        touched: nanos(changed, changed_nanos),
        born: 0,
        added_at_ms: (common & ADDED != 0).then(|| millis(added, added_nanos)),
    }))
}

/// [`list`] tells all of it here.
pub fn complete<'a>(_: BorrowedFd<'_>, entry: Entry<'a>) -> Result<Entry<'a>, Errno> {
    Ok(entry)
}

/// What is there now by this name, and the number of its disk.
pub fn look_at<'a>(folder: BorrowedFd<'_>, name: &'a OsStr) -> Result<(u64, Entry<'a>), Errno> {
    let stat = statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok((device(&stat), Entry::from_stat(name.as_bytes(), &stat)))
}

/// Opens a folder in this one, and not what a link leads to.
pub fn open_in(folder: BorrowedFd<'_>, name: &OsStr) -> Result<OwnedFd, Errno> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    retry_on_intr(|| openat(folder, name, flags, Mode::empty()))
}

/// Whether something is mounted over this folder.
pub fn is_mount(folder: &Path) -> bool {
    let around = folder.parent().unwrap_or(folder);
    let disk = |path| statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW).map(|stat| device(&stat));
    disk(folder).is_ok_and(|own| disk(around).is_ok_and(|around| own != around))
}

/// The folder in which everything of the disk of this folder is.
pub fn disk_of(folder: &Path) -> Option<PathBuf> {
    Some(text(&statfs(folder).ok()?.f_mntonname).into())
}

/// Opens a folder by its whole path, and follows no link in any part of it.
pub fn open_exactly(path: &Path) -> Result<OwnedFd, Errno> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW_ANY | OFlags::CLOEXEC;
    retry_on_intr(|| openat(CWD, path, flags, Mode::empty()))
}

/// Whether macOS lets this user delete it from this folder. Nothing is tried.
pub fn may_delete(above: BorrowedFd<'_>, name: &OsStr) -> bool {
    // `_DELETE_OK`, which looks at the rights and flags of both.
    const DELETE: c_int = 1 << 12;
    let Ok(name) = CString::new(name.as_bytes()) else {
        return false;
    };
    // SAFETY: the name ends with a zero byte, and the call only reads it.
    unsafe {
        let how = libc::AT_EACCESS | libc::AT_SYMLINK_NOFOLLOW;
        libc::faccessat(above.as_raw_fd(), name.as_ptr(), DELETE, how) == 0
    }
}

/// Where this folder is now, also if it was moved after it was opened.
pub fn path_of(folder: BorrowedFd<'_>) -> Result<PathBuf, Errno> {
    let path = getpath(folder)?;
    Ok(OsString::from_vec(path.into_bytes()).into())
}

pub fn disk(folder: BorrowedFd<'_>) -> Result<Disk, Errno> {
    let stat = fstatfs(folder)?;
    let at = text(&stat.f_mntonname);
    Ok(Disk {
        id: id_of(&at)?,
        kind: text(&stat.f_fstypename),
        is_read_only: stat.f_flags & libc::MNT_RDONLY as u32 != 0,
        path: at,
        doubt: None,
    })
}

/// The ID that a disk got when it was made. It stays when the disk is connected again.
fn id_of(at: &str) -> Result<String, Errno> {
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let at = CString::new(at).map_err(|_| Errno::INVAL)?;
    // The length of the answer comes first.
    let mut answer = [0_u8; 4 + 16];
    // SAFETY: the path ends with a zero byte, and the call writes at most as much as
    // fits in the answer.
    let result = unsafe {
        libc::getattrlist(
            at.as_ptr(),
            (&raw mut wanted).cast(),
            answer.as_mut_ptr().cast(),
            answer.len(),
            0,
        )
    };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        return Err(Errno::from_io_error(&error).unwrap_or(Errno::IO));
    }
    if answer[..4] != (answer.len() as u32).to_ne_bytes() {
        return Err(Errno::NOTSUP);
    }
    Ok(answer[4..].iter().map(|b| format!("{b:02x}")).collect())
}

/// The number that the disk with this ID has now. `None` if it is not connected.
/// `before` is its number when somebody looked last: a snapshot of a disk has the same
/// ID, so with more than one only that one is certain.
pub fn device_of(id: &str, before: u64) -> Result<Option<u64>, Errno> {
    let mut devices = BTreeSet::new();
    for one in mounted()? {
        if text(&one.f_fstypename) != "apfs" {
            continue;
        }
        let at = text(&one.f_mntonname);
        // One of the others says nothing about this one.
        if id_of(&at).is_ok_and(|other| other == id) {
            devices.insert(device(&statat(CWD, &*at, AtFlags::SYMLINK_NOFOLLOW)?));
        }
    }
    match devices.len() {
        _ if devices.contains(&before) => Ok(Some(before)),
        0 | 1 => Ok(devices.pop_first()),
        _ => Err(Errno::MLINK),
    }
}

/// Whether something with this number is on the disk, whatever its path is now. APFS
/// never uses a number again.
pub fn whereabouts(device: u64, inode: u64, _: &Path, _: bool) -> Result<Whereabouts, Errno> {
    let path = format!("/.vol/{device}/{inode}");
    match statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(Whereabouts::There),
        Err(Errno::NOENT) => Ok(Whereabouts::Gone),
        Err(e) => Err(e),
    }
}

/// Nobody has to know this from a folder that is open, because [`whereabouts`] tells it.
pub fn is_deleted(_: BorrowedFd<'_>) -> Result<bool, Errno> {
    Ok(true)
}

/// Those of the disk that a folder is on.
pub fn snapshots_on(disk: &Disk) -> Option<u64> {
    snapshots(std::iter::once(Path::new(&disk.path)))
}

/// Of all disks with these folders together.
pub fn snapshots<'a>(folders: impl Iterator<Item = &'a Path>) -> Option<u64> {
    let mut disks = BTreeSet::new();
    for folder in folders {
        let at = statfs(folder).ok()?.f_mntonname;
        disks.insert(at.map(|byte| byte as u8));
    }
    disks.iter().map(|at| snapshots_of(at)).sum()
}

/// `at` is where the disk is mounted, with a zero byte after it.
fn snapshots_of(at: &[u8]) -> Option<u64> {
    let at = CStr::from_bytes_until_nul(at).ok()?;
    let disk = openat(CWD, at, OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty()).ok()?;
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_NAME,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buffer = vec![0_u8; 16 * 1024];
    let mut all = 0;
    loop {
        // SAFETY: both live longer than the call, which writes at most as much as
        // fits in the buffer. It goes on where the last call with this file ended.
        let count = unsafe {
            fs_snapshot_list(
                disk.as_raw_fd(),
                (&raw mut wanted).cast(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                0,
            )
        };
        match u64::try_from(count).ok()? {
            0 => return Some(all),
            more => all += more,
        }
    }
}

fn mounted() -> Result<Vec<libc::statfs>, Errno> {
    // SAFETY: without a place to write to it only counts.
    let count = unsafe { libc::getfsstat(null_mut(), 0, libc::MNT_NOWAIT) };
    // Something can be mounted in between.
    let most = usize::try_from(count).unwrap_or(0) + 8;
    let mut all = Vec::<libc::statfs>::with_capacity(most);
    let bytes = (most * size_of::<libc::statfs>()) as c_int;
    // SAFETY: there is room for `bytes`. The call says how many it wrote, and that
    // is never more than fits.
    let count = unsafe {
        let count = libc::getfsstat(all.as_mut_ptr(), bytes, libc::MNT_NOWAIT);
        all.set_len(usize::try_from(count).unwrap_or(0).min(most));
        count
    };
    if count < 0 {
        let error = std::io::Error::last_os_error();
        return Err(Errno::from_io_error(&error).unwrap_or(Errno::IO));
    }
    Ok(all)
}

/// What is mounted, except what the system keeps out of sight.
pub fn volumes() -> Result<Vec<Volume>, Error> {
    let all = mounted().map_err(|e| {
        let message = format!("macOS does not say which volumes there are: {e}");
        Error::new(ErrorCode::Internal, message)
    })?;
    let hidden = libc::MNT_DONTBROWSE as u32;
    let shown = all.iter().filter(|one| one.f_flags & hidden == 0);
    let volume = |one: &libc::statfs| {
        Volume::new(
            &text(&one.f_mntonname),
            &text(&one.f_fstypename),
            one.f_flags & libc::MNT_RDONLY as u32 != 0,
            [one.f_blocks, one.f_bavail].map(|blocks| blocks.saturating_mul(one.f_bsize.into())),
        )
    };
    Ok(shown.filter_map(volume).collect())
}

fn text(field: &[libc::c_char]) -> String {
    let bytes = field.iter().take_while(|c| **c != 0).map(|c| *c as u8);
    String::from_utf8_lossy(&bytes.collect::<Vec<_>>()).into_owned()
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd as _;

    use super::*;

    #[test]
    fn what_only_a_snapshot_holds_is_not_told_as_shared_with_a_clone() {
        // Never cloned, and a snapshot has all of it.
        assert_eq!(not_in_a_clone(100, Some(0), Some(0)), Some(100));
        // Another flag says nothing about clones.
        assert_eq!(not_in_a_clone(100, Some(0), Some(2)), Some(100));
        // With a clone nobody can tell which of the two has it.
        assert_eq!(not_in_a_clone(100, Some(0), Some(0x43)), Some(0));
        assert_eq!(not_in_a_clone(100, Some(30), Some(1)), Some(30));
        // Without the flags there is only the private size, if there is one.
        assert_eq!(not_in_a_clone(100, Some(0), None), Some(0));
        assert_eq!(not_in_a_clone(100, None, None), None);
        assert_eq!(not_in_a_clone(100, None, Some(1)), None);
    }

    /// Reads the flags as macOS gives them, in the place where they are in a record.
    #[test]
    fn a_file_has_a_clone_only_if_somebody_made_one() {
        let folder = tempfile::tempdir().unwrap();
        let [alone, from, to] = ["alone", "from", "to"].map(|name| folder.path().join(name));
        for path in [&alone, &from] {
            let file = std::fs::File::create(path).unwrap();
            std::io::Write::write_all(&mut &file, &[7; 1 << 20]).unwrap();
            file.sync_all().unwrap();
        }
        let copied = std::process::Command::new("/bin/cp")
            .arg("-c")
            .args([&from, &to])
            .status();
        assert!(copied.unwrap().success());
        let opened = open_exactly(&folder.path().canonicalize().unwrap()).unwrap();
        let mut shared = std::collections::BTreeMap::new();
        list(opened.as_fd(), &mut Buffer::default(), &mut |entry| {
            let entry = entry.unwrap();
            let name = String::from_utf8_lossy(entry.name).into_owned();
            shared.insert(name, (entry.disk_bytes, entry.total().shared_bytes));
            ControlFlow::Continue(())
        })
        .unwrap();
        assert_eq!(shared["alone"], (1 << 20, Some(0)));
        assert_eq!(shared["from"], (1 << 20, Some(1 << 20)));
        assert_eq!(shared["to"], (1 << 20, Some(1 << 20)));
    }
}
