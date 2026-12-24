//! Reaches files below one open folder. Every folder on the way is opened by its name
//! in the one before, and never over a link. So a folder that somebody swaps for a link
//! leads to an error, and not to another place.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs::File;
use std::os::fd::{AsFd as _, OwnedFd};
use std::path::{Component, Path, PathBuf};

use rustix::fs::{
    AtFlags, Mode, OFlags, RenameFlags, Stat, mkdirat, openat, renameat_with, statat, unlinkat,
};
use rustix::io::Errno;

use crate::disk::open_exactly;
use crate::error::{Error, ErrorCode, quoted};
use crate::store::dir;

pub struct Tree {
    root: OwnedFd,
    path: PathBuf,
}

/// A name in an open folder. There does not have to be anything.
pub struct Spot<'a> {
    pub folder: OwnedFd,
    pub name: &'a OsStr,
}

/// What a folder on the way gets if it has to be made.
#[derive(Clone, Copy)]
pub enum Rights {
    /// Only for this user.
    Private,
    /// What this user gives every new folder.
    Usual,
}

impl Tree {
    /// The path has no link in it.
    pub fn open(path: &Path) -> Result<Self, Error> {
        let root = open_exactly(path).map_err(|e| match e {
            Errno::NOENT => {
                let shown = quoted(&path.to_string_lossy());
                let message = format!("{shown} is not there. Its disk can be away");
                Error::new(ErrorCode::MissingFile, message)
            }
            e => failed(path, e),
        })?;
        Ok(Self {
            root,
            path: path.into(),
        })
    }

    /// A folder in this one, which is made if it is missing.
    pub fn make(&self, name: &str) -> Result<Self, Error> {
        let path = self.at(name);
        let root = dir::make_dir(&self.root, name).map_err(|e| failed(&path, e))?;
        Ok(Self { root, path })
    }

    /// The same for one that has to be new.
    pub fn make_new(&self, name: &str) -> Result<Self, Error> {
        let path = self.at(name);
        mkdirat(&self.root, name, Mode::RWXU).map_err(|e| failed(&path, e))?;
        self.make(name)
    }

    /// Whether it is this folder, and not one that came in its place.
    pub fn is_same(&self, other: &Self) -> Result<bool, Error> {
        let of = |tree: &Self| {
            let stat = rustix::fs::fstat(&tree.root).map_err(|e| failed(&tree.path, e))?;
            Ok::<_, Error>((stat.st_dev, stat.st_ino))
        };
        Ok(of(self)? == of(other)?)
    }

