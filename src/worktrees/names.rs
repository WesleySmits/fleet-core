//! Whether Git keeps something under another spelling of its name. For most disks of a
//! Mac `Side` and `side` are the same file, and so are the two ways to write an accent.
//! For Git they are not. So a file can look new that is the only one of a file that Git
//! keeps.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use super::changes::{InPlace, in_its_place};
use super::look::at;
use crate::error::Error;
use crate::git::Git;

/// The first of these new files and folders for which Git has another name: that one, and
/// the one in the folder.
pub fn kept_as<'a>(
    git: &Git,
    folder: &Path,
    new: impl Iterator<Item = &'a str>,
) -> Result<Option<(String, String)>, Error> {
    let (mut files, mut small) = (BTreeMap::new(), BTreeSet::new());
    let mut is_plain = true;
    for path in new {
        let Some(stat) = at(&folder.join(path))? else {
            continue;
        };
        let names: &mut Vec<_> = files.entry((stat.dev(), stat.ino())).or_default();
        names.push(path);
        small.insert(path.as_bytes().to_ascii_lowercase());
        is_plain &= path.is_ascii();
    }
    let mut found = None;
    if files.is_empty() {
        return Ok(found);
    }
    // They come sorted, so most have the same folders as the one before.
    let mut before = PathBuf::new();
    git.kept(folder, &mut |path| {
        for part in path.ancestors() {
            let name = part.as_os_str().as_bytes();
            if found.is_some() || name.is_empty() || before.starts_with(part) {
                break;
            }
            // Only the disk knows which letters are the same, but not every file has to
            // be looked at for that.
            if is_plain && name.is_ascii() && !small.contains(&name.to_ascii_lowercase()) {
                continue;
            }
            let Some(there) = at(&folder.join(part))? else {
                continue;
            };
            let Some(names) = files.get(&(there.dev(), there.ino())) else {
                continue;
            };
            let is_part = |name: &&&str| OsStr::new(name) == part;
            let another = names.iter().find(|name| !is_part(name));
            if another.is_none() && there.nlink() == 1 {
                continue;
            }
            // An ordinary hard link has names that all stay what they are. So the disk has to
            // have each of them, also the one that Git was told and the disk lost again.
            for name in names.iter().map(Path::new).chain([part]) {
                let other = match in_its_place(folder, name)? {
                    InPlace::Other(other) => other.to_string_lossy().into_owned(),
                    InPlace::Nothing if name == part && another.is_some() => {
                        another.map_or_else(String::new, |name| (*name).to_owned())
                    }
                    InPlace::Nothing | InPlace::Same => continue,
                };
                found = Some((name.to_string_lossy().into_owned(), other));
            }
        }
        before = path.into();
        Ok(())
    })?;
    Ok(found)
}
