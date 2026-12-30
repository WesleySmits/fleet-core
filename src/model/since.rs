//! What Fleet did after a scan, for a list that is older than that. The scan stays as it
//! was, with its own time: this only says of what it holds that it is not so any more.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Millis, RunId, StepRecord, StepState, Task};
use crate::error::Error;
use crate::worktrees::{backup, short};

/// What an operation did to one thing after the scan that saw it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SinceScan {
    pub state: SinceState,
    /// Of the step that did it: when it ended, or began if nobody knows that it ended.
    pub at_ms: Millis,
    pub run: RunId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SinceState {
    /// It was not there any more at that moment.
    Gone,
    /// Something in it or around it is not as it was, or something is at its place again.
    /// What the scan says of it, such as its size, is from before.
    Changed,
    /// It can be there, be gone, or be there in part.
    Unknown,
}

/// The same for a list as a whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChangesSinceScan {
    /// Whether an operation did something to what the list is about, or can have. Then all
    /// totals in it are from before that.
    pub is_changed: bool,
    /// Why nobody can tell what some operations did, so that there can be more.
    pub error: Option<Error>,
}

/// The steps that can have changed what a scan found.
#[derive(Debug)]
pub struct Later {
    now_ms: Millis,
    steps: Vec<Change>,
    error: Option<Error>,
}

/// What one step did in one folder.
#[derive(Debug)]
struct Change {
    /// As [`short`] says it.
    path: PathBuf,
    /// `Gone` is about the folder itself. What is around that has changed.
    state: SinceState,
    at_ms: Millis,
    run: RunId,
    /// Nobody knows that it ended, so it can still do something.
    is_open: bool,
    /// The step did nothing, because the folder was gone.
    is_idle: bool,
    /// The folder is a worktree, and not only a part of one.
    is_worktree: bool,
}

impl Later {
    /// `now_ms` is after everything that is going to be added.
    pub fn new(now_ms: Millis) -> Self {
        Self {
            now_ms,
            steps: Vec::new(),
            error: None,
        }
    }

    /// Whether a step like this can matter for something that was seen at one of these moments.
    pub fn counts(&self, step: &StepRecord, first_ms: Millis, last_ms: Millis) -> bool {
        match (step.state, step.at_ms) {
            // These did nothing.
            (StepState::Waiting | StepState::Blocked, _) => false,
            (StepState::Started, _) | (_, None) => true,
            // If the clock was set back, nobody can tell which one came first.
            (_, Some(at_ms)) => at_ms >= first_ms || last_ms > self.now_ms,
        }
    }

    /// `is_there` is whether something is at this path now, and `None` if nobody can tell.
    /// A step can be known to be done long after it was, and the folder can be made again.
    pub fn add(
        &mut self,
        run: &RunId,
        task: &Task,
        step: &StepRecord,
        is_there: impl Fn(&Path) -> Option<bool>,
    ) {
        // The others are what Git keeps for a worktree, or where its backup is.
        let (path, others, is_worktree) = match task {
            Task::CleanFolder(task) => (&task.path, Vec::new(), false),
            Task::RemoveWorktree(task) => (&task.path, vec![task.own_dir.clone()], true),
            Task::SaveWorktree(task) => {
                let mut others = vec![format!("{}/{}/{run}", task.git_dir, backup::FOLDER)];
                // The index is in one of these, and nobody wrote down in which one.
                if task.staged > 0 {
                    others.push(format!("{}/worktrees", task.git_dir));
                }
                (&task.path, others, true)
            }
            Task::RestoreWorktree(task) => (&task.path, vec![task.folder.clone()], true),
            Task::StopContainer(_)
            | Task::DeleteSnapshot(_)
            | Task::ThinSnapshots(_)
            | Task::UpdateTool(_) => return,
        };
        let state = match (step.state, task) {
            (StepState::Waiting | StepState::Blocked, _) => return,
            _ if step.at_ms.is_none() => SinceState::Unknown,
            (
                StepState::Done | StepState::Already,
                Task::SaveWorktree(_) | Task::RestoreWorktree(_),
            ) => SinceState::Changed,
            (StepState::Done | StepState::Already, _) => SinceState::Gone,
            (StepState::Started | StepState::Failed | StepState::Unknown, _) => SinceState::Unknown,
        };
        let change = |path: &str, is_worktree| Change {
            path: short(Path::new(path)).into(),
            state: match state {
                SinceState::Gone => match is_there(Path::new(path)) {
                    Some(false) => SinceState::Gone,
                    Some(true) => SinceState::Changed,
                    None => SinceState::Unknown,
                },
                state => state,
            },
            at_ms: step.at_ms.unwrap_or(0),
            run: run.clone(),
            is_open: step.state == StepState::Started || step.at_ms.is_none(),
            is_idle: step.state == StepState::Already,
            is_worktree,
        };
        let others = others.iter().map(|path| change(path, false));
        for one in std::iter::once(change(path, is_worktree)).chain(others) {
            let after = self.steps.partition_point(|it| it.at_ms <= one.at_ms);
            self.steps.insert(after, one);
        }
    }

