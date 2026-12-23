//! Finds repositories below some folders. It looks at names only.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use crate::config::unreadable;
use crate::error::{Error, ErrorCode};
use crate::git::is_bare;
use crate::look::Progress;
use crate::model::{Problems, Root};

/// How many folders a repository can be below a root.
const MAX_DEPTH: usize = 5;

/// A root with more folders than this is not a folder with projects.
const MAX_FOLDERS: u64 = 100_000;

/// Folders that programs fill, and that can be very large. One of these can be a
/// repository itself, and so can a hidden one, but Fleet does not look below them.
const FILLED: [&str; 8] = [
    "node_modules",
    "target",
    "vendor",
    "venv",
    "Pods",
    "DerivedData",
    "Library",
    "__pycache__",
];

/// What the roots hold.
#[derive(Debug, Default)]
pub struct Places {
    pub roots: Vec<Root>,
    /// Canonical paths of checkouts and bare repositories.
    pub repositories: BTreeSet<String>,
    /// Folders that could not be read, or not completely.
    pub unread: Vec<String>,
    pub problems: Problems,
}

/// `known` are the roots as they were before, and `home` the device of the home
/// folder. Gives an error only if `tell` does.
pub fn find(
    roots: &[String],
    known: &[Root],
    home: Option<u64>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Places, Error> {
    let mut places = Places::default();
    let mut folders = 0;
    for path in roots {
        let mut root = Root {
            path: path.clone(),
            real_path: None,
            is_other_disk: None,
        };
        let before = known.iter().find(|root| root.path == *path);
        match open(path) {
            Err(e) => places.problems.add(e),
            Ok((real, device)) => {
                let mut walk = Walk {
                    places: &mut places,
                    device,
                    left: MAX_FOLDERS,
                    folders: &mut folders,
                };
                walk.root(&real, tell)?;
                let is_other = home.map(|home| home != device);
                match still_there(path, (&real, device), before, is_other, &places) {
                    Err(e) => places.problems.add(e),
                    Ok(()) => {
                        root.real_path = Some(real);
                        root.is_other_disk = is_other;
                    }
                }
            }
        }
        places.roots.push(root);
    }
    Ok(places)
}

/// The real path and device of a root. Links are followed here, and nowhere below.
fn open(path: &str) -> Result<(String, u64), Error> {
    let wrong = |e: &io::Error| {
        let (code, reason) = unreadable(e);
        let hint = match code {
            ErrorCode::MissingFile => {
                "; is its disk there? The list 'projects' of this computer in fleet.toml says \
                 where to look"
            }
            _ => "",
        };
        Error::new(code, format!("the folder {path} {reason}{hint}"))
    };
    let real = fs::canonicalize(path).map_err(|e| wrong(&e))?;
    let stat = fs::metadata(&real).map_err(|e| wrong(&e))?;
    if !stat.is_dir() {
        let message = format!("{path} is not a folder");
        return Err(Error::new(ErrorCode::InvalidValue, message));
    }
    let real = real.into_os_string().into_string().map_err(|_| {
        let message = format!("{path} leads to a folder with a name that is not UTF-8");
        Error::new(ErrorCode::InvalidValue, message)
    })?;
    Ok((real, stat.dev()))
}

/// Whether what was read is the root that people know. A disk can go away while it is
/// read, and then the rest of it only seems to be empty.
fn still_there(
    path: &str,
    (real, device): (&str, u64),
    before: Option<&Root>,
    is_other_disk: Option<bool>,
    places: &Places,
) -> Result<(), Error> {
    let away = |message: String| Err(Error::new(ErrorCode::MissingFile, message));
    if !open(path).is_ok_and(|now| (now.0.as_str(), now.1) == (real, device)) {
        return away(format!("the folder {path} changed or went away on the way"));
    }
    // The folder where a disk used to be can hold a file that something left there.
    let was_elsewhere = before.is_some_and(|root| root.is_other_disk == Some(true));
    let has_projects = || {
        let mut all = places.repositories.iter();
        all.any(|repository| Path::new(repository).starts_with(real))
    };
    if was_elsewhere && is_other_disk == Some(false) && !has_projects() {
        return away(format!(
            "the disk of {path} is not there, only a folder without projects"
        ));
    }
    Ok(())
}

struct Walk<'a> {
    places: &'a mut Places,
    device: u64,
    left: u64,
    folders: &'a mut u64,
}

