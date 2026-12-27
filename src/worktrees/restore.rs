//! Puts a backup of a worktree back. It is [`save`](super::save) the other way round,
//! and stands at every moment on the same ground: what is not in the worktree is in the
//! backup. Nothing is ever replaced, and nothing is deleted.

use std::path::Path;

use rustix::io::Errno;

use super::backup::{self, Backup, TWICE, is_committed};
use super::changes::{Stamp, below};
use super::stop::{self, nobody_works_in};
use super::tree::{Rights, Tree, failed};
use crate::crash;
use crate::error::{Error, ErrorCode, quoted};
use crate::git;
use crate::hands::outdated;
use crate::look::{Here, Progress};
use crate::model::{
    BackupRecord, Committed, Digest, Moved, Refused, RestoreTask, RunId, SavedEntry, Task,
};
use crate::operate::{Ask, Found, Tell};
use crate::store::Store;

/// How many paths a refusal names.
const NAMED: usize = 3;

/// What the last look before the step found.
pub struct Held {
    worktree: Tree,
    backup: Backup,
    /// By their number in the manifest.
    moves: Vec<(usize, Move)>,
}

/// What it takes to put one change back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    /// Its place is free.
    Back,
    /// The version of the commit is in its place, and goes to the backup first.
    Swap,
    /// The version of the commit is in its place and in the backup. That happens if Fleet
    /// was stopped halfway and Git made the file again. The one in the backup makes room,
    /// and then this is a swap.
    SwapAgain,
    /// The file was deleted, so only the version of the commit has to go.
    Aside,
}

/// What putting this backup back would do. It changes nothing.
pub fn find(here: &Here<'_>, run: &RunId, tell: &mut Ask<'_>) -> Result<Found, Error> {
    let looked = recorded(here, run).and_then(|record| look(here, &record, tell));
    // Nobody waits any more, which says nothing about the worktree.
    tell(Progress::default())?;
    Ok(match looked {
        Ok((task, _)) => Found {
            steps: vec![Task::RestoreWorktree(task)],
            refused: Vec::new(),
        },
        Err(error) => Found {
            steps: Vec::new(),
            refused: vec![Refused {
                what: run.to_string(),
                error,
            }],
        },
    })
}

fn recorded(here: &Here<'_>, run: &RunId) -> Result<BackupRecord, Error> {
    let record = match Store::open_existing(here.root)? {
        Some(store) => backup::find(&store, run)?,
        None => None,
    };
    record.ok_or_else(|| {
        let message = format!("there is no backup {run} here; 'fleet worktrees saved' shows them");
        Error::new(ErrorCode::InvalidValue, message)
    })
}

/// Looks again, directly before the step.
pub fn check(here: &Here<'_>, planned: &RestoreTask, tell: &mut Tell<'_>) -> Result<Held, Error> {
    let record = recorded(here, &planned.backup)?;
    let (now, held) = look(here, &record, &mut |progress| {
        tell(progress);
        Ok(())
    })?;
    match now == *planned {
        true => Ok(held),
        false => Err(outdated(
            "the backup or the worktree changed since this was planned; plan it again",
        )),
    }
}