    /// The first one is told: each says how to look into it.
    pub fn fail(&mut self, error: Error) {
        self.error.get_or_insert(error);
    }

    /// What happened to this path after it was seen then.
    pub fn of(&self, path: &Path, seen_at_ms: Millis) -> Option<SinceScan> {
        self.last(short(path), seen_at_ms, |_| true)
    }

    /// The same for a list that says nothing about sizes: only what was done to the
    /// worktree itself. `None` if nobody knows when it was seen. Then it can have been made
    /// again after it was removed.
    pub fn of_worktree(&self, path: &Path, seen_at_ms: Option<Millis>) -> Option<SinceScan> {
        let path = short(path);
        let is_own = |one: &Change| one.is_worktree && path.starts_with(&one.path);
        let mut last = self.last(path, seen_at_ms.unwrap_or(0), is_own)?;
        if seen_at_ms.is_none() {
            last.state = SinceState::Unknown;
        }
        Some(last)
    }

    /// The last one counts, because each step looked at what was there.
    fn last(
        &self,
        path: &Path,
        seen_at_ms: Millis,
        is_asked: impl Fn(&Change) -> bool,
    ) -> Option<SinceScan> {
        let mut last: Option<SinceScan> = None;
        let mut is_unsure = false;
        for one in self.steps.iter().filter(|one| is_asked(one)) {
            let is_in = path.starts_with(&one.path);
            if !is_in && !one.path.starts_with(path) {
                continue;
            }
            // Something else removed that folder, which says little about what is around it.
            if one.is_idle && !is_in && last.is_some() {
                continue;
            }
            // What was done to something in it does not tell how the rest is.
            if is_unsure && !is_in {
                continue;
            }
            if !self.is_after(one, seen_at_ms) {
                continue;
            }
            let is_dated = self.is_dated(one, seen_at_ms);
            let state = match one.state {
                _ if !is_dated => SinceState::Unknown,
                SinceState::Gone if !is_in => SinceState::Changed,
                state => state,
            };
            is_unsure = is_in && state == SinceState::Unknown;
            last = Some(SinceScan {
                state,
                at_ms: one.at_ms,
                run: one.run.clone(),
            });
        }
        last
    }

    /// Whether the clock was not set back since one of the two.
    fn is_dated(&self, one: &Change, seen_at_ms: Millis) -> bool {
        one.at_ms <= self.now_ms && seen_at_ms <= self.now_ms
    }

    fn is_after(&self, one: &Change, seen_at_ms: Millis) -> bool {
        !self.is_dated(one, seen_at_ms) || one.is_open || one.at_ms >= seen_at_ms
    }

    /// Whether there is any step. It can be about something that did not fit in the list.
    pub fn has_steps(&self) -> bool {
        !self.steps.is_empty()
    }

    /// The same for a list that says nothing about sizes, and of a look at that moment.
    pub fn has_worktree_steps(&self, seen_at_ms: Millis) -> bool {
        let mut all = self.steps.iter();
        all.any(|one| one.is_worktree && self.is_after(one, seen_at_ms))
    }

    pub fn sum(self, is_changed: bool) -> ChangesSinceScan {
        ChangesSinceScan {
            is_changed,
            error: self.error,
        }
    }
}

