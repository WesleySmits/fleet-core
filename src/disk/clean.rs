//! Deletes a folder that can be made or downloaded again, as a step of an
//! [operation](crate::operate). `docs/disk.md` says what a user can rely on.
//!
//! A path only finds the folder. From then on everything goes through folders that
//! are open, so that no link and no other folder can come in its place.

mod git;
mod look;
mod remove;

use std::io::ErrorKind;
use std::path::Path;

pub use look::{Contents, Held, hold};

use super::system;
pub use super::volumes::Whereabouts;
use crate::error::{Error, ErrorCode, quoted};
use crate::model::{FolderTask, MAX_STEPS, Refused, Task};
use crate::operate::{Ask, Found, Tell};

/// The places of this user. A folder that holds one of them is never deleted.
#[derive(Clone, Copy)]
pub struct Places<'a> {
    pub home: Option<&'a Path>,
    /// The state folder.
    pub root: &'a Path,
}

fn refuse<T>(code: ErrorCode, message: impl Into<String>) -> Result<T, Error> {
    Err(Error::new(code, message.into()))
}

/// Said when nobody can tell what happened to a folder.
pub const NOT_THERE: &str = "it is not at its path any more, and Linux cannot tell whether it was \
                             deleted or moved";

/// What each path means here. It changes nothing.
pub fn find(places: Places<'_>, paths: &[String], tell: &mut Ask<'_>) -> Result<Found, Error> {
    if !(1..=MAX_STEPS).contains(&paths.len()) {
        let message = format!("name at least one folder, and at most {MAX_STEPS}");
        return refuse(ErrorCode::InvalidValue, message);
    }
    let (mut found, mut seen) = (Found::default(), Vec::<FolderTask>::new());
    for (at, asked) in paths.iter().enumerate() {
        if paths[..at].contains(asked) {
            continue;
        }
        // Nobody waits any more, which says nothing about the folder.
        let mut stopped = None;
        let looked = look::real(asked).and_then(|path| {
            look::look(places, asked, &path, &mut |progress| {
                tell(progress).inspect_err(|e| stopped = Some(e.clone()))
            })
        });
        if let Some(e) = stopped {
            return Err(e);
        }
        let task = looked.and_then(|(task, _)| {
            let same = |one: &&FolderTask| (one.device, one.inode) == (task.device, task.inode);
            match seen.iter().find(same) {
                Some(same) => refuse(
                    ErrorCode::NameConflict,
                    format!("this is the same folder as {}", quoted(&same.asked)),
                ),
                None => Ok(task),
            }
        });
        match task {
            Ok(task) => seen.push(task),
            Err(error) => found.refused.push(Refused {
                what: asked.clone(),
                error,
            }),
        }
    }
    found.steps = seen.into_iter().map(Task::CleanFolder).collect();
    Ok(found)
}

/// Looks again, directly before it is deleted, and holds on to what it found. `None`
/// if it is gone already.
pub fn check(
    places: Places<'_>,
    planned: &FolderTask,
    tell: &mut Tell<'_>,
) -> Result<Option<Held>, Error> {
    let path = Path::new(&planned.path);
    let whereabouts = whereabouts(planned, false)?;
    if whereabouts != Whereabouts::There {
        // Somebody who sees a folder there has to know that it is not the one that went.
        return match path.symlink_metadata() {
            Ok(_) => refuse(
                ErrorCode::OutdatedPlan,
                "it was deleted or moved, and something else is there now; look at it, and plan \
                 it again",
            ),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                match whereabouts {
                    Whereabouts::Gone => Ok(None),
                    _ => refuse(ErrorCode::OutdatedPlan, NOT_THERE),
                }
            }
            Err(e) => refuse(
                ErrorCode::Unreadable,
                format!("it is gone, and nobody can see what is there now: {e}"),
            ),
        };
    }
    let (now, held) = look::look(places, &planned.asked, path, &mut |progress| {
        tell(progress);
        Ok(())
    })?;
    match difference(planned, &now) {
        None => Ok(Some(held)),
        Some(what) => refuse(
            ErrorCode::OutdatedPlan,
            format!("{what} since this was planned; look at it, and plan it again"),
        ),
    }
}

pub fn remove(held: Held, tell: &mut Tell<'_>) -> Result<(), Error> {
    let next = "Look at it; the same command deletes the rest, if nothing in it changed for 10 \
                minutes";
    remove::remove(held, || next.into(), tell)
}

/// The same for a folder that somebody else judged. See [`remove::remove`].
pub fn remove_all(
    held: Held,
    next: impl FnOnce() -> String,
    tell: &mut Tell<'_>,
) -> Result<(), Error> {
    remove::remove(held, next, tell)
}

