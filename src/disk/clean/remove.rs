//! Deletes what [`look`](super::look) found, and nothing else. Each file and folder is
//! compared again directly before it goes.

use std::ffi::OsStr;
use std::ops::ControlFlow;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use rustix::fs::{AtFlags, fstat, unlinkat};
use rustix::io::Errno;

use super::super::entry::{Kind, device};
use super::look::Held;
use super::{refuse, system};
use crate::crash;
use crate::error::{Error, ErrorCode, quoted};
use crate::look::Progress;
use crate::operate::Tell;

/// How many names of one folder are in memory at the same time.
const BATCH: usize = 4096;

/// Why it stopped, and where.
struct Stopped {
    why: String,
    at: PathBuf,
}

struct Removal<'a, 'b> {
    held: &'a Held,
    buffer: system::Buffer,
    /// The names of files that are gone. A file with more names counts for each one.
    gone: u64,
    /// The same with folders, to know when to tell.
    steps: u64,
    tell: &'a mut Tell<'b>,
}

/// If it has to stop, `next` says what somebody can do with what is left then.
pub fn remove(held: Held, next: impl FnOnce() -> String, tell: &mut Tell<'_>) -> Result<(), Error> {
    held.is_in_place()?;
    let mut removal = Removal {
        held: &held,
        buffer: system::Buffer::default(),
        gone: 0,
        steps: 0,
        tell,
    };
    let result = removal.everything();
    result.or_else(|Stopped { why, at }| {
        // With the path last, because a long message loses its end.
        let message = format!(
            "{why}, so Fleet stopped. It deleted {} names of files. {}: {}",
            removal.gone,
            next(),
            quoted(&at.to_string_lossy())
        );
        refuse(ErrorCode::OutdatedPlan, message)
    })
}

impl Removal<'_, '_> {
    fn everything(&mut self) -> Result<(), Stopped> {
        let held = self.held;
        self.empty(&held.folder, &mut held.path.clone())?;
        // By these it is known, so they go last. Nearly everything can be in one of them,
        // so all of them are emptied before the first one goes.
        for sign in &held.signs {
            let path = held.path.join(sign);
            let Some(above) = self.above(sign, &path)? else {
                continue;
            };
            if self.kind(&above, name(sign), &path)? == Some(Kind::Folder) {
                let below = self.open(&above, name(sign), &path)?;
                self.empty(&below, &mut path.clone())?;
            }
        }
        // What is in a folder goes before the folder.
        for sign in held.signs.iter().rev() {
            let path = held.path.join(sign);
            if let Some(above) = self.above(sign, &path)? {
                self.one(&above, name(sign), &path)?;
            }
        }
        self.delete(&held.above, held.name(), Kind::Folder, &held.path)?;
        match system::is_deleted(held.folder.as_fd()) {
            Ok(true) => Ok(()),
            _ => Err(stopped("somebody moved the folder".into(), &held.path)),
        }
    }

    /// The folder that this sign is in. `None` if somebody else deleted it.
    fn above(&self, sign: &Path, path: &Path) -> Result<Option<OwnedFd>, Stopped> {
        let folder = &self.held.folder;
        let Some(above) = sign.parent().filter(|above| *above != Path::new("")) else {
            let failed = |e| stopped(format!("a folder cannot be opened ({e})"), path);
            return folder.try_clone().map(Some).map_err(failed);
        };
        match self.kind(folder, above.as_os_str(), path)? {
            Some(_) => self.open(folder, above.as_os_str(), path).map(Some),
            None => Ok(None),
        }
    }

    /// `None` if it is gone. Somebody else can have deleted it, which is what this is for.
    fn kind(&self, folder: &OwnedFd, name: &OsStr, path: &Path) -> Result<Option<Kind>, Stopped> {
        match system::look_at(folder.as_fd(), name) {
            Ok((_, entry)) => Ok(Some(entry.kind)),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(stopped(format!("it cannot be read ({e})"), path)),
        }
    }

    /// Deletes everything in this folder but the signs, until nothing else is left.
    fn empty(&mut self, folder: &OwnedFd, path: &mut PathBuf) -> Result<(), Stopped> {
        loop {
            let names = self.names(folder, path)?;
            if names.is_empty() {
                return Ok(());
            }
            for name in names {
                path.push(OsStr::from_bytes(&name));
                self.one(folder, OsStr::from_bytes(&name), path)?;
                path.pop();
            }
        }
    }