impl ChangesSinceScan {
    /// Whether everything in the list without a mark is as the look saw it, and all totals too.
    pub fn is_as_seen(&self) -> bool {
        !self.is_changed && self.error.is_none()
    }
}

impl SinceScan {
    /// It can be as the scan says, and can also be there in part.
    pub fn is_uncertain(&self) -> bool {
        self.state == SinceState::Unknown
    }

    pub fn is_gone(&self) -> bool {
        self.state == SinceState::Gone
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CheckoutId, Digest, FolderTask, Moved, SaveTask, WorktreeTask};
    use super::*;
    use crate::disk::Category;
    use crate::error::ErrorCode;
    use SinceState::{Changed, Gone, Unknown};
    use StepState::{Already, Blocked, Done, Failed, Started, Waiting};

    const NOW: Millis = 100;
    const SIDE: &str = "/home/example/side";

    fn clean(path: &str) -> Task {
        Task::CleanFolder(FolderTask {
            asked: path.into(),
            path: path.into(),
            category: Category::RustTarget,
            way_back: Category::RustTarget.way_back(),
            volume: String::new(),
            device: 0,
            inode: 0,
            files: 0,
            folders: 0,
            disk_bytes: 0,
            at_least_freed_bytes: None,
            snapshots: None,
            changed_at_ms: 0,
            contents: Digest::of(b""),
        })
    }

    fn remove(path: &str) -> Task {
        Task::RemoveWorktree(WorktreeTask {
            worktree: CheckoutId::of(path),
            path: path.into(),
            project_name: "shop".into(),
            branch: None,
            head: "a".repeat(40),
            git_dir: "/srv/shop/.git".into(),
            own_dir: "/srv/shop/.git/worktrees/side".into(),
            own_inode: 0,
            git_changed_at_ms: 0,
            volume: String::new(),
            device: 0,
            inode: 0,
            files: 0,
            folders: 0,
            disk_bytes: 0,
            at_least_freed_bytes: None,
            snapshots: None,
            last_change_ms: 0,
            contents: Digest::of(b""),
            has_other_users: false,
            pull_request: None,
        })
    }

    fn save(path: &str) -> Task {
        Task::SaveWorktree(SaveTask {
            worktree: CheckoutId::of(path),
            path: path.into(),
            git_dir: "/srv/shop/.git".into(),
            branch: None,
            head: None,
            moved: Moved::default(),
            staged: 0,
            contents: Digest::of(b""),
        })
    }

    fn later(steps: &[(Task, StepState, Millis)]) -> Later {
        later_with(steps, |_| Some(false))
    }

    fn later_with(
        steps: &[(Task, StepState, Millis)],
        is_there: impl Fn(&Path) -> Option<bool>,
    ) -> Later {
        let mut later = Later::new(NOW);
        for (number, (task, state, at_ms)) in (0..).zip(steps) {
            let step = StepRecord::new(*state, *at_ms, None);
            later.add(&RunId::from_random([number; 16]), task, &step, &is_there);
        }
        later
    }

    fn state(later: &Later, path: &str, seen_at_ms: Millis) -> Option<SinceState> {
        later.of(Path::new(path), seen_at_ms).map(|one| one.state)
    }

    #[test]
    fn only_what_is_known_to_be_done_makes_something_gone() {
        for (step, removed, saved) in [
            (Done, Some(Gone), Some(Changed)),
            (Already, Some(Gone), Some(Changed)),
            (Started, Some(Unknown), Some(Unknown)),
            (Failed, Some(Unknown), Some(Unknown)),
            (StepState::Unknown, Some(Unknown), Some(Unknown)),
            (Blocked, None, None),
            (Waiting, None, None),
        ] {
            let found = |task: Task| state(&later(&[(task, step, 50)]), SIDE, 50);
            assert_eq!(found(remove(SIDE)), removed, "{step:?}");
            assert_eq!(found(clean(SIDE)), removed, "{step:?}");
            assert_eq!(found(save(SIDE)), saved, "{step:?}");
        }
    }

