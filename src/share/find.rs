//! What is on this computer already. Changes nothing, and follows no link out of a skill.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use rustix::fs::{self, Access, AtFlags, Mode, OFlags};
use rustix::io::Errno;

use super::{Here, LeftAlone, Tool};
use crate::config::{self, unreadable};
use crate::error::{Error, ErrorCode};
use crate::model::{DesiredTarget, PackageFile, ProductId, SKILL_FILE};
use crate::plan::{open_folder, real_root};
use crate::products::{KNOWN, Known};
use crate::store::dir;

/// The products of the configuration as they are, and the known tools that it does not
/// have yet. One with a folder that Fleet cannot place in is left out.
pub(super) fn tools(
    here: &Here<'_>,
    target: &DesiredTarget,
) -> Result<(Vec<Tool>, Vec<LeftAlone>), Error> {
    let (mut tools, mut left_alone) = (Vec::new(), Vec::new());
    for (name, skills) in &target.products {
        match placeable(skills, here.root) {
            Ok(()) => tools.push(Tool {
                name: name.clone(),
                skills: skills.clone(),
                is_new: false,
                is_missing: false,
            }),
            Err(mut reason) => {
                if reason.code == ErrorCode::MissingFile {
                    let message = "its skills folder is gone. Make it again if you still use this \
                                   tool, or take the tool out of the configuration";
                    reason = Error::new(reason.code, message);
                }
                left_alone.push(LeftAlone {
                    what: name.to_string(),
                    paths: vec![skills.clone()],
                    reason,
                });
            }
        }
    }
    for (known, folder) in looked(here)? {
        let mut products = target.products.iter();
        let skills = known.at(known.skills, &here.home()?, here.env)?;
        let is_known = |(name, path): (&ProductId, &String)| {
            name.as_str() == known.name || is_one_place(Path::new(path), &skills)
        };
        if !folder.is_dir() || products.any(is_known) {
            continue;
        }
        let is_same = |tool: &&Tool| is_one_place(Path::new(&tool.skills), &skills);
        let found = match tools.iter().find(is_same) {
            Some(tool) => {
                let message = format!(
                    "it uses the same skills folder as {0}, so it has the skills of {0}",
                    tool.name
                );
                Err(Error::new(ErrorCode::NameConflict, message))
            }
            None if is_one_place(&here.location.folder().join("skills"), &skills) => {
                let message = "its skills folder is the one where Fleet keeps the skills that it \
                               shares, so nothing can be placed there";
                Err(Error::new(ErrorCode::NameConflict, message))
            }
            None => usable(&skills, here.root),
        };
        match found {
            Ok((path, is_missing)) => tools.push(Tool {
                name: known.name.parse()?,
                skills: path,
                is_new: true,
                is_missing,
            }),
            Err(reason) => left_alone.push(LeftAlone {
                what: known.name.into(),
                paths: vec![skills.to_string_lossy().into_owned()],
                reason,
            }),
        }
    }
    Ok((tools, left_alone))
}

/// Every known tool with the folder that says whether it is here.
pub(super) fn looked(here: &Here<'_>) -> Result<Vec<(&'static Known, PathBuf)>, Error> {
    let home = here.home()?;
    let folder = |known: &'static Known| Ok((known, known.at(known.folder, &home, here.env)?));
    KNOWN.iter().map(folder).collect()
}

/// Whether these are one folder on this disk, also if it has two paths.
fn is_one_place(one: &Path, other: &Path) -> bool {
    let place = |path| {
        let found = std::fs::metadata(path).ok()?;
        Some((found.dev(), found.ino()))
    };
    one == other || place(one).is_some_and(|one| Some(one) == place(other))
}

/// The path to write in the configuration, and whether there is nothing there yet.
fn usable(path: &Path, root: &Path) -> Result<(String, bool), Error> {
    let failed = |e: io::Error| {
        let (code, reason) = unreadable(&e);
        Error::new(code, format!("its skills folder {reason}"))
    };
    let (path, is_missing) = match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => (path.to_owned(), true),
        Err(e) => return Err(failed(e)),
        Ok(found) if found.is_symlink() => (std::fs::canonicalize(path).map_err(failed)?, false),
        Ok(_) => (path.to_owned(), false),
    };
    let Ok(path) = path.into_os_string().into_string() else {
        let message = "the path of its skills folder is not UTF-8";
        return Err(Error::new(ErrorCode::InvalidValue, message));
    };
    if is_missing {
        can_be_made(Path::new(&path)).map_err(|e| {
            let message = format!("its skills folder is not there and cannot be made: {e}");
            Error::new(ErrorCode::NotPermitted, message)
        })?;
    } else {
        placeable(&path, root)?;
    }
    Ok((path, is_missing))
}

