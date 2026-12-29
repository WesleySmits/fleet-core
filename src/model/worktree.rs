//! Whether a worktree can go. This is the only place that decides it, for a list and
//! for what removes one. `docs/worktrees.md` explains each reason for people.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::{CheckoutId, GitOperation, Merge, MergeState, Millis, ProjectId, SinceScan};
use crate::error::Error;

/// How long nothing may have happened. Somebody who stops in the evening and goes on
/// in the morning, or the day after a day off, did not leave it behind.
pub const QUIET_MS: Millis = 24 * 60 * 60 * 1000;

/// Everything that the decision needs, about one worktree at one moment. What nobody
/// knows is `None`, and that never counts as harmless.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Facts {
    pub place: Place,
    /// Whether Git told all worktrees of the repository. If something is wrong with
    /// what it keeps for one, that can be about this one.
    pub is_list_whole: bool,
    /// Somebody told Git to keep it.
    pub is_locked: Option<bool>,
    /// What T3 Code does in it.
    pub tasks: Option<Tasks>,
    /// Programs that work in it or have a file in it open.
    pub processes: Option<Processes>,
    /// The last moment that a file in it changed, or that Git did something in it.
    pub last_change_ms: Option<Millis>,
    pub changes: Option<Changes>,
    pub operation: Option<Halfway>,
    /// Files that Git ignores and that nothing can make again, as far as is known.
    pub local_files: Option<Paths>,
    /// Files that Git was told not to look at, so that it does not tell of changes.
    pub hidden_files: Option<Paths>,
    pub merge: Merge,
    /// Commits that nothing else in the repository has.
    pub only_here: Option<u32>,
    pub submodules: Option<Paths>,
    /// Other repositories and checkouts in it.
    pub repositories: Option<Paths>,
    /// Where another disk begins.
    pub mount_points: Option<Paths>,
    /// Whether every folder in it could be read.
    pub is_whole: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Place {
    /// What the repository was made with. It is no worktree.
    Main,
    Linked,
    /// Git knows it, but the folder is gone while the one around it is there.
    Missing,
    /// It is there and Git does not take it for this worktree, or nobody knows.
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tasks {
    pub tasks: u32,
    pub running: u32,
    pub waiting: u32,
    /// `None` if there never was one.
    pub last_active_ms: Option<Millis>,
}

/// Only how many: which ones they are is private, and says nothing about the worktree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Processes {
    pub count: u32,
    /// Whether the system also told about the programs of other users. A Mac only does
    /// that for root, so this does not keep a worktree. It has to be shown.
    pub has_other_users: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    pub changed: u32,
    pub staged: u32,
    /// A new folder counts once.
    pub untracked: u32,
    pub conflicted: u32,
}

/// Whether Git stopped in the middle of something.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Halfway {
    No,
    In(GitOperation),
}

/// How many there are, and the first of them, below the worktree.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    pub count: u64,
    pub first: Vec<String>,
}

impl Paths {
    /// More say nothing more.
    const SHOWN: usize = 5;

    pub fn add(&mut self, path: impl FnOnce() -> String) {
        self.count += 1;
        if self.first.len() < Self::SHOWN {
            self.first.push(path());
        }
    }

    pub fn join(&mut self, others: Self) {
        self.count += others.count;
        self.first.extend(others.first);
        self.first.truncate(Self::SHOWN);
    }
}

/// Why a worktree has to stay. What weighs most comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    MainCheckout,
    FolderMissing,
    Locked,
    /// A task of T3 Code is at work or waits for a person.
    TaskActive,
    InUse,
    RecentlyActive,
    Conflicted,
    OperationInProgress,
    Uncommitted,
    Staged,
    Untracked,
    LocalFiles,
    HiddenChanges,
    /// It holds commits that would be gone with it.
    OnlyHere,
    NotMerged,
    MergeUnknown,
    Submodules,
    NestedRepository,
    OtherDisk,
    /// Nobody knows whether something happens in it.
    ActivityUnknown,
    /// Something else is not known.
    Incomplete,
}

/// The same word as in JSON, for people.
impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = serde_json::to_string(self).map_err(|_| fmt::Error)?;
        f.write_str(&name.trim_matches('"').replace('-', " "))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Verdict {
    /// Everything in it is also somewhere else, or can be made again.
    Removable,
    Protected {
        reasons: Vec<Reason>,
    },
}