fn look(
    here: &Here<'_>,
    record: &BackupRecord,
    tell: &mut Ask<'_>,
) -> Result<(RestoreTask, Held), Error> {
    let backup = Backup::of(record)?;
    nobody_works_in(here, &record.path, stop::TO_RESTORE, tell).map_err(|e| match e.code {
        ErrorCode::MissingFile => {
            let message = format!(
                "{e}. If you removed this worktree, 'git worktree add' at the same path makes it \
                 again, and then the backup fits"
            );
            Error::new(e.code, message)
        }
        _ => e,
    })?;
    let path = Path::new(&record.path);
    let shared = Tree::open(&git::dirs(path)?.shared)?;
    let around = Path::new(&record.folder).ancestors().nth(2);
    let is_same = around.is_some_and(|around| {
        Tree::open(around).is_ok_and(|around| around.is_same(&shared).unwrap_or(false))
    });
    if !is_same {
        let message = format!(
            "{} is a worktree of another repository now than when this was saved",
            quoted(&record.path)
        );
        return Err(Error::new(ErrorCode::WrongTarget, message));
    }
    let worktree = Tree::open(path)?;
    if worktree.device()? != backup.own.device()? {
        let message = format!(
            "{} is on another disk now than its backup. Fleet could only copy it, and does not do \
             that",
            quoted(&record.path)
        );
        return Err(Error::new(ErrorCode::NotPermitted, message));
    }
    let (mut moves, mut moved, mut stamps) = (Vec::new(), Moved::default(), Vec::new());
    let (mut in_the_way, mut count) = (Vec::new(), 0);
    for (at, entry) in backup.manifest.entries.iter().enumerate() {
        tell(Progress {
            items: at as u64,
            ..Progress::default()
        })?;
        match what_to_do(&backup, &worktree, entry) {
            Ok(None) => {}
            Ok(Some((how, seen))) => {
                moves.push((at, how));
                moved.add(&entry.path, entry.kind, entry.disk_bytes);
                let inside = match entry.is_folder {
                    true => Some(below(&backup.files.at(&entry.path), tell)?),
                    false => None,
                };
                stamps.push((&entry.path, how, seen, inside));
            }
            Err(e) => {
                count += 1;
                if in_the_way.len() < NAMED {
                    in_the_way.push(e.to_string());
                }
            }
        }
    }
    if count > 0 {
        let more = match count - in_the_way.len() {
            0 => String::new(),
            more => format!("; and {more} more"),
        };
        let message = format!(
            "nothing was put back, because {}{more}",
            in_the_way.join("; ")
        );
        return Err(Error::new(ErrorCode::AlreadyExists, message));
    }
    if moves.is_empty() {
        let message = "nothing in this backup is left to put back. It was put back already, or \
                       never moved";
        return Err(Error::new(ErrorCode::InvalidValue, message));
    }
    let task = RestoreTask {
        backup: record.backup.clone(),
        saved_at_ms: record.saved_at_ms,
        folder: record.folder.clone(),
        path: record.path.clone(),
        moved,
        contents: Digest::of(format!("{stamps:?}").as_bytes()),
    };
    let held = Held {
        worktree,
        backup,
        moves,
    };
    Ok((task, held))
}

/// What is in the backup, and in its place in the worktree.
type Both = [Option<Stamp>; 2];

/// `None` if this one is back already. An error says what is in the way.
fn what_to_do(
    backup: &Backup,
    worktree: &Tree,
    entry: &SavedEntry,
) -> Result<Option<(Move, Both)>, Error> {
    let path = &*entry.path;
    let stamp = |tree: &Tree| {
        let seen = tree.stat(path).map_err(|e| failed(&tree.at(path), e))?;
        Ok::<_, Error>(seen.map(Stamp::from))
    };
    let (saved, there) = (stamp(&backup.files)?, stamp(worktree)?);
    let aside = stamp(&backup.committed)?;
    let both = [saved, there];
    let refuse = |message: String| Err(Error::new(ErrorCode::AlreadyExists, message));
    let shown = |tree: &Tree| quoted(&tree.at(path).to_string_lossy());
    if entry.has_file() && saved.is_none() {
        return Ok(None);
    }
    let Some(committed) = &entry.committed else {
        return match there {
            None => Ok(Some((Move::Back, both))),
            Some(_) => refuse(format!("{} is there already", shown(worktree))),
        };
    };
    if aside.is_some() {
        // It went aside before, or never came. If it is not the version of the commit,
        // Fleet was stopped before it could see that, and it is a file of the user.
        if !same(&backup.committed, path, committed)? {
            return refuse(format!(
                "a file of yours is in the backup at {}, where the version of the commit belongs; \
                 move it away",
                shown(&backup.committed)
            ));
        }
        return match there {
            _ if !entry.has_file() => Ok(None),
            None => Ok(Some((Move::Back, both))),
            Some(_) if !same(worktree, path, committed)? => {
                refuse(format!("a newer file is at {}", shown(worktree)))
            }
            Some(_) => {
                let twice = format!("{TWICE}/{path}");
                let room = backup.own.stat(&twice);
                match room.map_err(|e| failed(&backup.own.at(&twice), e))? {
                    None => Ok(Some((Move::SwapAgain, both))),
                    Some(_) => refuse(format!(
                        "{} is there already, from another time that this was stopped; you can \
                         move it away",
                        quoted(&backup.own.at(&twice).to_string_lossy())
                    )),
                }
            }
        };
    }
    match there {
        None if entry.has_file() => Ok(Some((Move::Back, both))),
        None => Ok(None),
        Some(_) if !same(worktree, path, committed)? => refuse(format!(
            "{} is not as it was after the save; move it away and try again",
            shown(worktree)
        )),
        Some(_) if entry.has_file() => Ok(Some((Move::Swap, both))),
        Some(_) => Ok(Some((Move::Aside, both))),
    }
}

fn same(tree: &Tree, path: &str, committed: &Committed) -> Result<bool, Error> {
    is_committed(tree, path, committed).map_err(|e| failed(&tree.at(path), e))
}

