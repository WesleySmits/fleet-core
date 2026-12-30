use serde::{Deserialize, Serialize};

use super::worktree::{PullRequest, Revision, is_commit};
use super::{CheckoutId, Digest, Millis};
use crate::error::{Error, ErrorCode, quoted};

/// A worktree that goes, and everything that tells whether it is still the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorktreeTask {
    pub worktree: CheckoutId,
    /// The whole path, without a link in it.
    pub path: String,
    pub project_name: String,
    /// `None` if it is detached. The branch stays.
    pub branch: Option<String>,
    /// The commit that is checked out. Something else has it too.
    pub head: String,
    /// What all worktrees of the project share. It stays.
    pub git_dir: String,
    /// What Git keeps for this worktree alone. It goes. A new worktree can get a folder
    /// with the same name, but not with the same number.
    pub own_dir: String,
    pub own_inode: u64,
    /// The last moment that Git did something in it.
    pub git_changed_at_ms: Millis,
    /// The ID of its disk. The number of that can change when it is connected again.
    pub volume: String,
    pub device: u64,
    pub inode: u64,
    pub files: u64,
    pub folders: u64,
    pub disk_bytes: u64,
    /// What nothing else has too. `None` if the disk does not tell.
    pub at_least_freed_bytes: Option<u64>,
    /// How many snapshots of its disk there are, which can hold on to all of it.
    pub snapshots: Option<u64>,
    /// The last moment that something happened in it.
    pub last_change_ms: Millis,
    /// Of which files and folders there are in it, and when each one changed.
    pub contents: Digest,
    /// Whether the programs of other users were seen. A Mac tells only root about them.
    pub has_other_users: bool,
    /// Git here does not call the work merged. Somebody chose to rely on this instead, and it
    /// can say that it was never merged. `None` for any other one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<PullRequest>,
}

impl WorktreeTask {
    pub(super) fn check(&self) -> Result<(), Error> {
        let own = self.own_dir.strip_prefix(&self.git_dir);
        let own = own.and_then(|own| own.strip_prefix("/worktrees/"));
        let is_name = |name: &str| !name.is_empty() && !name.contains('/') && name != "..";
        let is_good = self.path.starts_with('/')
            && !self.path.contains('\0')
            && self.worktree == CheckoutId::of(&self.path)
            && own.is_some_and(is_name)
            && is_commit(&self.head)
            && self.pull_request.as_ref().is_none_or(|one| {
                let fits = match one {
                    PullRequest::Merged { .. } => true,
                    // Nobody knows without it which pull request it is.
                    PullRequest::Closed { .. } => self.branch.is_some(),
                    PullRequest::Integrated { integration, tip } => {
                        (integration.revision == Revision::Exact) == (*tip == self.head)
                    }
                };
                one.is_valid() && fits
            });
        if is_good {
            return Ok(());
        }
        let message = format!("this is no worktree: {}", quoted(&self.path));
        Err(Error::new(ErrorCode::InvalidValue, message))
    }

    /// What is not as it was planned.
    pub fn difference(&self, now: &Self) -> Option<&'static str> {
        let (a, b) = (self, now);
        [
            (
                (&a.path, &a.volume, a.device, a.inode) == (&b.path, &b.volume, b.device, b.inode),
                "another folder came in its place",
            ),
            (
                (&a.git_dir, &a.own_dir, a.own_inode) == (&b.git_dir, &b.own_dir, b.own_inode),
                "it is another worktree now",
            ),
            (a.branch == b.branch, "it got another branch"),
            (a.head == b.head, "it got another commit"),
            (
                a.pull_request == b.pull_request,
                "something happened to its pull request",
            ),
            (
                a.git_changed_at_ms == b.git_changed_at_ms,
                "Git did something in it",
            ),
            (
                (a.files, a.folders, a.disk_bytes, &a.contents)
                    == (b.files, b.folders, b.disk_bytes, &b.contents),
                "something in it changed",
            ),
        ]
        .into_iter()
        .find_map(|(is_same, what)| (!is_same).then_some(what))
    }
}

#[cfg(test)]
mod tests {
    use super::super::worktree::Integration;
    use super::*;

    fn closed(repository: &str) -> Option<PullRequest> {
        Some(PullRequest::Closed {
            repository: repository.into(),
            number: 7,
        })
    }

    fn merged(commit: &str) -> Option<PullRequest> {
        Some(PullRequest::Merged {
            repository: "shop/web".into(),
            number: 7,
            into: "main".into(),
            commit: commit.into(),
        })
    }

