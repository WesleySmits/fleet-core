//! The disks, as the system itself counts them.

#[cfg(any(target_os = "linux", test))]
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode};
use crate::model::{Millis, Problems, Source};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    /// Where it is mounted.
    pub path: String,
    /// The file system, such as `apfs` or `ext4`.
    pub kind: String,
    pub is_read_only: bool,
    pub total_bytes: u64,
    /// What this user can still write.
    pub free_bytes: u64,
    /// The difference of the two, as in `fleet status`.
    pub used_bytes: u64,
}

impl Volume {
    /// `None` for something without any room, which is no disk.
    pub fn new(
        path: &str,
        kind: &str,
        is_read_only: bool,
        [total, free]: [u64; 2],
    ) -> Option<Self> {
        (total > 0).then(|| Self {
            path: path.into(),
            kind: kind.into(),
            is_read_only,
            total_bytes: total,
            free_bytes: free,
            used_bytes: total.saturating_sub(free),
        })
    }
}

/// The disk that a folder is on.
#[derive(Debug)]
pub struct Disk {
    /// It got this when it was made, and keeps it when it is connected again.
    pub id: String,
    pub kind: String,
    pub is_read_only: bool,
    /// Where it is mounted.
    pub path: String,
    /// Why Fleet cannot be certain what it deletes in this folder.
    pub doubt: Option<String>,
}

/// Where a folder is that was seen before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Whereabouts {
    There,
    /// It is not on its disk any more.
    Gone,
    /// It is not at its path any more, and this system cannot tell whether somebody
    /// deleted it or moved it.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Unknown,
}

/// More than anybody has, and they fit in a message.
const MOST_VOLUMES: usize = 50;

pub fn read(at: Millis) -> Source<Vec<Volume>> {
    let mut volumes = match super::system::volumes() {
        Ok(volumes) => volumes,
        Err(e) => return Source::failed(at, e),
    };
    volumes.sort_by(|a, b| a.path.cmp(&b.path));
    let mut problems = Problems::default();
    if let Some(others @ 1..) = volumes.len().checked_sub(MOST_VOLUMES) {
        let message = format!("{others} other volumes are not shown");
        problems.add(Error::new(ErrorCode::MessageTooLarge, message));
        volumes.truncate(MOST_VOLUMES);
    }
    Source::new(at, volumes, problems)
}

/// A line of `/proc/self/mountinfo`.
#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub id: u64,
    /// Both parts of the number of the disk, as `8:1`.
    pub device: String,
    /// The folder on that disk which can be seen here. It is `/` for a whole disk.
    pub root: PathBuf,
    pub path: PathBuf,
    pub kind: String,
    /// The device or whatever else it was mounted from.
    pub from: String,
    pub is_read_only: bool,
}

/// Everything that is mounted, in the order in which that was done.
#[cfg(any(target_os = "linux", test))]
pub fn mounts(text: &[u8]) -> Vec<Mount> {
    let mount = |line: &[u8]| {
        let parts: Vec<_> = line.split(|byte| *byte == b' ').collect();
        let [id, _, device, root, path, options, rest @ ..] = &parts[..] else {
            return None;
        };
        // Any number of other fields can come before this sign.
        let end = rest.iter().position(|part| *part == b"-")?;
        let [kind, from, whole, ..] = rest[end + 1..] else {
            return None;
        };
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let is_read_only = |options: &[u8]| options.split(|b| *b == b',').any(|one| one == b"ro");
        Some(Mount {
            id: text(id).parse().ok()?,
            device: text(device),
            root: unescaped(root),
            path: unescaped(path),
            kind: text(kind),
            from: text(from),
            is_read_only: is_read_only(options) || is_read_only(whole),
        })
    };
    text.split(|byte| *byte == b'\n')
        .filter_map(mount)
        .collect()
}

/// The mounts that are on a disk of this computer, and always the root. Each disk
/// counts once, at the place where it was mounted first.
#[cfg(any(target_os = "linux", test))]
pub fn mounted(text: &[u8]) -> Vec<Mount> {
    let mut devices = std::collections::BTreeSet::new();
    let mut all = mounts(text);
    all.retain(|one| {
        // A loop device is a file on another disk, such as each program of snap.
        let is_disk = one.from.starts_with("/dev/") && !one.from.starts_with("/dev/loop")
            || matches!(&*one.kind, "zfs" | "btrfs");
        (is_disk || one.path == Path::new("/")) && devices.insert(one.device.clone())
    });
    all
}

