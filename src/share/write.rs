//! Puts what was found in the folder of the configuration. Everything is made next to its
//! place and checked as a whole first, and the configuration itself comes last. So a stop
//! at any moment leaves the old or the new one, and the next `fleet share` goes on.

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags, RenameFlags, mkdirat, renameat_with};
use rustix::io::Errno;

use super::{Edit, Found};
use crate::config::{self, Location, Pinned, Scope};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::plan::random;
use crate::store::{copy_files, dir, publish};

const SKILLS: &str = "skills";

/// Changes the configuration, and what is next to it, as `found` says. After an error the
/// configuration is as it was. The caller has the lock of `sync` since before it looked.
pub fn write(found: &Found, location: &Location) -> Result<Pinned, Error> {
    let scope = Scope {
        only: Some(&found.pins),
        ..Scope::default()
    };
    let Edit::Write { old, new } = &found.edit else {
        return config::pin_only(location, scope).and_then(usable);
    };
    let scope = Scope {
        config: Some(new),
        ..scope
    };
    let mut made = Made::default();
    let ready = made
        .put(found, location)
        .and_then(|()| config::preview(location, scope))
        .and_then(usable);
    if let Err(e) = ready {
        made.undo();
        return Err(e);
    }
    // From here the lock file can have pins that nothing asks for yet, so their folders
    // have to stay.
    let pinned = config::pin_only(location, scope).and_then(usable)?;
    replace(location, old.as_deref(), new)?;
    Ok(pinned)
}

/// What was not there before. Nothing asks for it as long as the configuration is the old
/// one.
#[derive(Default)]
struct Made {
    /// Each comes after the ones that it is in.
    folders: Vec<PathBuf>,
    skills: Vec<PathBuf>,
}

impl Made {
    /// Makes every folder that a tool does not have yet, and copies each new skill to its
    /// place.
    fn put(&mut self, found: &Found, location: &Location) -> Result<(), Error> {
        for tool in found.tools.iter().filter(|tool| tool.is_missing) {
            self.folder(Path::new(&tool.skills))?;
        }
        let folder = self.folder(location.folder())?;
        let skills = location.folder().join(SKILLS);
        let there = self.folder(&skills)?;
        // Only this process knows the name, so whatever else is there is not touched.
        let stage = format!(".share-{:016x}", u64::from_ne_bytes(random()?));
        mkdirat(&folder, &*stage, Mode::RWXU).map_err(|e| failed(&stage, e))?;
        let copied = dir::open(&folder, &*stage, OFlags::DIRECTORY)
            .map_err(|e| failed(&stage, e))
            .and_then(|stage| self.copy(found, &stage, (&skills, &there)));
        dir::remove_all(&folder, &*stage).map_err(|e| failed(&stage, e))?;
        copied
    }

    fn folder(&mut self, path: &Path) -> Result<OwnedFd, Error> {
        let missing = path.ancestors().take_while(|path| !path.exists());
        let missing: Vec<_> = missing.map(Path::to_owned).collect();
        self.folders.extend(missing.into_iter().rev());
        dir::make_path(path).map_err(|e| failed(&path.to_string_lossy(), e))
    }

    fn copy(
        &mut self,
        found: &Found,
        stage: &OwnedFd,
        (skills, there): (&Path, &OwnedFd),
    ) -> Result<(), Error> {
        let new = || found.skills.iter().filter(|skill| !skill.is_copied);
        for skill in new() {
            let (name, from) = (skill.name.link_name(), &skill.from[0]);
            let source = dir::open_path(Path::new(from)).map_err(|e| failed(from, e))?;
            let copy = dir::make_dir(stage, name).map_err(|e| failed(name, e))?;
            copy_files(&source, &skill.files, &copy).map_err(|e| {
                let message =
                    format!("{from}: {e}; nothing was shared. Look again with 'fleet share'");
                Error::new(e.code, message)
            })?;
        }
        dir::sync(stage).map_err(|e| failed(SKILLS, e))?;
        for skill in new() {
            let name = skill.name.link_name();
            crash::point("before putting a skill in its place");
            renameat_with(stage, name, there, name, RenameFlags::NOREPLACE)
                .map_err(|e| failed(name, e))?;
            self.skills.push(skills.join(name));
            crash::point("after putting a skill in its place");
        }
        dir::sync(there).map_err(|e| failed(SKILLS, e))
    }

    /// Takes it all away again, as far as nobody else put something in it.
    fn undo(self) {
        for skill in self.skills {
            // What stays is found again next time.
            if let (Some(folder), Some(name)) = (skill.parent(), skill.file_name()) {
                let _ = dir::open_path(folder).and_then(|folder| dir::remove_all(folder, name));
            }
        }
        for folder in self.folders.iter().rev() {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

fn usable(pinned: Pinned) -> Result<Pinned, Error> {
    if pinned.checked.desired.is_some() {
        return Ok(pinned);
    }
    let problem = pinned.checked.report.problems.first();
    let (code, why) = problem.map_or((ErrorCode::InvalidValue, "it has a problem"), |problem| {
        (problem.code, &problem.message)
    });
    let message = format!("the configuration could not be used, so it was not changed: {why}");
    Err(Error::new(code, message))
}

/// Puts the new text in the place of the old one, which has to be there still.
fn replace(location: &Location, old: Option<&str>, new: &str) -> Result<(), Error> {
    let path = Path::new(&location.path);
    if old.is_some() {
        return config::write(location, path, old, new);
    }
    let flags = RenameFlags::NOREPLACE;
    publish(path, new, dir::PRIVATE_FILE, flags, || Ok(()))
}

fn failed(what: &str, e: Errno) -> Error {
    Error::new(ErrorCode::Internal, format!("{what}: {e}"))
}