/// What is not as it was planned.
fn difference(planned: &FolderTask, now: &FolderTask) -> Option<&'static str> {
    let same = |a: &FolderTask, b: &FolderTask| {
        [
            (
                (&a.path, &a.volume, a.device, a.inode) == (&b.path, &b.volume, b.device, b.inode),
                "another folder came in its place",
            ),
            (a.category == b.category, "it became another kind of folder"),
            (
                (a.files, a.folders, a.disk_bytes) == (b.files, b.folders, b.disk_bytes),
                "something came, went or changed in it",
            ),
            (
                (&a.contents, a.changed_at_ms) == (&b.contents, b.changed_at_ms),
                "something in it changed",
            ),
        ]
        .into_iter()
        .find_map(|(is_same, what)| (!is_same).then_some(what))
    };
    // More can become free by now, because another name of a file has gone.
    let is_less = now.at_least_freed_bytes < planned.at_least_freed_bytes;
    let is_held = match (planned.snapshots, now.snapshots) {
        (Some(before), Some(now)) => now > before,
        (before, now) => before != now,
    };
    same(planned, now)
        .or(is_less.then_some("less of it becomes free than you were told"))
        .or(is_held.then_some("another snapshot holds on to it"))
}

/// Whether this one folder is not there any more, wherever it went. An error if nobody
/// can tell, such as when its disk is not there. `was_deleted` is what [`remove`] proved.
pub fn is_gone(planned: &FolderTask, was_deleted: bool) -> Result<bool, Error> {
    match whereabouts(planned, was_deleted)? {
        Whereabouts::There => Ok(false),
        Whereabouts::Gone => Ok(true),
        Whereabouts::Unknown => refuse(ErrorCode::Unreadable, NOT_THERE),
    }
}

fn whereabouts(planned: &FolderTask, was_deleted: bool) -> Result<Whereabouts, Error> {
    let folder = (planned.device, planned.inode, &*planned.path);
    find_again(&planned.volume, folder, was_deleted)
}

/// Where the folder is that was on this disk with this number and at this path.
pub fn find_again(
    volume: &str,
    (device, inode, path): (u64, u64, &str),
    was_deleted: bool,
) -> Result<Whereabouts, Error> {
    let device = system::device_of(volume, device).map_err(|e| {
        Error::new(
            ErrorCode::Internal,
            format!("cannot look for its disk: {e}"),
        )
    })?;
    let Some(device) = device else {
        return refuse(
            ErrorCode::Unreadable,
            "the disk that it was on is not connected now, so nobody can tell",
        );
    };
    system::whereabouts(device, inode, Path::new(path), was_deleted)
        .map_err(|e| Error::new(ErrorCode::Unreadable, format!("cannot look for it: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::{Category, WayBack};
    use crate::model::Digest;

    fn planned() -> FolderTask {
        FolderTask {
            asked: "/a/target".into(),
            path: "/a/target".into(),
            category: Category::RustTarget,
            way_back: WayBack::Rebuild,
            volume: "0".into(),
            device: 1,
            inode: 2,
            files: 3,
            folders: 4,
            disk_bytes: 5,
            at_least_freed_bytes: Some(5),
            snapshots: Some(1),
            changed_at_ms: 6,
            contents: Digest::of(b"a"),
        }
    }

    #[test]
    fn only_what_is_exactly_as_planned_can_go() {
        assert_eq!(difference(&planned(), &planned()), None);
        let changes: [fn(&mut FolderTask); 14] = [
            |one| one.path = "/b/target".into(),
            |one| one.volume = "1".into(),
            |one| one.device = 9,
            |one| one.inode = 9,
            |one| one.category = Category::NodeModules,
            |one| one.files = 9,
            |one| one.folders = 9,
            |one| one.disk_bytes = 9,
            |one| one.changed_at_ms = 5,
            |one| one.contents = Digest::of(b"b"),
            |one| one.at_least_freed_bytes = Some(4),
            |one| one.at_least_freed_bytes = None,
            |one| one.snapshots = Some(2),
            |one| one.snapshots = None,
        ];
        for (at, change) in changes.iter().enumerate() {
            let mut now = planned();
            change(&mut now);
            assert!(difference(&planned(), &now).is_some(), "{at}");
        }
        let better = FolderTask {
            at_least_freed_bytes: Some(6),
            snapshots: Some(0),
            ..planned()
        };
        assert_eq!(difference(&planned(), &better), None);
    }
}