/// Every place where a program that has these mounts sees what is at this place on this
/// disk. One folder can be mounted at more places.
#[cfg(any(target_os = "linux", test))]
pub fn paths_of<'a>(
    mounts: &'a [Mount],
    device: &'a str,
    inner: &'a Path,
) -> impl Iterator<Item = PathBuf> + 'a {
    let on_it = mounts.iter().filter(move |one| one.device == device);
    on_it.filter_map(move |one| Some(one.path.join(inner.strip_prefix(&one.root).ok()?)))
}

/// The other way around: where on which disk this path can be. More than one mount can
/// be around it, and a later one can hide one that is deeper, so these are all of them.
#[cfg(any(target_os = "linux", test))]
pub fn places_of<'a>(
    mounts: &'a [Mount],
    path: &'a Path,
) -> impl Iterator<Item = (&'a str, PathBuf)> + 'a {
    mounts.iter().filter_map(move |one| {
        let below = path.strip_prefix(&one.path).ok()?;
        Some((&*one.device, one.root.join(below)))
    })
}

/// A space in a path is `\040` there: the number of the character with three digits.
#[cfg(any(target_os = "linux", test))]
fn unescaped(path: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStringExt as _;

    let (mut bytes, mut rest) = (Vec::with_capacity(path.len()), path);
    while let [first, after @ ..] = rest {
        rest = match rest {
            [
                b'\\',
                a @ b'0'..=b'3',
                b @ b'0'..=b'7',
                c @ b'0'..=b'7',
                after @ ..,
            ] => {
                bytes.push((a - b'0') * 64 + (b - b'0') * 8 + (c - b'0'));
                after
            }
            _ => {
                bytes.push(*first);
                after
            }
        };
    }
    std::ffi::OsString::from_vec(bytes).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_finds_the_disks_among_everything_that_linux_mounts() {
        let text = "\
22 28 0:20 / /proc rw,nosuid shared:5 - proc proc rw
28 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
29 28 8:1 / /boot\\040disk ro,relatime shared:2 - vfat /dev/sda1 rw
30 28 8:2 /srv /srv/bind rw - ext4 /dev/sda2 rw
31 28 7:1 / /snap/x ro - squashfs /dev/loop1 ro
32 28 0:40 / /run rw - tmpfs tmpfs rw
33 28 0:50 / /tank rw - zfs tank rw
broken
";
        let found = mounted(text.as_bytes());
        let paths: Vec<_> = found.iter().map(|one| one.path.to_str().unwrap()).collect();
        assert_eq!(paths, ["/", "/boot disk", "/tank"]);
        assert!(!found[0].is_read_only && found[1].is_read_only);
        // In a container the root is on no disk that it can see.
        let found = mounted(b"1 0 0:99 / / rw - overlay overlay rw\n");
        assert_eq!((found.len(), &*found[0].kind), (1, "overlay"));
    }

    #[test]
    fn a_folder_is_found_by_each_path_that_leads_to_it() {
        let own = mounts(
            b"\
1 0 8:1 / / rw - ext4 /dev/sda1 rw
2 1 8:2 / /home rw - ext4 /dev/sda2 rw
3 1 8:2 /example/code /srv/code\\134\\043 rw - ext4 /dev/sda2 rw
",
        );
        assert_eq!(own[2].path, Path::new("/srv/code\\#"));
        // A container has its own list, in which the same folder has another name.
        let other = mounts(
            b"\
7 0 0:50 / / rw - overlay overlay rw
8 7 8:2 /example/code/one /work rw - ext4 /dev/sda2 rw
",
        );
        let seen = |path: &str| -> Vec<_> {
            let places: Vec<_> = places_of(&other, Path::new(path)).collect();
            let known = places
                .iter()
                .flat_map(|(device, inner)| paths_of(&own, device, inner));
            known.collect()
        };
        assert_eq!(
            seen("/work/in"),
            [
                Path::new("/home/example/code/one/in"),
                Path::new("/srv/code\\#/one/in")
            ]
        );
        assert!(seen("/other").is_empty());
    }

    #[test]
    fn this_computer_has_a_disk() {
        let volumes = read(0);
        let volumes = volumes.data().unwrap();
        let root = volumes.iter().find(|volume| volume.path == "/").unwrap();
        assert!(root.total_bytes > root.free_bytes);
        assert_eq!(root.used_bytes, root.total_bytes - root.free_bytes);
        assert!(Volume::new("/dev", "devfs", false, [0, 0]).is_none());
    }
}