    #[test]
    fn a_look_that_began_after_a_step_ended_saw_what_it_did() {
        let done = later(&[(remove(SIDE), Done, 50)]);
        assert_eq!(state(&done, SIDE, 49), Some(Gone));
        assert_eq!(state(&done, SIDE, 51), None);
        // This one can still do something.
        let open = later(&[(remove(SIDE), Started, 50)]);
        assert_eq!(state(&open, SIDE, 51), Some(Unknown));
        // Somebody set the clock back, after the look or after the step.
        assert_eq!(state(&done, SIDE, NOW + 1), Some(Unknown));
        let ahead = later(&[(remove(SIDE), Done, NOW + 1)]);
        assert_eq!(state(&ahead, SIDE, 1), Some(Unknown));

        for (step, at_ms, seen_at_ms, expected) in [
            (Done, 50, 50, true),
            (Done, 50, 51, false),
            (Done, 50, NOW + 1, true),
            (Started, 50, 51, true),
            (Blocked, 50, 1, false),
        ] {
            let step = StepRecord::new(step, at_ms, None);
            let counts = done.counts(&step, seen_at_ms, seen_at_ms);
            assert_eq!(counts, expected, "{step:?}");
        }
    }

    /// One project can be from an earlier look than the others.
    #[test]
    fn a_clock_that_was_set_back_since_any_look_counts() {
        let step = StepRecord::new(Done, 40, None);
        assert!(!later(&[]).counts(&step, 50, NOW));
        assert!(later(&[]).counts(&step, 50, NOW + 1));
        let done = later(&[(remove(SIDE), Done, 40)]);
        let found = done.of_worktree(Path::new(SIDE), Some(NOW + 1));
        assert_eq!(found.unwrap().state, Unknown);
    }

    #[test]
    fn a_clean_up_in_a_worktree_does_not_hide_how_its_removal_was_left() {
        let target = "/home/example/side/target";
        let steps = [(remove(SIDE), Failed, 50), (clean(target), Done, 60)];
        let found = later(&steps);
        let whole = found.of(Path::new(SIDE), 1).unwrap();
        assert_eq!((whole.state, whole.at_ms), (Unknown, 50));
        assert_eq!(state(&found, target, 1), Some(Gone));
        // This one did look at all of it.
        let again = later(&[(remove(SIDE), Failed, 50), (remove(SIDE), Done, 60)]);
        assert_eq!(state(&again, SIDE, 1), Some(Gone));
    }

    #[test]
    fn a_folder_goes_with_what_is_in_it_and_changes_what_is_around_it() {
        let done = later(&[(remove(SIDE), Done, 50)]);
        let of = |path| state(&done, path, 1);
        assert_eq!(of("/home/example/side/app/target"), Some(Gone));
        assert_eq!(of("/home/example"), Some(Changed));
        assert_eq!(of("/"), Some(Changed));
        assert_eq!(of("/home/example/side-two"), None);
        assert_eq!(of("/home/example/other"), None);
        // Git kept something for it in the repository.
        assert_eq!(of("/srv/shop"), Some(Changed));
        let saved = later(&[(save(SIDE), Done, 50)]);
        assert_eq!(state(&saved, "/srv/shop/.git", 1), Some(Changed));
        assert_eq!(state(&saved, "/srv/shop/.git/objects", 1), None);
        // It is in a folder with the name of the run, next to those of others.
        let backups = "/srv/shop/.git/fleet-saved";
        assert_eq!(state(&saved, backups, 1), Some(Changed));
        let run = RunId::from_random([0; 16]);
        assert_eq!(
            state(&saved, &format!("{backups}/{run}/files"), 1),
            Some(Changed)
        );
        assert_eq!(state(&saved, &format!("{backups}/other"), 1), None);
    }

    #[test]
    fn the_last_step_counts() {
        let target = "/home/example/side/target";
        let steps = |second| later(&[(remove(SIDE), Done, 60), second]);
        assert_eq!(
            state(&steps((clean(target), Done, 50)), SIDE, 1),
            Some(Gone)
        );
        // It came back in between.
        assert_eq!(
            state(&steps((save(SIDE), Done, 70)), SIDE, 1),
            Some(Changed)
        );
        // This only says that there is no such folder, so not that the one around it is.
        let idle = steps((clean(target), Already, 70));
        assert_eq!(state(&idle, SIDE, 1), Some(Gone));
        assert_eq!(state(&idle, target, 1), Some(Gone));
    }