impl Verdict {
    pub fn is_removable(&self) -> bool {
        *self == Self::Removable
    }
}

impl Facts {
    /// What is true before anybody looked.
    pub fn unknown(problem: Error) -> Self {
        Self {
            place: Place::Unknown,
            is_list_whole: false,
            is_locked: None,
            tasks: None,
            processes: None,
            last_change_ms: None,
            changes: None,
            operation: None,
            local_files: None,
            hidden_files: None,
            merge: Merge::unknown(problem),
            only_here: None,
            submodules: None,
            repositories: None,
            mount_points: None,
            is_whole: false,
        }
    }
}

/// Takes the facts apart without `..`, so that a new one is not forgotten here.
pub fn judge(facts: &Facts, now_ms: Millis) -> Verdict {
    let Facts {
        place,
        is_list_whole,
        is_locked,
        tasks,
        processes,
        last_change_ms,
        changes,
        operation,
        local_files,
        hidden_files,
        merge,
        only_here,
        submodules,
        repositories,
        mount_points,
        is_whole,
    } = facts;
    let mut found = Reasons::default();
    if *place == Place::Missing {
        // There is nothing to know about what is in it.
        found.add(Reason::FolderMissing);
        if *is_locked != Some(false) {
            found.add(Reason::Locked);
        }
        return found.verdict();
    }
    if *place == Place::Main {
        found.add(Reason::MainCheckout);
    }
    found.when(is_locked.unwrap_or_default(), Reason::Locked);
    let is_known = [
        *place != Place::Unknown,
        *is_list_whole,
        is_locked.is_some(),
        changes.is_some(),
        operation.is_some(),
        only_here.is_some(),
        *is_whole,
    ];
    found.when(is_known.contains(&false), Reason::Incomplete);

    // A time that is still to come says that one of the two clocks was wrong.
    let is_recent = |at: Millis| now_ms.checked_sub(at).is_none_or(|age| age < QUIET_MS);
    let mut is_active = last_change_ms.is_some_and(is_recent);
    if let Some(Tasks {
        tasks: _,
        running,
        waiting,
        last_active_ms,
    }) = tasks
    {
        found.when(*running > 0 || *waiting > 0, Reason::TaskActive);
        is_active |= last_active_ms.is_some_and(is_recent);
    }
    found.when(is_active, Reason::RecentlyActive);
    // Without the other users nothing on a Mac could ever go. What they change shows as
    // a change. What they only read does not.
    if let Some(Processes {
        count,
        has_other_users: _,
    }) = processes
    {
        found.when(*count > 0, Reason::InUse);
    }
    let is_quiet_known = tasks.is_some() && processes.is_some() && last_change_ms.is_some();
    found.when(!is_quiet_known, Reason::ActivityUnknown);

    if let Some(changes) = changes {
        found.add_changes(changes);
    }
    let is_halfway = matches!(operation, Some(Halfway::In(_)));
    found.when(is_halfway, Reason::OperationInProgress);
    for (paths, reason) in [
        (local_files, Reason::LocalFiles),
        (hidden_files, Reason::HiddenChanges),
        (submodules, Reason::Submodules),
        (repositories, Reason::NestedRepository),
        (mount_points, Reason::OtherDisk),
    ] {
        match paths {
            Some(Paths { count, first: _ }) => found.when(*count > 0, reason),
            None => found.add(Reason::Incomplete),
        }
    }
    found.when(only_here.is_some_and(|count| count > 0), Reason::OnlyHere);
    let Merge {
        state,
        into: _,
        own_commits: _,
        is_unused: _,
        problem: _,
    } = merge;
    match state {
        MergeState::Ancestor | MergeState::SameResult => {}
        MergeState::NotMerged => found.add(Reason::NotMerged),
        MergeState::Unknown => found.add(Reason::MergeUnknown),
    }
    found.verdict()
}

#[derive(Default)]
struct Reasons(std::collections::BTreeSet<Reason>);

impl Reasons {
    fn add(&mut self, reason: Reason) {
        self.0.insert(reason);
    }

