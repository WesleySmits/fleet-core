//! What is on this computer already. Changes nothing, and follows no link out of a skill.

use std::collections::BTreeMap;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use rustix::fs::{self, AtFlags, Mode, OFlags};
use rustix::io::Errno;

use super::{Here, LeftAlone, Tool};
use crate::config::{self, unreadable};
use crate::error::{Error, ErrorCode};
use crate::model::{DesiredTarget, PackageFile, ProductId, SKILL_FILE};
use crate::plan::{open_folder, real_root};
use crate::products::{KNOWN, Known};
use crate::store::dir;

/// The products of the configuration as they are, and the known tools that it does not
/// have yet.
pub(super) fn tools(
    here: &Here<'_>,
    target: &DesiredTarget,
) -> Result<(Vec<Tool>, Vec<LeftAlone>), Error> {
    let of_config = |(name, skills): (&ProductId, &String)| Tool {
        name: name.clone(),
        skills: skills.clone(),
        is_new: false,
        is_missing: false,
    };
    let mut tools: Vec<_> = target.products.iter().map(of_config).collect();
    let mut left_alone = Vec::new();
    for (known, folder) in looked(here)? {
        let has_name = |tool: &Tool| tool.name.as_str() == known.name;
        if !folder.is_dir() || tools.iter().any(has_name) {
            continue;
        }
        let skills = known.at(known.skills, &here.home()?, here.env)?;
        let is_same = |tool: &&Tool| is_one_place(Path::new(&tool.skills), &skills);
        let found = match tools.iter().find(is_same) {
            Some(tool) if !tool.is_new => continue,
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
    if !is_missing {
        open_folder(&path, &real_root(root)?)?;
    }
    Ok((path, is_missing))
}

/// One place where a skill is.
pub(super) struct Copy {
    pub tool: ProductId,
    pub path: String,
    /// An error says why Fleet cannot take it.
    pub files: Result<Vec<PackageFile>, Error>,
}

/// Everything in the folders of these tools that is a skill, by its name. What leads to a
/// release in `releases` is there because of Fleet, so it is left out.
pub(super) fn skills(
    tools: &[Tool],
    releases: &Path,
) -> Result<BTreeMap<String, Vec<Copy>>, Error> {
    let mut all = BTreeMap::<_, Vec<_>>::new();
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
                Ok((true, item)) => config::files_in(&item, &shown)
                    .map_err(|(code, reason)| Error::new(code, reason)),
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
            all.entry(shown).or_default().push(Copy {
                tool: tool.name.clone(),
                path,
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
