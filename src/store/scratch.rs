//! Folders for programs that have to write something nobody needs afterwards.

use std::path::{Path, PathBuf};

use super::{Lock, Store, dir, failed, not_a_file};
use crate::error::{Error, ErrorCode};

/// The most of these at the same moment, in all processes together.
const MOST: usize = 32;

/// An empty private folder. It is removed when this is dropped. If the process is
/// killed instead, the next one that needs such a folder removes it.
pub struct Scratch<'a> {
    store: &'a Store,
    name: String,
    path: PathBuf,
    /// Released last, so that nobody else gets the folder before it is gone.
    _lock: Lock,
}

impl Scratch<'_> {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Store {
    /// Removes what processes that were killed left behind. It can hold a part of a
    /// project. A folder that somebody still uses has a lock, and stays.
    pub fn clear_scratch(&self) -> Result<(), Error> {
        let what = "the temporary folders";
        for name in dir::names(&self.root).map_err(|e| failed(what, e))? {
            let Some(name) = name.to_str().ok().filter(|name| is_scratch(name)) else {
                continue;
            };
            match self.try_lock(name) {
                Err(e) if e.code == ErrorCode::Busy => {}
                Err(e) => return Err(e),
                Ok(_lock) => {
                    dir::remove_all(&self.root, name).map_err(|e| failed(what, e))?;
                }
            }
        }
        Ok(())
    }

    pub fn scratch(&self) -> Result<Scratch<'_>, Error> {
        self.clear_scratch()?;
        for number in 0..MOST {
            let name = format!("scratch-{number}");
            let lock = match self.try_lock(&name) {
                Err(e) if e.code == ErrorCode::Busy => continue,
                lock => lock?,
            };
            let failed = |e| failed(&format!("the folder {name}"), e);
            dir::remove_all(&self.root, &*name).map_err(failed)?;
            dir::make_dir(&self.root, &*name).map_err(failed)?;
            let path = self.path.join(&name);
            // A program gets the path, so it has to lead to this same folder.
            let ours = dir::descend(&self.root, [&*name]).and_then(rustix::fs::fstat);
            let theirs = rustix::fs::lstat(&path);
            let same =
                ours.and_then(|a| theirs.map(|b| (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)));
            if !same.map_err(failed)? {
                return Err(not_a_file(&name));
            }
            return Ok(Scratch {
                store: self,
                name,
                path,
                _lock: lock,
            });
        }
        let message = format!("Fleet uses {MOST} temporary folders already");
        Err(Error::new(ErrorCode::Busy, message))
    }
}

fn is_scratch(name: &str) -> bool {
    let number = name.strip_prefix("scratch-");
    number.is_some_and(|number| number.parse::<usize>().is_ok())
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        // What stays behind is removed by the next one.
        let _ = dir::remove_all(&self.store.root, &*self.name);
    }
}
