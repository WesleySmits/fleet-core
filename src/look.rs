//! Questions about this computer that take more than measuring it. The same code
//! answers a person here and [the worker](crate::worker) for another computer.
//! `docs/readers.md` says what every reader has to keep to.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::computer::{self, Computer};
use crate::disk::{self, Disk};
use crate::error::{Error, ErrorCode};
use crate::model::{CheckoutId, DevTool, Millis};
use crate::placed::{self, One, Placed, Places};
use crate::processes::{self, Processes};
use crate::projects::{self, Projects};
use crate::services::{self, Services};
use crate::snapshots::{self, Disks, Snapshots};
use crate::status::{self, OwnHistory};
use crate::tools::{self, Brew, Tools};
use crate::worktrees::backup::{self, Backups};
use crate::worktrees::changes::{self, WorktreeChanges};
use crate::worktrees::{self, Refresh, Worktrees};

/// Everything that can be asked. It is a closed list, and none of it holds a
/// command, a program or an option of one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Question {
    /// Which computer this is.
    Computer,
    /// What it measured itself in the last day, for whatever asked for it there.
    History,
    /// What runs now, without arguments.
    Processes,
    /// What works in the background: services, timers and containers.
    Services,
    /// The Git projects. With `refresh` it looks in these folders, or in the usual
    /// one if there are none. Otherwise it only gives what is stored.
    Projects { refresh: bool, roots: Vec<String> },
    /// Where the space on its disks goes.
    Disk(disk::Ask),
    /// The snapshots of its volumes.
    Snapshots,
    /// How it has these tools, which the owner wants everywhere.
    Tools { tools: Vec<DevTool> },
    /// Which worktrees can go. If the projects are not known yet, `refresh` looks for
    /// them in these folders first. With `pull_requests` it also asks GitHub about work
    /// that is not merged.
    Worktrees {
        refresh: bool,
        roots: Vec<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        pull_requests: bool,
    },
    /// What is in this worktree that no commit has.
    WorktreeChanges { worktree: CheckoutId },
    /// The backups that Fleet made of such changes.
    Backups,
    /// What is in the skills folders and instruction files that Fleet may use here, or
    /// only this one with its files.
    Placed { one: Option<One> },
}

/// The answer to the question with the same name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
// There is one at a time.
#[allow(clippy::large_enum_variant)]
pub enum Seen {
    Computer(Computer),
    History(Box<OwnHistory>),
    Processes(Processes),
    Services(Services),
    Projects(Projects),
    Disk(Disk),
    Snapshots(Snapshots),
    Tools(Tools),
    Worktrees(Worktrees),
    WorktreeChanges(WorktreeChanges),
    Backups(Backups),
    Placed(Placed),
}

impl Seen {
    pub fn answers(&self, question: &Question) -> bool {
        matches!(
            (question, self),
            (Question::Computer, Self::Computer(_))
                | (Question::History, Self::History(_))
                | (Question::Processes, Self::Processes(_))
                | (Question::Services, Self::Services(_))
                | (Question::Projects { .. }, Self::Projects(_))
                | (Question::Disk(_), Self::Disk(_))
                | (Question::Snapshots, Self::Snapshots(_))
                | (Question::Tools { .. }, Self::Tools(_))
                | (Question::Worktrees { .. }, Self::Worktrees(_))
                | (Question::WorktreeChanges { .. }, Self::WorktreeChanges(_))
                | (Question::Backups, Self::Backups(_))
                | (Question::Placed { .. }, Self::Placed(_))
        )
    }
}

impl Question {
    /// Whether it can take longer than [`remote::LIMIT`](crate::remote::LIMIT).
    /// Then the other computer gets that time again each time that it says how far
    /// it is, without an end.
    pub fn is_slow(&self) -> bool {
        match self {
            Self::Computer
            | Self::History
            | Self::Processes
            | Self::Services
            | Self::Snapshots
            | Self::Tools { .. }
            | Self::Backups => false,
            // What is stored is there at once.
            Self::Projects { refresh, .. } | Self::Worktrees { refresh, .. } => *refresh,
            Self::Disk(ask) => ask.refresh,
            // It reads all names in the worktree.
            Self::WorktreeChanges { .. } => true,
            // It reads all files that Fleet placed.
            Self::Placed { .. } => true,
        }
    }
}

/// How far a question is that takes long. Only to show: the numbers can stand
/// still, and nobody knows how much there is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Progress {
    pub items: u64,
    pub bytes: u64,
    /// What it is looking at. It can hold any character, so quote it.
    pub at: Option<String>,
}

/// What a reader needs to know about where it runs.
#[derive(Clone, Copy)]
pub struct Here<'a> {
    /// The state folder. It can be missing.
    pub root: &'a Path,
    pub home: Option<&'a Path>,
    pub clock: fn() -> Millis,
    /// For [`Question::Placed`]. It comes from the configuration or the pairing here, and
    /// never from the question.
    pub places: Option<&'a Places>,
}