    fn when(&mut self, is_so: bool, reason: Reason) {
        if is_so {
            self.add(reason);
        }
    }

    /// Takes them apart without `..`, like [`judge`] does.
    fn add_changes(&mut self, changes: &Changes) {
        let Changes {
            changed,
            staged,
            untracked,
            conflicted,
        } = changes;
        self.when(*changed > 0, Reason::Uncommitted);
        self.when(*staged > 0, Reason::Staged);
        self.when(*untracked > 0, Reason::Untracked);
        self.when(*conflicted > 0, Reason::Conflicted);
    }

    fn verdict(self) -> Verdict {
        match self.0.is_empty() {
            true => Verdict::Removable,
            false => Verdict::Protected {
                reasons: self.0.into_iter().collect(),
            },
        }
    }
}

/// One worktree with the verdict of the moment that somebody looked. Nothing may be
/// removed because of this: whoever does that has to look again first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worktree {
    /// The same as in the list of projects.
    pub id: CheckoutId,
    pub path: String,
    pub project: ProjectId,
    /// For people. Two projects can have the same one.
    pub project_name: String,
    /// `None` if it is detached or unknown.
    pub branch: Option<String>,
    pub head: Option<String>,
    pub verdict: Verdict,
    pub facts: Facts,
    /// `None` if it was not measured.
    pub size: Option<Size>,
    /// What could not be read, and why.
    pub problems: Vec<Error>,
    /// `None` if Fleet did nothing to it since then, see [`super::ChangesSinceScan`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_scan: Option<SinceScan>,
}

