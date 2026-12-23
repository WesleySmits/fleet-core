//! The disks, as the system itself counts them.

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
#[derive(Debug, PartialEq, Eq)]
pub struct Mount {
    pub path: String,
    pub kind: String,
    pub is_read_only: bool,
}

/// The mounts that are on a disk of this computer, and always the root. Each disk
/// counts once, at the place where it was mounted first.
#[cfg(any(target_os = "linux", test))]
pub fn mounted(text: &str) -> Vec<Mount> {
    let mut devices = std::collections::BTreeSet::new();
    let mut mount = |line: &str| {
        let (left, right) = line.split_once(" - ")?;
        let left: Vec<_> = left.split(' ').collect();
        let [_, _, device, _, path, options, ..] = left[..] else {
            return None;
        };
        let mut right = right.split(' ');
        let (kind, from) = (right.next()?, right.next()?);
        // A loop device is a file on another disk, such as each program of snap.
        let is_disk = from.starts_with("/dev/") && !from.starts_with("/dev/loop")
            || matches!(kind, "zfs" | "btrfs");
        if !(is_disk || path == "/") || !devices.insert(device.to_owned()) {
            return None;
        }
        Some(Mount {
            path: unescaped(path),
            kind: kind.into(),
            is_read_only: options.split(',').any(|option| option == "ro"),
        })
    };
    text.lines().filter_map(&mut mount).collect()
}

/// A space in a path is `\040` there.
#[cfg(any(target_os = "linux", test))]
fn unescaped(path: &str) -> String {
    let mut text = path.to_owned();
    for (code, character) in [
        ("\\040", " "),
        ("\\011", "\t"),
        ("\\012", "\n"),
        ("\\134", "\\"),
    ] {
        text = text.replace(code, character);
    }
    text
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
        let found = mounted(text);
        let paths: Vec<_> = found.iter().map(|one| &*one.path).collect();
        assert_eq!(paths, ["/", "/boot disk", "/tank"]);
        assert!(!found[0].is_read_only && found[1].is_read_only);
        // In a container the root is on no disk that it can see.
        let found = mounted("1 0 0:99 / / rw - overlay overlay rw\n");
        assert_eq!((found.len(), &*found[0].kind), (1, "overlay"));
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