/// Takes the step. It stops at the first thing that is not as expected.
pub fn restore(held: Held, tell: &mut Tell<'_>) -> Result<(), Error> {
    let entries = &held.backup.manifest.entries;
    let mut result = Ok(());
    for (count, (at, how)) in held.moves.iter().enumerate() {
        tell(Progress {
            items: count as u64,
            at: Some(entries[*at].path.clone()),
            ..Progress::default()
        });
        result = held.put_back(&entries[*at], *how);
        if result.is_err() {
            break;
        }
    }
    let paths = held.moves.iter().map(|(at, _)| &*entries[*at].path);
    let mut troubles = Vec::from_iter(result.err());
    for tree in [&held.worktree, &held.backup.files, &held.backup.committed] {
        troubles.extend(tree.hand_over(paths.clone()).err());
    }
    troubles.extend(held.worktree.sync().err());
    stop::together(troubles).map_or(Ok(()), Err)
}

impl Held {
    fn put_back(&self, entry: &SavedEntry, how: Move) -> Result<(), Error> {
        let path = &*entry.path;
        let here = |e| match e {
            Errno::EXIST => {
                let message = format!(
                    "something new came at {} at that moment, and stays. Fleet stopped there, and \
                     the rest is still in the backup",
                    quoted(&self.worktree.at(path).to_string_lossy())
                );
                Error::new(ErrorCode::AlreadyExists, message)
            }
            e => failed(&self.worktree.at(path), e),
        };
        if how == Move::SwapAgain {
            self.make_room(path)?;
        }
        if how != Move::Back
            && let Some(committed) = &entry.committed
        {
            self.set_aside(path, committed)?;
        }
        if how == Move::Aside {
            return Ok(());
        }
        let from = self.backup.files.spot(path);
        let from = from.map_err(|e| failed(&self.backup.files.at(path), e))?;
        let to = self.worktree.made_spot(path, Rights::Usual).map_err(here)?;
        crash::point("before a change comes back");
        from.move_to(&to).map_err(here)?;
        crash::point("after a change came back");
        Ok(())
    }

    /// Moves the version of the commit that is in the backup. Nothing is deleted.
    fn make_room(&self, path: &str) -> Result<(), Error> {
        let twice = self.backup.own.make(TWICE)?;
        let from = self.backup.committed.spot(path);
        let from = from.map_err(|e| failed(&self.backup.committed.at(path), e))?;
        let to = twice.made_spot(path, Rights::Private);
        let to = to.map_err(|e| failed(&twice.at(path), e))?;
        crash::point("before the version in the backup makes room");
        from.move_to(&to).map_err(|e| failed(&twice.at(path), e))?;
        crash::point("after the version in the backup made room");
        twice.hand_over(std::iter::once(path))
    }

    /// Only after the file went aside nobody else can put another one in its place. So it
    /// is compared then, and goes back if it is not what it should be.
    fn set_aside(&self, path: &str, committed: &Committed) -> Result<(), Error> {
        let here = |e| failed(&self.worktree.at(path), e);
        let there = |e| failed(&self.backup.committed.at(path), e);
        let from = self.worktree.spot(path).map_err(here)?;
        let to = self.backup.committed.made_spot(path, Rights::Private);
        let to = to.map_err(there)?;
        crash::point("before the version of the commit goes aside");
        from.move_to(&to).map_err(here)?;
        crash::point("after the version of the commit went aside");
        if is_committed(&self.backup.committed, path, committed).map_err(there)? {
            return Ok(());
        }
        let shown = quoted(&self.worktree.at(path).to_string_lossy());
        let message = match to.move_to(&from) {
            Ok(()) => format!(
                "somebody changed {shown} at that moment. It is there again, and Fleet stopped"
            ),
            Err(_) => format!(
                "somebody changed {shown} at that moment, and made a new one. The one before it is \
                 at {}",
                quoted(&self.backup.committed.at(path).to_string_lossy())
            ),
        };
        crash::point("after it went back");
        Err(outdated(&message))
    }
}

/// Whether all of it is in the worktree again, by looking.
pub fn is_restored(planned: &RestoreTask) -> Result<bool, Error> {
    let folder = Path::new(&planned.folder);
    let backup = Backup::open(folder, &planned.backup, &planned.path)?;
    let worktree = Tree::open(Path::new(&planned.path))?;
    for entry in &backup.manifest.entries {
        let path = &*entry.path;
        let is_back = match &entry.committed {
            // The file has to be gone, and what went aside for that has to be right.
            Some(committed) if !entry.has_file() => match backup.has(entry)? {
                true => worktree.stat(path).map(|there| there.is_none()),
                false => is_committed(&backup.committed, path, committed),
            }
            .map_err(|e| failed(&worktree.at(path), e))?,
            _ => !backup.has(entry)?,
        };
        if !is_back {
            return Ok(false);
        }
    }
    Ok(true)
}