/// What Fleet needs to know about one folder.
#[derive(Default)]
struct Contents {
    folders: Vec<PathBuf>,
    has_git: bool,
    can_be_bare: bool,
}

impl Walk<'_> {
    fn root(
        &mut self,
        root: &str,
        tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut open = vec![(PathBuf::from(root), 0)];
        while let Some((folder, depth)) = open.pop() {
            *self.folders += 1;
            tell(Progress {
                items: *self.folders,
                bytes: 0,
                at: Some(folder.display().to_string()),
            })?;
            let Some(left) = self.left.checked_sub(1) else {
                self.places.unread.push(root.into());
                let message = format!("{root} has more than {MAX_FOLDERS} folders");
                let error = Error::new(ErrorCode::MessageTooLarge, message);
                self.places.problems.add(error);
                return Ok(());
            };
            self.left = left;
            let contents = match self.read(&folder) {
                Ok(contents) => contents,
                // Gone in the meantime.
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    let (code, reason) = unreadable(&e);
                    let message = format!("{} {reason}", folder.display());
                    self.unread(&folder, Error::new(code, message));
                    continue;
                }
            };
            let is_repository = contents.has_git || (contents.can_be_bare && is_bare(&folder));
            if is_repository {
                self.add(&folder);
            }
            // A root can be a repository with all others in it.
            let goes_on = !is_repository || depth == 0;
            for inner in contents.folders {
                let is_filled = inner.file_name().is_none_or(is_filled);
                if goes_on && !is_filled {
                    if depth < MAX_DEPTH {
                        open.push((inner, depth + 1));
                    }
                } else if depth < MAX_DEPTH {
                    self.look_at(&inner);
                }
            }
        }
        Ok(())
    }

    /// A folder directly in another repository, or one that is skipped. It counts if
    /// it is a repository itself. Not if `.git` is a file: that is a submodule, or a
    /// checkout that its own repository knows.
    fn look_at(&mut self, folder: &Path) {
        use io::ErrorKind::{NotADirectory, NotFound};
        match fs::metadata(folder.join(".git")) {
            Ok(found) if found.is_dir() => self.add(folder),
            Ok(_) => {}
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => {}
            Err(e) => {
                let (code, reason) = unreadable(&e);
                let message = format!("{} {reason}", folder.display());
                self.unread(folder, Error::new(code, message));
            }
        }
    }

    fn read(&self, folder: &Path) -> io::Result<Contents> {
        // Another disk below a root is not part of it.
        if fs::symlink_metadata(folder)?.dev() != self.device {
            return Ok(Contents::default());
        }
        let mut contents = Contents::default();
        let mut parts = 0;
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == ".git" {
                contents.has_git = true;
                continue;
            }
            parts += u8::from(name == "HEAD" || name == "objects" || name == "refs");
            if entry.file_type()?.is_dir() {
                contents.folders.push(entry.path());
            }
        }
        contents.can_be_bare = parts == 3;
        Ok(contents)
    }

    fn add(&mut self, folder: &Path) {
        match folder.to_str() {
            Some(path) => {
                self.places.repositories.insert(path.into());
            }
            None => {
                let message = format!("{} has a name that is not UTF-8", folder.display());
                self.unread(folder, Error::new(ErrorCode::InvalidValue, message));
            }
        }
    }

    fn unread(&mut self, folder: &Path, error: Error) {
        self.places.problems.add(error);
        self.places.unread.push(folder.display().to_string());
    }
}

fn is_filled(name: &OsStr) -> bool {
    name.as_encoded_bytes().starts_with(b".") || FILLED.iter().any(|filled| name == *filled)
}