    /// Only what is after the source can change.
    fn integrated(revision: Revision, aggregate: u64, tip: &str) -> Option<PullRequest> {
        Some(PullRequest::Integrated {
            integration: Box::new(Integration {
                repository: "shop/web".into(),
                source: 12,
                revision,
                aggregate,
                into: "main".into(),
                commit: "c".repeat(40),
            }),
            tip: tip.into(),
        })
    }

    fn planned() -> WorktreeTask {
        WorktreeTask {
            worktree: CheckoutId::of("/a/pay"),
            path: "/a/pay".into(),
            project_name: "shop".into(),
            branch: Some("pay".into()),
            head: "a".repeat(40),
            git_dir: "/shop/.git".into(),
            own_dir: "/shop/.git/worktrees/pay".into(),
            own_inode: 1,
            git_changed_at_ms: 2,
            volume: "0".into(),
            device: 3,
            inode: 4,
            files: 5,
            folders: 6,
            disk_bytes: 7,
            at_least_freed_bytes: None,
            snapshots: None,
            last_change_ms: 8,
            contents: Digest::of(b"a"),
            has_other_users: false,
            pull_request: closed("shop/web"),
        }
    }

    #[test]
    fn only_a_worktree_that_is_exactly_as_planned_can_go() {
        assert_eq!(planned().difference(&planned()), None);
        let changes: [fn(&mut WorktreeTask); 17] = [
            |one| one.path = "/b/pay".into(),
            |one| one.volume = "1".into(),
            |one| one.device = 9,
            |one| one.inode = 9,
            |one| one.git_dir = "/b/.git".into(),
            |one| one.own_dir = "/shop/.git/worktrees/pay1".into(),
            |one| one.own_inode = 9,
            |one| one.branch = None,
            |one| one.head = "b".repeat(40),
            |one| one.git_changed_at_ms = 9,
            |one| one.files = 9,
            |one| one.folders = 9,
            |one| one.disk_bytes = 9,
            |one| one.contents = Digest::of(b"b"),
            |one| one.pull_request = None,
            |one| one.pull_request = closed("shop/other"),
            |one| one.pull_request = merged(&"c".repeat(40)),
        ];
        for (at, change) in changes.iter().enumerate() {
            let mut now = planned();
            change(&mut now);
            assert!(planned().difference(&now).is_some(), "{at}");
        }
    }

    #[test]
    fn the_proof_of_an_integration_belongs_to_the_plan() {
        let (head, later) = ("a".repeat(40), "d".repeat(40));
        let with = |proof| WorktreeTask {
            // A detached one has a proof too.
            branch: None,
            pull_request: proof,
            ..planned()
        };
        let good = with(integrated(Revision::Earlier, 30, &later));
        good.check().unwrap();
        with(integrated(Revision::Exact, 30, &head))
            .check()
            .unwrap();
        for other in [
            integrated(Revision::Exact, 30, &head),
            integrated(Revision::Earlier, 31, &later),
            integrated(Revision::Earlier, 30, &"e".repeat(40)),
            None,
        ] {
            assert!(good.difference(&with(other)).is_some());
        }
        for wrong in [
            integrated(Revision::Exact, 30, &later),
            integrated(Revision::Earlier, 30, &head),
            integrated(Revision::Earlier, 12, &later),
            integrated(Revision::Earlier, 30, "main"),
        ] {
            assert!(with(wrong).check().is_err());
        }
        let json = serde_json::to_string(&good).unwrap();
        assert!(json.contains(r#""state":"integrated","integration":{"#));
        assert_eq!(serde_json::from_str::<WorktreeTask>(&json).unwrap(), good);
    }

    #[test]
    fn another_computer_cannot_plan_something_that_is_no_worktree() {
        planned().check().unwrap();
        let changes: [fn(&mut WorktreeTask); 9] = [
            |one| one.path = "/b/pay".into(),
            |one| one.path = "a/pay".into(),
            |one| one.own_dir = "/shop/.git".into(),
            |one| one.own_dir = "/shop/.git/worktrees/..".into(),
            |one| one.own_dir = "/else/worktrees/pay".into(),
            |one| one.head = "main".into(),
            |one| one.pull_request = closed("shop"),
            |one| one.pull_request = merged("main"),
            // Then nobody knows which pull request it is.
            |one| one.branch = None,
        ];
        for (at, change) in changes.iter().enumerate() {
            let mut wrong = planned();
            change(&mut wrong);
            assert!(wrong.check().is_err(), "{at}");
        }
    }
}
