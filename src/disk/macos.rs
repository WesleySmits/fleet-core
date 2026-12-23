//! The calls into macOS that no safe library covers.
#![allow(unsafe_code)]

use std::collections::BTreeSet;
use std::ffi::{CStr, c_int, c_void};
use std::ops::ControlFlow;
use std::os::fd::{AsRawFd as _, BorrowedFd};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use libc::attrgroup_t;
use rustix::fs::{AtFlags, CWD, Mode, OFlags, openat, statat, statfs};
use rustix::io::Errno;

use super::entry::{Entry, Kind, millis};
use super::volumes::Volume;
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
    | libc::ATTR_CMN_FLAGS
    | libc::ATTR_CMN_FILEID;
/// The blocks are of all parts of a file, also of a resource fork. The length is only
/// of its contents, as every other program shows it.
const FILE: attrgroup_t =
    libc::ATTR_FILE_LINKCOUNT | libc::ATTR_FILE_ALLOCSIZE | libc::ATTR_FILE_DATALENGTH;
/// Set for something of which only the name is on this disk.
const DATALESS: u32 = 0x4000_0000;
/// The number of a folder and a file in the list of types.
const FOLDER: u32 = 2;
const REGULAR: u32 = 1;

pub struct Buffer(Vec<u8>);

impl Default for Buffer {
    fn default() -> Self {
        Self(vec![0; 256 * 1024])
    }
}

/// Tells about everything in a folder, without opening any of it.
pub fn list(
    folder: BorrowedFd<'_>,
    Buffer(buffer): &mut Buffer,
    each: &mut dyn FnMut(Result<Entry<'_>, Errno>) -> ControlFlow<()>,
) -> Result<(), Errno> {
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: COMMON,
        volattr: 0,
        dirattr: libc::ATTR_DIR_MOUNTSTATUS,
        fileattr: FILE,
        // With the option below this group has other attributes than its name says.
        forkattr: libc::ATTR_CMNEXT_PRIVATESIZE,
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
    let mut time = || Some(millis(fields.long()? as i64, fields.long()? as i64));
    let (changed_at_ms, touched_at_ms) = (time()?, time()?);
    let flags = fields.short()?;
    let inode = fields.long()?;
    let is_folder = kind == FOLDER;
    let (mut mount, mut links, mut sizes) = (0, 1, [0; 2]);
    if is_folder {
        mount = fields.short()?;
    } else {
        links = fields.short()?;
        sizes = [fields.long()?, fields.long()?];
    }
    let private = fields.long()?;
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
        private_bytes: (extended & libc::ATTR_CMNEXT_PRIVATESIZE != 0).then_some(private),
        changed_at_ms,
        touched_at_ms,
        is_cloud: flags & DATALESS != 0,
        is_mount: mount != 0,
    }))
}

/// The folder in which everything of the disk of this folder is.
pub fn disk_of(folder: &Path) -> Option<PathBuf> {
    Some(text(&statfs(folder).ok()?.f_mntonname).into())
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

/// What is mounted, except what the system keeps out of sight.
pub fn volumes() -> Result<Vec<Volume>, Error> {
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
        let message = "macOS does not say which volumes there are";
        return Err(Error::new(ErrorCode::Internal, message));
    }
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
