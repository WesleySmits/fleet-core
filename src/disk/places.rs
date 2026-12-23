//! Where a scan begins, and where it does not go by itself.

use std::collections::BTreeSet;
use std::fs::Metadata;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use super::system;
use crate::error::{Error, ErrorCode, quoted};

/// Which folder it is, whatever path led to it.
pub type Identity = (u64, u64);

#[derive(Debug, Default)]
pub struct Start {
    /// Without links in them, and none is inside another one.
    pub roots: Vec<Root>,
    pub home: Option<Home>,
    /// What was asked for by name.
    pub named: BTreeSet<Identity>,
    /// Where it should have begun too, and why it cannot.
    pub lost: Vec<(PathBuf, Error)>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Root {
    pub path: PathBuf,
    /// A scan of it stays on this one.
    pub device: u64,
}

#[derive(Debug)]
pub struct Home {
    pub path: PathBuf,
    pub identity: Identity,
}

fn identity(data: &Metadata) -> Identity {
    (data.dev(), data.ino())
}

/// The folder behind a path. A link in or at the end of it is followed.
fn folder(path: &Path) -> Result<(PathBuf, Metadata), Error> {
    let real = path.canonicalize();
    let found = real.and_then(|real| real.metadata().map(|data| (real, data)));
    let failed = |code, why: &str| Error::new(code, format!("cannot scan {path:?}: {why}"));
    match found {
        Ok((_, data)) if !data.is_dir() => Err(failed(ErrorCode::InvalidValue, "it is no folder")),
        Ok(found) => Ok(found),
        Err(e) => {
            let code = match e.kind() {
                ErrorKind::NotFound => ErrorCode::MissingFile,
                ErrorKind::PermissionDenied => ErrorCode::Unreadable,
                _ => ErrorCode::Internal,
            };
            Err(failed(code, &e.to_string()))
        }
    }
}

/// Without paths this is the home folder, and `Projects` in it if that leads to
/// another place.
pub fn start(paths: &[String], home: Option<&Path>) -> Result<Start, Error> {
    let home = home.filter(|home| home.is_absolute()).map(folder);
    let (mut chosen, mut lost) = (Vec::new(), Vec::new());
    for path in paths {
        chosen.push(folder(Path::new(path))?);
    }
    let named = chosen.iter().map(|(_, data)| identity(data)).collect();
    if chosen.is_empty() {
        let missing = || {
            let message = "HOME is not set to an absolute path, so name a folder with --path";
            Error::new(ErrorCode::InvalidValue, message)
        };
        let home = home.clone().ok_or_else(missing)??;
        let projects = home.0.join("Projects");
        chosen.push(home);
        if projects.is_symlink() {
            match folder(&projects) {
                Ok(found) => chosen.push(found),
                // A link to a file counts itself, and leads to no folder.
                Err(e) if e.code == ErrorCode::InvalidValue => {}
                Err(e) => lost.push((projects.clone(), behind(&projects, &e))),
            }
        }
    }
    let home = home.and_then(Result::ok).map(|(path, data)| Home {
        identity: identity(&data),
        path,
    });
    Ok(Start {
        roots: apart(chosen),
        home,
        named,
        lost,
    })
}

/// Why nobody knows what is behind this link. The disk that it leads to can be one
/// that is not connected.
fn behind(link: &Path, why: &Error) -> Error {
    let to = link.read_link().unwrap_or_default();
    let message = format!(
        "nothing of {} counts, because it cannot be read now; is its disk connected? {why}",
        quoted(&to.to_string_lossy())
    );
    Error::new(why.code, message)
}

/// Leaves out each folder that a scan of another one reaches too.
fn apart(chosen: Vec<(PathBuf, Metadata)>) -> Vec<Root> {
    let all: BTreeSet<_> = chosen.iter().map(|(_, data)| identity(data)).collect();
    let mut seen = BTreeSet::new();
    let is_reached = |path: &Path, data: &Metadata| {
        // A scan stays on one file system, so it does not come here through another.
        let above = path.ancestors().skip(1).map_while(|path| {
            let above = path.metadata().ok()?;
            (above.dev() == data.dev()).then(|| identity(&above))
        });
        // On a Mac, `/Users` is on another disk than `/`, and that disk also has a
        // place of its own.
        let top = system::disk_of(path).and_then(|top| top.metadata().ok());
        let top = top.filter(|top| top.dev() == data.dev() && identity(top) != identity(data));
        let mut above = above.chain(top.iter().map(identity));
        above.any(|above| all.contains(&above))
    };
    let mut roots: Vec<_> = chosen
        .into_iter()
        .filter(|(path, data)| seen.insert(identity(data)) && !is_reached(path, data))
        .map(|(path, data)| Root {
            path,
            device: data.dev(),
        })
        .collect();
    roots.sort_by(|a, b| a.path.cmp(&b.path));
    roots
}

/// The deepest place below, counted in names from the home folder.
pub const DEEPEST: usize = 4;

/// Whether macOS asks the user before a program without full access may read this
/// folder. `below` is its path from the home folder.
pub fn would_ask(below: &str) -> bool {
    const PLACES: [&str; 11] = [
        "Desktop",
        "Documents",
        "Downloads",
        "Library/Application Support/AddressBook",
        "Library/Calendars",
        "Library/CloudStorage",
        "Library/Containers",
        "Library/Daemon Containers",
        "Library/Group Containers",
        "Library/Mobile Documents",
        "Library/Reminders",
    ];
    let is_photos = below.starts_with("Pictures/") && below.ends_with(".photoslibrary");
    is_photos || PLACES.contains(&below)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;

    fn found(start: Start) -> Vec<PathBuf> {
        start.roots.into_iter().map(|root| root.path).collect()
    }

    #[test]
    fn a_folder_that_is_reached_twice_is_scanned_once() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        fs::create_dir_all(top.join("a/b")).unwrap();
        fs::create_dir(top.join("ab")).unwrap();
        fs::write(top.join("file"), "x").unwrap();
        symlink(top.join("a"), top.join("link")).unwrap();
        let text = |name: &str| top.join(name).to_str().unwrap().to_owned();
        let roots = |names: &[&str]| {
            let paths: Vec<_> = names.iter().map(|name| text(name)).collect();
            start(&paths, None).map(found)
        };
        assert_eq!(roots(&["link"]).unwrap(), [top.join("a")]);
        assert_eq!(roots(&["a/b", "a", "link"]).unwrap(), [top.join("a")]);
        let two = [top.join("a"), top.join("ab")];
        assert_eq!(roots(&["ab", "a"]).unwrap(), two);
        assert_eq!(roots(&["file"]).unwrap_err().code, ErrorCode::InvalidValue);
        assert_eq!(roots(&["none"]).unwrap_err().code, ErrorCode::MissingFile);
        assert_eq!(roots(&[]).unwrap_err().code, ErrorCode::InvalidValue);
    }