    /// The next names in this folder that can go. Those of signs are left out, but what
    /// is in them is not.
    fn names(&mut self, folder: &OwnedFd, path: &Path) -> Result<Vec<Vec<u8>>, Stopped> {
        let failed = |e: Errno| stopped(format!("a folder cannot be read ({e})"), path);
        // The one that is open remembers how far it was read.
        let again = system::open_in(folder.as_fd(), OsStr::new(".")).map_err(failed)?;
        // A disk that was mounted over it just now has other names, which are not there
        // for the folder that is open. So this would never end.
        let number = |folder: &OwnedFd| fstat(folder).map(|stat| (device(&stat), stat.st_ino));
        if number(&again).map_err(failed)? != number(folder).map_err(failed)? {
            return Err(stopped("another disk was mounted there".into(), path));
        }
        let (mut names, mut error) = (Vec::new(), None);
        let held = self.held;
        let is_kept = |name: &[u8]| held.is_sign(&path.join(OsStr::from_bytes(name)));
        let listed = system::list(again.as_fd(), &mut self.buffer, &mut |entry| {
            match entry {
                Ok(entry) if is_kept(entry.name) => {}
                Ok(entry) => names.push(entry.name.to_vec()),
                Err(Errno::NOENT) => {}
                Err(e) => error = Some(e),
            }
            match error.is_none() && names.len() < BATCH {
                true => ControlFlow::Continue(()),
                false => ControlFlow::Break(()),
            }
        });
        listed.and(error.map_or(Ok(()), Err)).map_err(failed)?;
        Ok(names)
    }

    /// Deletes one file, or a folder with everything in it.
    fn one(&mut self, folder: &OwnedFd, name: &OsStr, path: &Path) -> Result<(), Stopped> {
        crash::point("before something is deleted");
        let Some(kind) = self.kind(folder, name, path)? else {
            return Ok(());
        };
        if kind == Kind::Folder {
            let below = self.open(folder, name, path)?;
            self.empty(&below, &mut path.to_path_buf())?;
        }
        self.delete(folder, name, kind, path)
    }

    /// Opens a folder in this one, which has to be one that was found before.
    fn open(&self, folder: &OwnedFd, name: &OsStr, path: &Path) -> Result<OwnedFd, Stopped> {
        let opened = system::open_in(folder.as_fd(), name).and_then(|below| {
            let is_known = {
                let (disk, entry) = system::look_at(below.as_fd(), OsStr::new("."))?;
                disk == self.held.device && self.held.stamps.is_same(&entry)
            };
            Ok((below, is_known))
        });
        match opened {
            Ok((below, true)) => Ok(below),
            Ok(_) => Err(stopped("another folder came in".into(), path)),
            Err(e) => Err(stopped(format!("a folder cannot be opened ({e})"), path)),
        }
    }

    /// Only a file that is still as it was found, or an empty folder that was found, in
    /// a folder that is still in its place.
    fn delete(
        &mut self,
        folder: &OwnedFd,
        name: &OsStr,
        kind: Kind,
        path: &Path,
    ) -> Result<(), Stopped> {
        let above = path.parent().unwrap_or(path);
        if !system::path_of(folder.as_fd()).is_ok_and(|now| now == above) {
            return Err(stopped("a folder was moved".into(), above));
        }
        let failed = |e: Errno| stopped(format!("it cannot be deleted ({e})"), path);
        let (disk, entry) = match system::look_at(folder.as_fd(), name) {
            Ok(found) => found,
            Err(Errno::NOENT) => return Ok(()),
            Err(e) => return Err(failed(e)),
        };
        let is_top = path == self.held.path;
        let is_known = match is_top {
            // It is in no list, because nothing that is in it says this.
            // It is open, so nothing else can get its number.
            true => fstat(&self.held.folder).is_ok_and(|top| top.st_ino == entry.inode),
            false => self.held.stamps.is_same(&entry),
        };
        if disk != self.held.device || entry.is_mount || entry.kind != kind || !is_known {
            return Err(stopped("something new or changed is in it".into(), path));
        }
        let how = match kind {
            Kind::Folder => AtFlags::REMOVEDIR,
            _ => AtFlags::empty(),
        };
        match unlinkat(folder, name, how) {
            Ok(()) | Err(Errno::NOENT) => {}
            Err(Errno::NOTEMPTY | Errno::EXIST) => {
                return Err(stopped("something new came in a folder".into(), path));
            }
            Err(e) => return Err(failed(e)),
        }
        self.gone += u64::from(kind != Kind::Folder);
        self.steps += 1;
        if self.steps.is_multiple_of(256) {
            (self.tell)(Progress {
                items: self.gone,
                bytes: 0,
                at: Some(path.to_string_lossy().into_owned()),
            });
        }
        Ok(())
    }
}

fn name(sign: &Path) -> &OsStr {
    sign.file_name().unwrap_or_default()
}

fn stopped(why: String, at: &Path) -> Stopped {
    Stopped { why, at: at.into() }
}