/// What `fleet disk` would say about it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Size {
    pub disk_bytes: u64,
    /// The part that a clone can hold too. `None` if the disk does not tell.
    pub shared_bytes: Option<u64>,
    /// There is more, which could not be read.
    pub is_at_least: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorCode;

    const NOW: Millis = 1_700_000_000_000;

    fn error() -> Error {
        Error::new(ErrorCode::Unreadable, "x")
    }

    /// One that can go, for exactly one day.
    fn harmless() -> Facts {
        Facts {
            place: Place::Linked,
            is_list_whole: true,
            is_locked: Some(false),
            tasks: Some(Tasks {
                tasks: 3,
                last_active_ms: Some(NOW - QUIET_MS),
                ..Tasks::default()
            }),
            processes: Some(Processes::default()),
            last_change_ms: Some(NOW - QUIET_MS),
            changes: Some(Changes::default()),
            operation: Some(Halfway::No),
            local_files: Some(Paths::default()),
            hidden_files: Some(Paths::default()),
            merge: Merge {
                state: MergeState::Ancestor,
                into: None,
                own_commits: None,
                is_unused: None,
                problem: None,
            },
            only_here: Some(0),
            submodules: Some(Paths::default()),
            repositories: Some(Paths::default()),
            mount_points: Some(Paths::default()),
            is_whole: true,
        }
    }

    fn with(change: impl FnOnce(&mut Facts)) -> Vec<Reason> {
        let mut facts = harmless();
        change(&mut facts);
        match judge(&facts, NOW) {
            Verdict::Removable => Vec::new(),
            Verdict::Protected { reasons } => reasons,
        }
    }

    fn one() -> Option<Paths> {
        let mut paths = Paths::default();
        paths.add(|| "a".into());
        Some(paths)
    }

    #[test]
    fn each_reason_alone_keeps_a_worktree() {
        use Reason::*;
        type Change = fn(&mut Facts);
        fn changes(facts: &mut Facts) -> &mut Changes {
            facts.changes.as_mut().unwrap()
        }
        fn tasks(facts: &mut Facts) -> &mut Tasks {
            facts.tasks.as_mut().unwrap()
        }
        let cases: [(Reason, Change); 26] = [
            (MainCheckout, |f| f.place = Place::Main),
            (FolderMissing, |f| f.place = Place::Missing),
            (Locked, |f| f.is_locked = Some(true)),
            (TaskActive, |f| tasks(f).running = 1),
            (TaskActive, |f| tasks(f).waiting = 1),
            (InUse, |f| f.processes.as_mut().unwrap().count = 1),
            (RecentlyActive, |f| {
                f.last_change_ms = Some(NOW - QUIET_MS + 1)
            }),
            (RecentlyActive, |f| f.last_change_ms = Some(NOW + 1)),
            (RecentlyActive, |f| tasks(f).last_active_ms = Some(NOW)),
            (Conflicted, |f| changes(f).conflicted = 1),
            (OperationInProgress, |f| {
                f.operation = Some(Halfway::In(GitOperation::Bisect));
            }),
            (Uncommitted, |f| changes(f).changed = 1),
            (Staged, |f| changes(f).staged = 1),
            (Untracked, |f| changes(f).untracked = 1),
            (LocalFiles, |f| f.local_files = one()),
            (HiddenChanges, |f| f.hidden_files = one()),
            (OnlyHere, |f| f.only_here = Some(1)),
            (NotMerged, |f| f.merge.state = MergeState::NotMerged),
            (MergeUnknown, |f| f.merge.state = MergeState::Unknown),
            (Submodules, |f| f.submodules = one()),
            (NestedRepository, |f| f.repositories = one()),
            (OtherDisk, |f| f.mount_points = one()),
            (ActivityUnknown, |f| f.tasks = None),
            (Incomplete, |f| f.is_whole = false),
            (Incomplete, |f| f.place = Place::Unknown),
            (Incomplete, |f| f.is_list_whole = false),
        ];
        assert_eq!(judge(&harmless(), NOW), Verdict::Removable);
        for (reason, change) in cases {
            assert_eq!(with(change), [reason]);
        }
        let mut seen: Vec<_> = cases.iter().map(|(reason, _)| *reason).collect();
        seen.dedup();
        assert_eq!(seen.len(), 21, "one of the reasons is not tested here");
    }

    #[test]
    fn what_nobody_knows_keeps_a_worktree() {
        use Reason::*;
        type Change = fn(&mut Facts);
        let cases: [(Reason, Change); 11] = [
            (Incomplete, |f| f.is_locked = None),
            (Incomplete, |f| f.changes = None),
            (Incomplete, |f| f.operation = None),
            (Incomplete, |f| f.local_files = None),
            (Incomplete, |f| f.hidden_files = None),
            (Incomplete, |f| f.only_here = None),
            (Incomplete, |f| f.submodules = None),
            (Incomplete, |f| f.repositories = None),
            (Incomplete, |f| f.mount_points = None),
            (ActivityUnknown, |f| f.processes = None),
            (ActivityUnknown, |f| f.last_change_ms = None),
        ];
        for (reason, change) in cases {
            assert_eq!(with(change), [reason]);
        }
        let all = with(|facts| *facts = Facts::unknown(error()));
        assert_eq!(all, [MergeUnknown, ActivityUnknown, Incomplete]);
    }

    #[test]
    fn all_reasons_are_told_and_the_most_important_first() {
        let reasons = with(|facts| {
            facts.is_whole = false;
            facts.merge.state = MergeState::NotMerged;
            facts.is_locked = Some(true);
            facts.local_files = one();
        });
        let all = [
            Reason::Locked,
            Reason::LocalFiles,
            Reason::NotMerged,
            Reason::Incomplete,
        ];
        assert_eq!(reasons, all);
        // Nothing else is known about one that is gone.
        let gone = |is_locked| {
            with(|facts| {
                *facts = Facts::unknown(error());
                facts.place = Place::Missing;
                facts.is_locked = is_locked;
            })
        };
        assert_eq!(gone(Some(false)), [Reason::FolderMissing]);
        assert_eq!(gone(None), [Reason::FolderMissing, Reason::Locked]);
    }

    #[test]
    fn a_verdict_has_its_reasons_in_json() {
        let json = |verdict| serde_json::to_string(verdict).unwrap();
        assert_eq!(json(&Verdict::Removable), r#"{"state":"removable"}"#);
        let reasons = vec![Reason::OnlyHere];
        let kept = Verdict::Protected { reasons };
        let text = r#"{"state":"protected","reasons":["only-here"]}"#;
        assert_eq!(json(&kept), text);
        assert_eq!(serde_json::from_str::<Verdict>(text).unwrap(), kept);
        assert!(serde_json::from_str::<Verdict>(r#"{"state":"x"}"#).is_err());
    }
}