/// Looks, and tells in the meantime how far it is. An error of `tell` means that
/// nobody waits for the answer any more: the reader stops at once and returns it.
///
/// A question that can take more than ten seconds has to tell something at least
/// that often. What could not be read is in the answer, see
/// [`Source`](crate::model::Source). An error means that there is no answer at all.
pub fn answer(
    question: &Question,
    here: &Here<'_>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Seen, Error> {
    match question {
        Question::Computer => Ok(Seen::Computer(computer::read(here.clock))),
        Question::History => status::own(here).map(|own| Seen::History(Box::new(own))),
        Question::Processes => processes::read(here, tell).map(Seen::Processes),
        Question::Services => services::read(here, tell).map(Seen::Services),
        Question::Projects { refresh, roots } => {
            projects::answer(here, *refresh, roots, tell).map(Seen::Projects)
        }
        Question::Disk(ask) => disk::read(ask, here, tell).map(Seen::Disk),
        Question::Snapshots => {
            let seen = snapshots::read(&Disks::default(), here.clock);
            Ok(Seen::Snapshots(seen))
        }
        Question::Tools { tools } => {
            tools::read(&Brew::default(), tools, here, tell).map(Seen::Tools)
        }
        Question::Worktrees {
            refresh,
            roots,
            pull_requests,
        } => {
            let refresh = refresh.then_some(Refresh {
                roots,
                pull_requests: *pull_requests,
            });
            worktrees::answer(here, refresh, tell).map(Seen::Worktrees)
        }
        Question::WorktreeChanges { worktree } => {
            changes::answer(here, worktree, tell).map(Seen::WorktreeChanges)
        }
        Question::Backups => backup::answer(here).map(Seen::Backups),
        Question::Placed { one } => placed::read(here, one.as_ref(), tell).map(Seen::Placed),
    }
}

/// How many things a reader does at the same moment.
const AT_ONCE: usize = 4;

/// Does the same work for each item, some at the same moment. `done` is called after
/// each one, and now and then without one. If it gives an error, `stop` becomes true
/// and everything ends.
pub(crate) fn each<T: Sync, R: Send>(
    stop: &AtomicBool,
    items: &[T],
    work: impl Fn(&T) -> R + Sync,
    mut done: impl FnMut(Option<&T>) -> Result<(), Error>,
) -> Result<Vec<R>, Error> {
    let next = AtomicUsize::new(0);
    let mut results: Vec<_> = items.iter().map(|_| None).collect();
    let (sender, receiver) = mpsc::channel();
    let ended = thread::scope(|scope| {
        for _ in 0..AT_ONCE.min(items.len()) {
            let sender = sender.clone();
            scope.spawn(|| {
                let sender = sender;
                while !stop.load(Ordering::Relaxed) {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else { break };
                    if sender.send((index, work(item))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        loop {
            let told = match receiver.recv_timeout(PACE) {
                Ok((index, result)) => {
                    results[index] = Some(result);
                    done(items.get(index))
                }
                Err(mpsc::RecvTimeoutError::Timeout) => done(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
            };
            if told.is_err() {
                stop.store(true, Ordering::Relaxed);
                return told;
            }
        }
    });
    ended?;
    let missing = || Error::new(ErrorCode::Internal, "a part of the work was not done");
    results.into_iter().map(|r| r.ok_or_else(missing)).collect()
}

/// How often it helps to hear about progress.
pub const PACE: Duration = Duration::from_millis(250);

/// The most characters of [`Progress::at`] that are passed on. The end says most.
const MAX_AT: usize = 500;

/// Passes on at most one progress each [`PACE`], and nothing long, so that a reader
/// can tell what it likes as often as it likes.
pub fn paced(
    mut tell: impl FnMut(Progress) -> Result<(), Error>,
) -> impl FnMut(Progress) -> Result<(), Error> {
    let mut last = None::<Instant>;
    move |progress| {
        if last.is_some_and(|last| last.elapsed() < PACE) {
            return Ok(());
        }
        last = Some(Instant::now());
        let at = progress.at.map(|at| {
            let more = at.chars().count().saturating_sub(MAX_AT);
            at.chars().skip(more).collect()
        });
        tell(Progress { at, ..progress })
    }
}

/// For a caller that got the answer to another question, which cannot happen.
pub fn mixed_up() -> Error {
    Error::new(ErrorCode::Internal, "the answer is about something else")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_passed_on_now_and_then_and_short() {
        let mut told = Vec::new();
        let mut tell = paced(|progress| {
            told.push(progress);
            Ok(())
        });
        let long = |items| Progress {
            items,
            bytes: 0,
            at: Some("é".repeat(100_000) + "end"),
        };
        for items in 0..100 {
            tell(long(items)).unwrap();
        }
        drop(tell);
        assert!(told.len() < 20, "{}", told.len());
        let at = told[0].at.as_ref().unwrap();
        assert!(at.ends_with("éend") && at.chars().count() == MAX_AT);
    }
}