    #[test]
    fn projects_on_another_disk_belong_to_the_home_folder() {
        let scratch = tempfile::tempdir().unwrap();
        let top = scratch.path().canonicalize().unwrap();
        let (home, disk) = (top.join("home"), top.join("disk"));
        fs::create_dir_all(home.join("inside")).unwrap();
        fs::create_dir(&disk).unwrap();
        let link = home.join("Projects");
        let roots = || found(start(&[], Some(&home)).unwrap());
        for (target, expected) in [
            (home.join("inside"), vec![home.clone()]),
            (disk.clone(), vec![disk, home.clone()]),
        ] {
            symlink(target, &link).unwrap();
            assert_eq!(roots(), expected);
            fs::remove_file(&link).unwrap();
        }
        fs::create_dir(&link).unwrap();
        assert_eq!(roots(), std::slice::from_ref(&home));
        fs::remove_dir(&link).unwrap();

        // A disk that is not connected is told, and a file is no folder.
        for (target, lost) in [("nowhere", 1), ("file", 0)] {
            fs::write(top.join("file"), "x").unwrap();
            symlink(top.join(target), &link).unwrap();
            let start = start(&[], Some(&home)).unwrap();
            assert_eq!(start.lost.len(), lost, "{target}");
            assert!(start.lost.iter().all(|(path, _)| *path == link));
            assert_eq!(found(start), std::slice::from_ref(&home));
            fs::remove_file(&link).unwrap();
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_of_the_disk_of_the_user_is_not_scanned_again_with_all_of_it() {
        let all = system::disk_of(Path::new("/Users")).unwrap();
        let all = all.to_str().unwrap();
        let roots = |paths: [&str; 2]| found(start(&paths.map(String::from), None).unwrap());
        assert_eq!(roots([all, "/Users"]), [Path::new(all)]);
        assert_eq!(roots(["/Users", all]), [Path::new(all)]);
        assert_eq!(roots(["/Users", "/Library"]).len(), 2);
        // And a disk that was named twice stays.
        assert_eq!(roots([all, all]), [Path::new(all)]);
    }

    #[test]
    fn it_knows_where_macos_would_ask() {
        for place in ["Desktop", "Library/Containers", "Pictures/x.photoslibrary"] {
            assert!(would_ask(place), "{place}");
            assert!(place.split('/').count() <= DEEPEST);
        }
        for place in ["", "Library", "Projects/Desktop", "Pictures", "Desktop/x"] {
            assert!(!would_ask(place), "{place}");
        }
    }
}