    #[test]
    fn a_list_without_sizes_only_tells_what_was_done_to_a_worktree() {
        let all = later(&[
            (remove(SIDE), Done, 50),
            (clean("/srv/shop/target"), Done, 50),
        ]);
        let of = |path, seen_at_ms| {
            let found = all.of_worktree(Path::new(path), seen_at_ms);
            found.map(|one| one.state)
        };
        assert_eq!(of(SIDE, Some(1)), Some(Gone));
        assert_eq!(of("/srv/shop", Some(1)), None);
        assert_eq!(of("/home/example", Some(1)), None);
        assert_eq!(of(SIDE, Some(51)), None);
        // Nobody knows whether it was seen again later.
        assert_eq!(of(SIDE, None), Some(Unknown));
    }

    /// `fleet reconcile` can find out long after it was that a folder went.
    #[test]
    fn what_is_there_again_is_not_gone() {
        for (is_there, expected) in [(Some(false), Gone), (Some(true), Changed), (None, Unknown)] {
            for step in [Done, Already] {
                let steps = [(clean(SIDE), step, 50)];
                let found = later_with(&steps, |_| is_there);
                assert_eq!(state(&found, SIDE, 40), Some(expected), "{step:?}");
                let inside = "/home/example/side/app";
                assert_eq!(state(&found, inside, 40), Some(expected), "{step:?}");
            }
        }
        // Each folder counts for itself.
        let own = "/srv/shop/.git/worktrees/side";
        let steps = [(remove(SIDE), Done, 50)];
        let found = later_with(&steps, |path| Some(path == Path::new(SIDE)));
        assert_eq!(state(&found, SIDE, 40), Some(Changed));
        assert_eq!(state(&found, own, 40), Some(Gone));
    }

    #[test]
    fn both_names_of_the_disk_with_the_files_of_people_are_the_same() {
        let long = format!("/System/Volumes/Data{SIDE}");
        for (done, seen) in [(SIDE, &*long), (&long, SIDE)] {
            let found = later(&[(remove(done), Done, 50)]);
            assert_eq!(state(&found, seen, 1), Some(Gone), "{seen}");
            let of_worktree = found.of_worktree(Path::new(seen), Some(1));
            assert_eq!(of_worktree.unwrap().state, Gone, "{seen}");
        }
        let found = later(&[(remove(SIDE), Done, 50)]);
        let around = "/System/Volumes/Data/home";
        assert_eq!(state(&found, around, 1), Some(Changed));
    }

    #[test]
    fn a_backup_of_something_staged_changes_the_index() {
        let index = "/srv/shop/.git/worktrees/side/index";
        for (staged, expected) in [(0, None), (1, Some(Changed))] {
            let mut task = save(SIDE);
            let Task::SaveWorktree(one) = &mut task else {
                unreachable!()
            };
            one.staged = staged;
            let found = later(&[(task, Done, 50)]);
            assert_eq!(state(&found, index, 1), expected, "{staged}");
            assert_eq!(state(&found, "/srv/shop/.git/objects", 1), None);
        }
    }

    #[test]
    fn only_a_step_on_a_worktree_counts_for_a_list_without_sizes() {
        let cleaned = later(&[(clean("/a/target"), Done, 50)]);
        assert!(cleaned.has_steps() && !cleaned.has_worktree_steps(1));
        let removed = later(&[(remove(SIDE), Done, 50)]);
        assert!(removed.has_steps() && removed.has_worktree_steps(50));
        // It was before that look, and is only here because of something older in the list.
        assert!(!removed.has_worktree_steps(51));
        assert!(removed.has_worktree_steps(NOW + 1));
        assert!(!later(&[]).has_steps());
    }

    #[test]
    fn the_first_error_is_told() {
        let mut unread = later(&[]);
        unread.fail(Error::new(ErrorCode::DamagedJournal, "first"));
        unread.fail(Error::new(ErrorCode::DamagedPlan, "second"));
        let sum = unread.sum(false);
        assert_eq!(sum.error.unwrap().code, ErrorCode::DamagedJournal);
    }
}