/// Whether Fleet can place anything in this folder.
fn placeable(path: &str, root: &Path) -> Result<(), Error> {
    open_folder(path, &real_root(root)?)?;
    may_change(Path::new(path)).map_err(|e| {
        let message = format!("its skills folder cannot be changed by you: {e}");
        Error::new(ErrorCode::NotPermitted, message)
    })
}

/// Whether there can be a folder at this path, where nothing is yet.
fn can_be_made(path: &Path) -> Result<(), Errno> {
    let is_there = |path: &&Path| std::fs::symlink_metadata(path).is_ok();
    let above = path.ancestors().find(is_there).ok_or(Errno::NOENT)?;
    dir::open_path(above)?;
    may_change(above)
}

fn may_change(folder: &Path) -> Result<(), Errno> {
    fs::access(folder, Access::WRITE_OK | Access::EXEC_OK)
}

/// One place where a skill is.
pub(super) struct Copy {
    pub tool: ProductId,
    pub name: String,
    pub path: String,
    /// Where it really is, if that is in none of the folders of the tools.
    pub to: Option<String>,
    /// An error says why Fleet cannot take it.
    pub files: Result<Vec<PackageFile>, Error>,
}

/// Everything in the folders of these tools that is a skill, by its name without upper case:
/// on many disks that is one name. What leads to a release in `releases` is there because of
/// Fleet, so it is left out.
pub(super) fn skills(
    tools: &[Tool],
    releases: &Path,
) -> Result<BTreeMap<String, Vec<Copy>>, Error> {
    let mut all = BTreeMap::<_, Vec<_>>::new();
    let folders = tools.iter().map(|tool| std::fs::canonicalize(&tool.skills));
    let folders: Vec<_> = folders.filter_map(Result::ok).collect();
    for tool in tools {
        // One that cannot be used is refused with its reason later.
        let Ok(folder) = dir::open_path(Path::new(&tool.skills)) else {
            continue;
        };
        let failed = |e: Errno| Error::new(ErrorCode::Unreadable, format!("{}: {e}", tool.skills));
        let mut names = dir::names(&folder).map_err(failed)?;
        names.sort();
        for name in names {
            if name.to_bytes().starts_with(b".") {
                continue;
            }
            let link = fs::readlinkat(&folder, &*name, Vec::new());
            let is_ours = |to: &str| Path::new(to).starts_with(releases);
            if matches!(&link, Ok(to) if to.to_str().is_ok_and(is_ours)) {
                continue;
            }
            let shown = name.to_string_lossy().into_owned();
            let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
            let item = fs::openat(&folder, &*name, flags, Mode::empty());
            let files = match item.and_then(|item| Ok((has_skill_file(&item)?, item))) {
                // A file or something else that is no skill.
                Err(Errno::NOTDIR) | Ok((false, _)) => continue,
                Ok((true, item)) => match config::files_in(&item, &shown) {
                    Ok((files, None)) => Ok(files),
                    Ok((_, Some(empty))) => {
                        let message = format!(
                            "{shown}/{empty} is an empty folder, and Fleet cannot keep that. Take \
                             it away or put a file in it"
                        );
                        Err(Error::new(ErrorCode::InvalidValue, message))
                    }
                    Err((code, reason)) => Err(Error::new(code, reason)),
                },
                Err(Errno::NOENT) if link.is_ok() => {
                    let message = "the link leads to something that is not there";
                    Err(Error::new(ErrorCode::MissingFile, message))
                }
                Err(e) => {
                    let (code, reason) = unreadable(&e.into());
                    Err(Error::new(code, format!("it {reason}")))
                }
            };
            let path = format!("{}/{shown}", tool.skills);
            let real = link.is_ok().then(|| std::fs::canonicalize(&path).ok());
            let real = real.flatten();
            let to = real.filter(|real| !folders.iter().any(|folder| real.starts_with(folder)));
            // One letter can have more than one small or capital form.
            let folded = shown.to_uppercase().to_lowercase();
            all.entry(folded).or_default().push(Copy {
                tool: tool.name.clone(),
                name: shown,
                path,
                to: to.map(|to| to.to_string_lossy().into_owned()),
                files,
            });
        }
    }
    Ok(all)
}

fn has_skill_file(folder: &OwnedFd) -> Result<bool, Errno> {
    match fs::statat(folder, SKILL_FILE, AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => Ok(false),
        found => found.map(|_| true),
    }
}
