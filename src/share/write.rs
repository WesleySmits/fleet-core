//! Puts what was found in the folder of the configuration. Everything is made next to its
//! place and checked as a whole first, and the configuration itself comes last. So a stop
//! at any moment leaves the old or the new one, and the next `fleet share` goes on.

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use rustix::fs::{Mode, OFlags, RenameFlags, mkdirat, renameat_with};
use rustix::io::Errno;

use super::texts::{FOLDER, to_write};
use super::{Edit, Found, own};
use crate::config::{self, LOCK_FILE, Location, Pinned, Scope};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::model::{Digest, ProductId, SKILL_FILE};
use crate::plan::random;
use crate::store::{copy_files, dir, publish};

pub(super) const SKILLS: &str = "skills";

/// Changes the configuration, and what is next to it, as `found` says. After an error the
/// configuration is as it was. The caller has the lock of `sync` since before it looked.
pub fn write(found: &Found, location: &Location) -> Result<Pinned, Error> {
    let Some(older) = &found.old_skill else {
        return add(found, location);
    };
    let path = location
        .folder()
        .join(SKILLS)
        .join(own::NAME)
        .join(SKILL_FILE);
    config::write(location, &path, Some(older), own::TEXT)?;
    add(found, location).inspect_err(|_| {
        // If it stays, it is the right text that is not placed yet.
        let _ = config::write(location, &path, Some(own::TEXT), older);
    })
}

fn add(found: &Found, location: &Location) -> Result<Pinned, Error> {
    let scope = Scope {
        only: Some(&found.pins),
        ..Scope::default()
    };
    let Edit::Write { old, new } = &found.edit else {
        return config::pin_only(location, scope).and_then(|pinned| usable(found, pinned));
    };
    let scope = Scope {
        config: Some(new),
        ..scope
    };
    let mut made = Made::default();
    let ready = made
        .put(found, location)
        .and_then(|()| config::preview(location, scope))
        .and_then(|pinned| usable(found, pinned))
        .and_then(|_| lock_file(location));
    if let Err(e) = ready {
        made.undo();
        return Err(e);
    }
    // From here the lock file can have pins that nothing asks for yet, so their folders
    // have to stay.
    let pinned = config::pin_only(location, scope).and_then(|pinned| usable(found, pinned))?;
    replace(location, old.as_deref(), new)?;
    Ok(pinned)
}

/// What was not there before. Nothing asks for it as long as the configuration is the old
/// one.
#[derive(Default)]
struct Made {
    /// Each comes after the ones that it is in.
    folders: Vec<PathBuf>,
    /// Skills and texts.
    items: Vec<PathBuf>,
}

impl Made {
    /// Makes every folder that a tool does not have yet, and copies each new skill and text
    /// to its place.
    fn put(&mut self, found: &Found, location: &Location) -> Result<(), Error> {
        for tool in found.tools.iter().filter(|tool| tool.is_missing) {
            self.folder(Path::new(&tool.skills))?;
        }
        let folder = self.folder(location.folder())?;
        let skills = location.folder().join(SKILLS);
        let there = self.folder(&skills)?;
        // Only this process knows the name, so whatever else is there is not touched.
        let stage = format!(".share-{:016x}", u64::from_ne_bytes(random()?));
        let place = location.folder().join(&stage);
        mkdirat(&folder, &*stage, Mode::RWXU).map_err(|e| failed(&stage, e))?;
        let copied = dir::open(&folder, &*stage, OFlags::DIRECTORY)
            .map_err(|e| failed(&stage, e))
            .and_then(|fd| self.copy(found, (&place, &fd), (&skills, &there)));
        dir::remove_all(&folder, &*stage).map_err(|e| failed(&stage, e))?;
        copied?;
        for (part, text) in to_write(&found.texts)? {
            self.folder(&location.folder().join(FOLDER))?;
            let path = location.folder().join(part.as_str());
            new_file(&path, &text)?;
            self.items.push(path);
        }
        Ok(())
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
        (place, stage): (&Path, &OwnedFd),
        (skills, there): (&Path, &OwnedFd),
    ) -> Result<(), Error> {
        let new = || found.skills.iter().filter(|skill| !skill.is_copied);
        for skill in new() {
            let name = skill.name.link_name();
            let copy = dir::make_dir(stage, name).map_err(|e| failed(name, e))?;
            let Some(from) = skill.from.first() else {
                new_file(&place.join(name).join(SKILL_FILE), own::TEXT)?;
                continue;
            };
            let source = dir::open_path(Path::new(from)).map_err(|e| failed(from, e))?;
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
            self.items.push(skills.join(name));
            crash::point("after putting a skill in its place");
        }
        dir::sync(there).map_err(|e| failed(SKILLS, e))
    }

    /// Takes it all away again, as far as nobody else put something in it.
    fn undo(self) {
        for item in self.items {
            // What stays is found again next time.
            if let (Some(folder), Some(name)) = (item.parent(), item.file_name()) {
                let _ = dir::open_path(folder).and_then(|folder| dir::remove_all(folder, name));
            }
        }
        for folder in self.folders.iter().rev() {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// A configuration without skills needs one too.
fn lock_file(location: &Location) -> Result<(), Error> {
    match new_file(&location.folder().join(LOCK_FILE), "schema = 1\n") {
        Err(e) if e.code != ErrorCode::AlreadyExists => Err(e),
        _ => Ok(()),
    }
}

/// Writes a file that is not there yet.
fn new_file(path: &Path, text: &str) -> Result<(), Error> {
    let flags = RenameFlags::NOREPLACE;
    publish(path, text, dir::PRIVATE_FILE, flags, || Ok(()))
}

/// Refuses what cannot be used, and texts that are not those of the list. The skills were
/// compared when they were pinned.
fn usable(found: &Found, pinned: Pinned) -> Result<Pinned, Error> {
    if let Some(desired) = &pinned.checked.desired {
        let here = |tool: &ProductId| {
            let target = desired.targets.get(&found.target)?;
            Some(&target.instructions.get(tool)?.text)
        };
        let mut texts = found.text_digests.iter();
        let other = texts.find(|(tool, digest)| {
            here(tool).is_none_or(|text| Digest::of(text.as_bytes()) != **digest)
        });
        let Some((tool, _)) = other else {
            return Ok(pinned);
        };
        let message = format!("the instructions for {tool} were changed after somebody looked");
        return Err(Error::new(ErrorCode::NotApproved, message));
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
    new_file(path, new)
}

fn failed(what: &str, e: Errno) -> Error {
    Error::new(ErrorCode::Internal, format!("{what}: {e}"))
}