    /// Gives the folders of these paths to the disk, as far as they are there.
    /// [`Tree::sync`] makes it last.
    pub fn hand_over<'a>(&self, paths: impl Iterator<Item = &'a str>) -> Result<(), Error> {
        let above = |path: &'a str| Path::new(path).ancestors().skip(1);
        let folders: BTreeSet<_> = paths.flat_map(above).collect();
        for below in folders {
            let folder = match below.to_str() {
                None | Some("") => dir::open(&self.root, ".", OFlags::DIRECTORY),
                Some(below) => self
                    .spot(below)
                    .and_then(|spot| dir::open(&spot.folder, spot.name, OFlags::DIRECTORY)),
            };
            match folder.and_then(dir::hand_over) {
                Ok(()) | Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::ACCESS) => {}
                Err(e) => return Err(failed(&self.path.join(below), e)),
            }
        }
        Ok(())
    }

    /// Waits until everything that was given to this disk is safe.
    pub fn sync(&self) -> Result<(), Error> {
        dir::sync(&self.root).map_err(|_| {
            let message = "the disk does not say that all of it is safe from a loss of power";
            Error::new(ErrorCode::NotDurable, message)
        })
    }

    /// A file that nobody else can find, and that goes away by itself.
    pub fn unnamed_file(&self) -> Result<File, Error> {
        const NAME: &str = "index.tmp";
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::RDWR;
        let wrong = |e| failed(&self.at(NAME), e);
        let file = dir::open(&self.root, NAME, flags).map_err(wrong)?;
        unlinkat(&self.root, NAME, AtFlags::empty()).map_err(wrong)?;
        Ok(file.into())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn at(&self, below: &str) -> PathBuf {
        self.path.join(below)
    }

    pub fn folder(&self) -> &OwnedFd {
        &self.root
    }

    /// Its disk.
    pub fn device(&self) -> Result<u64, Error> {
        let stat = rustix::fs::fstat(&self.root).map_err(|e| failed(&self.path, e))?;
        #[allow(clippy::unnecessary_cast)]
        Ok(stat.st_dev as u64)
    }

    /// `ENOENT` if a folder on the way is missing.
    pub fn spot<'a>(&self, below: &'a str) -> Result<Spot<'a>, Errno> {
        self.walk(below, None)
    }

    /// Makes the folders on the way that are missing.
    pub fn made_spot<'a>(&self, below: &'a str, rights: Rights) -> Result<Spot<'a>, Errno> {
        self.walk(below, Some(rights))
    }

    fn walk<'a>(&self, below: &'a str, make: Option<Rights>) -> Result<Spot<'a>, Errno> {
        let path = Path::new(below);
        // `..` and `/` lead out of this folder, like a link.
        let is_name = |part| matches!(part, Component::Normal(_));
        if !path.components().all(is_name) {
            return Err(Errno::LOOP);
        }
        let name = path.file_name().ok_or(Errno::INVAL)?;
        let mut folder = dir::open(&self.root, ".", OFlags::DIRECTORY)?;
        for part in path.parent().into_iter().flatten() {
            folder = match (dir::open(&folder, part, OFlags::DIRECTORY), make) {
                (Err(Errno::NOENT), Some(Rights::Private)) => dir::make_dir(&folder, part)?,
                (Err(Errno::NOENT), Some(Rights::Usual)) => {
                    match mkdirat(&folder, part, Mode::from_raw_mode(0o777)) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(e) => return Err(e),
                    }
                    dir::open(&folder, part, OFlags::DIRECTORY)?
                }
                (opened, _) => opened?,
            };
        }
        Ok(Spot { folder, name })
    }

    /// `None` if there is nothing, also if a folder on the way is missing.
    pub fn stat(&self, below: &str) -> Result<Option<Stat>, Errno> {
        match self.spot(below).and_then(|spot| spot.stat()) {
            Ok(stat) => Ok(Some(stat)),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Opens a file to read it. It never waits for a named pipe.
    pub fn read(&self, below: &str) -> Result<File, Errno> {
        let spot = self.spot(below)?;
        Ok(dir::open(&spot.folder, spot.name, OFlags::NONBLOCK)?.into())
    }
}

impl Spot<'_> {
    pub fn stat(&self) -> Result<Stat, Errno> {
        statat(&self.folder, self.name, AtFlags::SYMLINK_NOFOLLOW)
    }

    /// Makes a new file with these rights, as far as this user gives them to new files.
    pub fn make(&self, flags: OFlags, mode: Mode) -> Result<File, Errno> {
        let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        openat(&self.folder, self.name, flags, mode).map(File::from)
    }

    /// Gives it another place, and never replaces what is there. A program that has it
    /// open goes on with the same file.
    pub fn move_to(&self, to: &Spot<'_>) -> Result<(), Errno> {
        let (from, there) = (self.folder.as_fd(), to.folder.as_fd());
        renameat_with(from, self.name, there, to.name, RenameFlags::NOREPLACE)
    }
}

pub fn failed(path: &Path, e: Errno) -> Error {
    let shown = quoted(&path.to_string_lossy());
    let (code, why) = match e {
        Errno::NOENT => (ErrorCode::MissingFile, "is not there".into()),
        Errno::LOOP | Errno::NOTDIR => (
            ErrorCode::UnsafePath,
            "has a link or a file on the way, or leads out of the folder".into(),
        ),
        Errno::EXIST => (ErrorCode::AlreadyExists, "is there already".into()),
        Errno::XDEV => (ErrorCode::NotPermitted, "is on another disk".into()),
        Errno::NOTSUP | Errno::INVAL | Errno::NOSYS => {
            let why = "is on a disk that cannot move a file without the risk of replacing another";
            (ErrorCode::NotPermitted, why.into())
        }
        Errno::ACCESS | Errno::PERM => (ErrorCode::Unreadable, format!("is not allowed ({e})")),
        e => (ErrorCode::Internal, format!("gave an error ({e})")),
    };
    Error::new(code, format!("{shown} {why}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_that_leads_out_of_the_folder_is_never_followed() {
        let around = tempfile::tempdir().unwrap();
        let path = around.path().canonicalize().unwrap();
        std::fs::create_dir(path.join("in")).unwrap();
        let tree = Tree::open(&path.join("in")).unwrap();
        let outside = path.join("out/x");
        for wrong in [
            "..",
            "../out/x",
            "a/../../out/x",
            outside.to_str().unwrap(),
            "/",
            "",
        ] {
            assert!(tree.spot(wrong).is_err(), "{wrong}");
            for rights in [Rights::Private, Rights::Usual] {
                assert!(tree.made_spot(wrong, rights).is_err(), "{wrong}");
            }
        }
        // Not even a folder on the way was made.
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 1);
        assert_eq!(std::fs::read_dir(path.join("in")).unwrap().count(), 0);
        assert!(tree.made_spot("a/b", Rights::Private).is_ok());
    }
}
