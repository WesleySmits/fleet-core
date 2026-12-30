//! What a folder says about one thing in it.

use std::collections::HashMap;

use rustix::fs::{FileType, Stat};

use super::Total;
use crate::model::Millis;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Folder,
    File,
    /// A link, a pipe or something else without contents.
    Other,
}

#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    pub name: &'a [u8],
    pub kind: Kind,
    pub inode: u64,
    /// How many names it has.
    pub links: u64,
    pub disk_bytes: u64,
    pub apparent_bytes: u64,
    /// What no clone has too. `None` if the system does not tell.
    pub private_bytes: Option<u64>,
    pub changed_at_ms: Millis,
    /// It is in the cloud and not on this disk.
    pub is_cloud: bool,
    /// Another file system begins here, or would if somebody looked.
    pub is_mount: bool,
    pub owner: u32,
    /// A flag keeps it from being changed or deleted.
    pub is_locked: bool,
    /// It has rights besides those of its owner and group, or nobody can tell.
    pub has_rights: bool,
    /// When the contents changed, and when anything about it did, also its name or who
    /// may read it. No program can set the second one back.
    pub written: Nanos,
    pub touched: Nanos,
    /// When it was made. Zero if its number says enough, because that never comes back,
    /// or if the system does not tell.
    pub born: Nanos,
    /// When it came into its folder.
    pub added_at_ms: Option<Millis>,
}

/// Nanoseconds since 1970.
pub type Nanos = i64;

pub fn nanos(seconds: i64, nanos: i64) -> Nanos {
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

/// Whether a file with this name has passwords or a private key.
pub fn is_secret(name: &[u8]) -> bool {
    let name = name.to_ascii_lowercase();
    let is_one = name == b".env" || name.starts_with(b".env.");
    is_one || name.ends_with(b".pem") || name.ends_with(b".key")
}

impl<'a> Entry<'a> {
    pub fn from_stat(name: &'a [u8], stat: &Stat) -> Self {
        Self {
            name,
            kind: kind(stat),
            inode: stat.st_ino,
            // It has another size on each platform, and on one of them it is this one.
            #[allow(clippy::useless_conversion)]
            links: stat.st_nlink.into(),
            disk_bytes: stat.st_blocks as u64 * 512,
            apparent_bytes: stat.st_size as u64,
            private_bytes: None,
            changed_at_ms: millis(stat.st_mtime, stat.st_mtime_nsec as _),
            is_cloud: false,
            is_mount: false,
            owner: stat.st_uid,
            is_locked: false,
            has_rights: true,
            written: nanos(stat.st_mtime, stat.st_mtime_nsec as _),
            touched: nanos(stat.st_ctime, stat.st_ctime_nsec as _),
            born: 0,
            added_at_ms: None,
        }
    }

    pub fn touched_at_ms(&self) -> Millis {
        u64::try_from(self.touched / 1_000_000).unwrap_or(0)
    }

    /// The last moment that something happened to it here. A file with more names is
    /// touched each time that it gets another one, wherever that is.
    pub fn active_at_ms(&self) -> Millis {
        match self.links > 1 && self.kind != Kind::Folder {
            true => self.changed_at_ms,
            false => self.changed_at_ms.max(self.touched_at_ms()),
        }
    }

    pub fn is_secret(&self) -> bool {
        self.kind == Kind::File && is_secret(self.name)
    }

    /// What it adds to everything. A folder has no length of its own.
    pub fn total(&self) -> Total {
        let is_folder = self.kind == Kind::Folder;
        let private = match is_folder || self.disk_bytes == 0 {
            true => Some(self.disk_bytes),
            false => self.private_bytes,
        };
        Total {
            files: u64::from(!is_folder),
            folders: u64::from(is_folder),
            disk_bytes: self.disk_bytes,
            apparent_bytes: if is_folder { 0 } else { self.apparent_bytes },
            shared_bytes: private.map(|private| self.disk_bytes.saturating_sub(private)),
            is_at_least: false,
        }
    }
}

fn kind(stat: &Stat) -> Kind {
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Directory => Kind::Folder,
        FileType::RegularFile => Kind::File,
        _ => Kind::Other,
    }
}

/// The number of its disk, which has another type on each system.
#[allow(clippy::unnecessary_cast)]
pub fn device(stat: &Stat) -> u64 {
    stat.st_dev as u64
}

/// A moment before 1970 counts as 1970.
pub fn millis(seconds: i64, nanos: i64) -> Millis {
    let seconds = u64::try_from(seconds).unwrap_or(0);
    seconds.saturating_mul(1000) + nanos.clamp(0, 999_999_999) as u64 / 1_000_000
}

/// Files with more than one name of which some were not seen yet, by their number.
/// All are on one file system.
#[derive(Default)]
pub struct Links(HashMap<u64, u32>);

/// Fits in 18 MB.
const MOST_LINKS: usize = 900_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    First,
    Again,
    /// There was no room to remember it, so it can come back as another first.
    Forgotten,
}

impl Links {
    pub fn see(&mut self, entry: &Entry<'_>) -> Seen {
        if entry.links < 2 {
            return Seen::First;
        }
        if let Some(left) = self.0.get_mut(&entry.inode) {
            *left -= 1;
            if *left == 0 {
                self.0.remove(&entry.inode);
            }
            return Seen::Again;
        }
        if self.0.len() >= MOST_LINKS {
            return Seen::Forgotten;
        }
        let left = u32::try_from(entry.links - 1).unwrap_or(u32::MAX);
        self.0.insert(entry.inode, left);
        Seen::First
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: Entry = Entry {
        name: b"a",
        kind: Kind::File,
        inode: 1,
        links: 1,
        disk_bytes: 8192,
        apparent_bytes: 5000,
        private_bytes: Some(4096),
        changed_at_ms: 0,
        is_cloud: false,
        is_mount: false,
        owner: 1,
        is_locked: false,
        has_rights: false,
        written: 0,
        touched: 0,
        born: 0,
        added_at_ms: None,
    };

    #[test]
    fn a_file_with_more_names_counts_once_and_is_forgotten_after_its_last_name() {
        let mut links = Links::default();
        let three = Entry { links: 3, ..FILE };
        let seen = [(); 3].map(|()| links.see(&three));
        assert_eq!(seen, [Seen::First, Seen::Again, Seen::Again]);
        assert!(links.0.is_empty());
        // One name needs no memory, however many of those there are.
        assert_eq!([(); 2].map(|()| links.see(&FILE)), [Seen::First; 2]);
        assert!(links.0.is_empty());
    }

    #[test]
    fn what_a_clone_can_hold_is_unknown_if_the_system_does_not_tell() {
        assert_eq!(FILE.total().shared_bytes, Some(4096));
        let unknown = Entry {
            private_bytes: None,
            ..FILE
        };
        assert_eq!(unknown.total().shared_bytes, None);
        let mut all = Total::NONE;
        all.add(&FILE.total());
        assert_eq!(all.shared_bytes, Some(4096));
        all.add(&unknown.total());
        assert_eq!((all.files, all.shared_bytes), (2, None));
        // A folder and an empty file have nothing to share.
        for entry in [
            Entry {
                kind: Kind::Folder,
                ..unknown
            },
            Entry {
                disk_bytes: 0,
                ..unknown
            },
        ] {
            assert_eq!(entry.total().shared_bytes, Some(0));
        }
    }

    #[test]
    fn a_moment_is_never_negative() {
        assert_eq!(millis(5, 1_999_999), 5001);
        assert_eq!(millis(-5, 0), 0);
    }
}
