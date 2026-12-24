//! Puts what was found in the folder of the configuration. Everything is made next to its
//! place and checked as a whole first, and the configuration itself comes last. So a stop
//! at any moment leaves the old or the new one, and the next `fleet share` goes on.

use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{RenameFlags, renameat_with};
use rustix::io::Errno;

use super::{Edit, Found};
use crate::config::{self, Checked, ChosenBy, Location, PinnedPackage, pin};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::store::{copy_files, dir, publish};

/// Next to the configuration, for as long as this takes.
const STAGE: &str = ".share";
const CANDIDATE: &str = ".share.toml";
const SKILLS: &str = "skills";

/// Changes the configuration, and what is next to it, as `found` says. After an error the
/// configuration is as it was. Gives what was written in the lock file. The caller has
/// the lock of `sync` since before it looked.
pub fn write(found: &Found, location: &Location) -> Result<Vec<PinnedPackage>, Error> {
    let shown = location.folder().display().to_string();
    let folder = dir::make_path(location.folder()).map_err(|e| failed(&shown, e))?;
    clean(&folder).map_err(|e| failed(&shown, e))?;
    let Edit::Write { old, new } = &found.edit else {
        return Ok(Vec::new());
    };
    let candidate = Location {
        path: location.folder().join(CANDIDATE).display().to_string(),
        chosen_by: ChosenBy::Option,
    };
    let mut moved = Vec::new();
    let checked = put(found, &folder, &mut moved).and_then(|()| check(&candidate, new));
    if let Err(e) = checked {
        // Nothing is about these yet. One that stays is found again next time.
        for name in moved {
            let skills = dir::descend(&folder, [SKILLS]);
            let _ = skills.and_then(|skills| dir::remove_all(skills, name));
        }
        let _ = clean(&folder);
        return Err(e);
    }
    // From here the lock file can have pins that nothing asks for yet, so their folders
    // have to stay.
    let pinned = pin(&candidate)?;
    if pinned.checked.desired.is_none() {
        return Err(refused(&pinned.checked));
    }
    for tool in found.tools.iter().filter(|tool| tool.is_missing) {
        dir::make_path(Path::new(&tool.skills)).map_err(|e| failed(&tool.skills, e))?;
    }
    replace(location, old.as_deref(), new)?;
    clean(&folder).map_err(|e| failed(&shown, e))?;
    Ok(pinned.packages)
}

/// Removes what one that stopped halfway left.
fn clean(folder: &OwnedFd) -> Result<(), Errno> {
    dir::remove_all(folder, CANDIDATE)?;
    dir::remove_all(folder, STAGE)
}

/// Copies each new skill to its place in `skills`. `moved` gets the names.
fn put<'a>(found: &'a Found, folder: &OwnedFd, moved: &mut Vec<&'a str>) -> Result<(), Error> {
    let stage = dir::make_dir(folder, STAGE).map_err(|e| failed(STAGE, e))?;
    let new = || found.skills.iter().filter(|skill| !skill.is_copied);
    for skill in new() {
        let (name, from) = (skill.name.link_name(), &skill.from[0]);
        let source = dir::open_path(Path::new(from)).map_err(|e| failed(from, e))?;
        let copy = dir::make_dir(&stage, name).map_err(|e| failed(name, e))?;
        copy_files(&source, &skill.files, &copy).map_err(|e| {
            let message = format!("{from}: {e}; nothing was shared. Look again with 'fleet share'");
            Error::new(e.code, message)
        })?;
    }
    dir::sync(&stage).map_err(|e| failed(STAGE, e))?;
    let skills = dir::make_dir(folder, SKILLS).map_err(|e| failed(SKILLS, e))?;
    for skill in new() {
        let name = skill.name.link_name();
        crash::point("before putting a skill in its place");
        renameat_with(&stage, name, &skills, name, RenameFlags::NOREPLACE)
            .map_err(|e| failed(name, e))?;
        moved.push(name);
        crash::point("after putting a skill in its place");
    }
    dir::sync(&skills).map_err(|e| failed(SKILLS, e))
}

/// Writes the new configuration next to its place, and checks it with everything around it.
fn check(candidate: &Location, new: &str) -> Result<(), Error> {
    let (path, flags) = (Path::new(&candidate.path), RenameFlags::NOREPLACE);
    publish(path, new, dir::PRIVATE_FILE, flags, || Ok(()))?;
    let checked = config::preview(candidate)?;
    match checked.desired {
        Some(_) => Ok(()),
        None => Err(refused(&checked)),
    }
}

fn refused(checked: &Checked) -> Error {
    let problem = checked.report.problems.first();
    let why = problem.map_or("it has a problem", |problem| &problem.message);
    let message = format!("the new configuration cannot be used, so it was not written: {why}");
    Error::new(ErrorCode::InvalidValue, message)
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
