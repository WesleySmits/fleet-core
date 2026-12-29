//! Git projects and their checkouts: what is known about them, and what a person
//! should look at. `docs/projects.md` explains the values.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::id::text_type;
use super::{Digest, Millis, SinceScan};
use crate::error::{Error, ErrorCode};

const ID_DIGITS: usize = 12;

fn is_short_hex(text: &str) -> bool {
    let is_digit = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    text.len() == ID_DIGITS && text.bytes().all(is_digit)
}

text_type!(
    /// One repository on one computer, with all its checkouts. It stays the same
    /// as long as the repository stays in the same folder.
    ProjectId, is_short_hex, "a project ID of 12 lowercase hexadecimal digits"
);
text_type!(
    /// One folder with files of a project. It belongs to the path.
    CheckoutId, is_short_hex, "a checkout ID of 12 lowercase hexadecimal digits"
);

impl ProjectId {
    /// `git_dir` is the canonical path of what all checkouts share.
    pub fn of(git_dir: &str) -> Self {
        Self(short(git_dir))
    }
}

impl CheckoutId {
    /// `path` is canonical.
    pub fn of(path: &str) -> Self {
        Self(short(path))
    }
}

fn short(path: &str) -> String {
    Digest::of(path.as_bytes()).hex()[..ID_DIGITS].to_owned()
}

/// One repository. Two checkouts belong to the same project if Git keeps their
/// history in the same folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub id: ProjectId,
    /// The name of its folder, for people. Two projects can have the same one.
    pub name: String,
    /// Where Git keeps what all checkouts share.
    pub git_dir: String,
    /// Host and path, never a user or password. `None` if there is no remote or
    /// its address has another form.
    pub remote: Option<String>,
    pub checkouts: Vec<Checkout>,
    /// How many there are next to these.
    pub checkouts_left_out: u32,
    /// Whether the last look found it. If not, everything here is from before.
    pub is_seen: bool,
    pub last_seen_ms: Millis,
    /// About the project as a whole. A checkout has its own.
    pub problems: Vec<Error>,
}

impl Project {
    /// Whether the last look found all of its checkouts, and all of them are here.
    pub fn is_known(&self) -> bool {
        self.is_seen && self.problems.is_empty() && self.checkouts_left_out == 0
    }

    /// What weighs most of all that a person should look at. It is also a reason if not all
    /// of it is known, because then nobody knows that it is fine. A checkout that Fleet
    /// removed since then gives none.
    pub fn reason(&self) -> Option<Attention> {
        let reasons = self
            .checkouts
            .iter()
            .filter(|one| !one.is_gone())
            .flat_map(|one| &one.attention)
            .copied();
        reasons
            .chain((!self.is_known()).then_some(Attention::Unreadable))
            .min()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkout {
    pub id: CheckoutId,
    pub path: String,
    /// The one that the repository was made with. The others are linked to it.
    pub is_main: bool,
    /// Git knows it, but the folder is not there, while the folder around it is.
    pub is_missing: bool,
    /// False if its disk is not there. Then nobody knows how it is now, and `state` is
    /// from before.
    pub is_seen: bool,
    /// Whether it is on another disk than the home folder. If it is missing this is
    /// about the folder around it. `None` if nobody knows.
    pub is_other_disk: Option<bool>,
    /// Somebody told Git never to clean it up.
    pub is_locked: bool,
    pub is_detached: bool,
    /// `None` if it is detached or unknown.
    pub branch: Option<String>,
    /// The commit. `None` if there is none yet or it is unknown.
    pub head: Option<String>,
    pub last_commit_ms: Option<Millis>,
    /// `None` if it could not be read, and `problems` says why, or if the folder
    /// is missing.
    pub state: Option<CheckoutState>,
    pub attention: Vec<Attention>,
    pub problems: Vec<Error>,
    /// `None` if Fleet did nothing to it since then, see [`super::ChangesSinceScan`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_scan: Option<SinceScan>,
}

impl Checkout {
    /// Fleet removed it after this look.
    pub fn is_gone(&self) -> bool {
        self.since_scan.as_ref().is_some_and(SinceScan::is_gone)
    }

    /// Nobody can tell whether Fleet left it as this look saw it.
    pub fn is_uncertain(&self) -> bool {
        self.since_scan
            .as_ref()
            .is_some_and(SinceScan::is_uncertain)
    }

    pub(super) fn conflicted_files(&mut self) -> Option<&mut Vec<String>> {
        self.state.as_mut()?.conflicted_files.as_mut()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutState {
    /// `None` if the branch has none.
    pub upstream: Option<Upstream>,
    /// Files that differ from what is staged.
    pub changed: u32,
    pub staged: u32,
    /// A new folder counts once.
    pub untracked: u32,
    pub conflicted: u32,
    /// Some of those, below the checkout. `conflicted` counts all of them, also one
    /// with a name that cannot be shown. `None` if there are none, or if an older Fleet
    /// looked, which did not tell them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicted_files: Option<Vec<String>>,
    pub operation: Option<GitOperation>,
}

/// The branch elsewhere that a branch follows, as far as this computer knows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upstream {
    pub name: String,
    /// Both `None` if they cannot be compared, mostly because it is gone.
    pub ahead: Option<u32>,
    pub behind: Option<u32>,
}

/// What Git is in the middle of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitOperation {
    Merge,
    Rebase,
    /// `git am`
    ApplyMailbox,
    CherryPick,
    Revert,
    Bisect,
}

/// Why a person should look at a checkout. What weighs most comes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Attention {
    Conflicted,
    OperationInProgress,
    Uncommitted,
    Unpushed,
    /// The branch that it follows does not exist any more.
    UpstreamGone,
    /// There is a remote, but nothing tells whether these commits are there.
    NoUpstream,
    /// These commits are only in this repository.
    NoRemote,
    Detached,
    FolderMissing,
    /// Nobody knows how it is, so it is not fine either.
    Unreadable,
}

/// All reasons that there are, sorted. `has_remote` is also true if nobody knows.
pub fn attention(checkout: &Checkout, has_remote: bool) -> Vec<Attention> {
    use Attention::*;
    if checkout.is_missing {
        return vec![FolderMissing];
    }
    let Some(state) = &checkout.state else {
        return vec![Unreadable];
    };
    let has_remote = has_remote || checkout.head.is_none();
    let has_commit = checkout.head.is_some();
    let upstream = state.upstream.as_ref();
    let is_gone = upstream.is_some_and(|up| up.ahead.is_none());
    let reasons = [
        (Conflicted, state.conflicted > 0),
        (OperationInProgress, state.operation.is_some()),
        (
            Uncommitted,
            state.changed > 0 || state.staged > 0 || state.untracked > 0,
        ),
        (
            Unpushed,
            upstream.is_some_and(|up| up.ahead.is_some_and(|ahead| ahead > 0)),
        ),
        (UpstreamGone, has_commit && is_gone),
        (
            NoUpstream,
            has_commit && has_remote && upstream.is_none() && !checkout.is_detached,
        ),
        (NoRemote, !has_remote),
        (Detached, checkout.is_detached),
        (Unreadable, !checkout.is_seen),
    ];
    let reasons = reasons.into_iter().filter(|(_, applies)| *applies);
    reasons.map(|(reason, _)| reason).collect()
}

/// The address of a remote as host and path. A user, password, port and what
/// follows a `?` or `#` are left out, because any of them can hold a secret.
/// `None` for a form that is not known.
pub fn remote_name(url: &str) -> Option<String> {
    let is_plain = |text: &str| !text.is_empty() && !text.contains(char::is_control);
    let named = |host: &str, path: &str| {
        // Written wrongly, so a secret can be in any part of it.
        if host.contains(['?', '#']) || path.contains('@') {
            return None;
        }
        let path = path.split(['?', '#']).next().unwrap_or_default();
        let path = path.trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        (is_plain(host) && is_plain(path)).then(|| format!("{host}/{path}"))
    };
    if let Some((scheme, rest)) = url.split_once("://") {
        if !["https", "http", "ssh", "git", "git+ssh"].contains(&scheme) {
            return None;
        }
        let (server, path) = rest.split_once('/')?;
        // A password can hold an `@` that nobody escaped.
        let host = server.rsplit('@').next().unwrap_or_default();
        let (host, port) = match host.strip_prefix('[') {
            Some(address) => address.split_once(']')?,
            None => host.split_at(host.find(':').unwrap_or(host.len())),
        };
        // Anything else than a number can be a password of which the host was forgotten.
        let is_number = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
        if !port.is_empty() && !port.strip_prefix(':').is_some_and(is_number) {
            return None;
        }
        return named(host, path);
    }
    // `user@host:path`. Anything with a `/` before the colon is a local path, and
    // two colons start another program.
    let (server, path) = url.split_once(':')?;
    if server.contains('/') || path.starts_with(':') {
        return None;
    }
    named(server.rsplit('@').next().unwrap_or_default(), path)
}

/// For a value of the wrong form that Git gave.
pub(crate) fn not_understood(what: &str) -> Error {
    let message = format!("Git gave an answer about {what} that Fleet does not understand");
    Error::new(ErrorCode::InvalidMessage, message)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A checkout with nothing to say about it.
    pub fn checkout(path: &str) -> Checkout {
        Checkout {
            id: CheckoutId::of(path),
            path: path.into(),
            is_main: false,
            is_missing: false,
            is_seen: true,
            is_other_disk: Some(false),
            is_locked: false,
            is_detached: false,
            branch: Some("main".into()),
            head: Some("a".repeat(40)),
            last_commit_ms: Some(1),
            state: Some(CheckoutState {
                upstream: Some(Upstream {
                    name: "origin/main".into(),
                    ahead: Some(0),
                    behind: Some(3),
                }),
                changed: 0,
                staged: 0,
                untracked: 0,
                conflicted: 0,
                conflicted_files: None,
                operation: None,
            }),
            attention: Vec::new(),
            problems: Vec::new(),
            since_scan: None,
        }
    }

    fn with(change: impl FnOnce(&mut Checkout, &mut CheckoutState)) -> Vec<Attention> {
        let mut checkout = checkout("/home/example/a");
        let mut state = checkout.state.take().unwrap();
        change(&mut checkout, &mut state);
        checkout.state = Some(state);
        attention(&checkout, true)
    }

    #[test]
    fn each_reason_stands_for_one_fact() {
        use Attention::*;
        assert_eq!(with(|_, _| {}), []);
        assert_eq!(with(|_, s| s.conflicted = 1), [Conflicted]);
        let merging = |s: &mut CheckoutState| s.operation = Some(GitOperation::Merge);
        assert_eq!(with(|_, s| merging(s)), [OperationInProgress]);
        assert_eq!(with(|_, s| s.changed = 1), [Uncommitted]);
        assert_eq!(with(|_, s| s.staged = 1), [Uncommitted]);
        assert_eq!(with(|_, s| s.untracked = 1), [Uncommitted]);
        let ahead = |s: &mut CheckoutState, ahead| s.upstream.as_mut().unwrap().ahead = ahead;
        assert_eq!(with(|_, s| ahead(s, Some(2))), [Unpushed]);
        assert_eq!(with(|_, s| ahead(s, None)), [UpstreamGone]);
        assert_eq!(with(|_, s| s.upstream = None), [NoUpstream]);
        let detach = |c: &mut Checkout, s: &mut CheckoutState| {
            (c.branch, c.is_detached, s.upstream) = (None, true, None);
        };
        assert_eq!(with(detach), [Detached]);
    }

    #[test]
    fn what_is_not_known_is_not_fine() {
        let mut unknown = checkout("/home/example/a");
        unknown.state = None;
        assert_eq!(attention(&unknown, true), [Attention::Unreadable]);
        // What it was before does not make it fine.
        let mut away = checkout("/home/example/a");
        away.is_seen = false;
        assert_eq!(attention(&away, true), [Attention::Unreadable]);
        unknown.is_missing = true;
        assert_eq!(attention(&unknown, true), [Attention::FolderMissing]);
    }

    #[test]
    fn commits_without_any_remote_are_only_here() {
        let mut local = checkout("/home/example/a");
        local.state.as_mut().unwrap().upstream = None;
        assert_eq!(attention(&local, false), [Attention::NoRemote]);
        // Without a commit there is nothing to lose.
        local.head = None;
        assert_eq!(attention(&local, true), []);
        assert_eq!(attention(&local, false), []);
    }

    #[test]
    fn a_remote_is_shown_without_anything_secret() {
        for (url, shown) in [
            (
                "https://example.com/alice/shop.git",
                Some("example.com/alice/shop"),
            ),
            (
                "https://alice:pa@ss@example.com:8443/shop?key=1#x",
                Some("example.com/shop"),
            ),
            (
                "ssh://git@example.com:22/alice/shop",
                Some("example.com/alice/shop"),
            ),
            (
                "git@example.com:alice/shop.git",
                Some("example.com/alice/shop"),
            ),
            ("ssh://git@[2001:db8::1]:22/shop", Some("2001:db8::1/shop")),
            ("work:shop", Some("work/shop")),
            ("https://token@example.com", None),
            ("https://example.com?token=secret/shop", None),
            ("alice:secret@example.com:shop.git", None),
            ("alice:secret?x@example.com:shop.git", None),
            ("https://alice:sec/ret#x@example.com/shop", None),
            ("https://alice:secret/shop", None),
            ("ssh://[2001:db8::1]secret/shop", None),
            ("ssh://[2001:db8::1]1234/shop", None),
            ("https://secret:/shop", None),
            ("https://example.com/", None),
            ("ext::sh -c secret% %S", None),
            ("/srv/git/a:b.git", None),
            ("../shop", None),
            ("file:///srv/git/shop", None),
            ("https://example.com/a\nb", None),
            ("", None),
        ] {
            assert_eq!(remote_name(url).as_deref(), shown, "{url}");
        }
    }

    #[test]
    fn an_id_belongs_to_a_path() {
        let id = ProjectId::of("/home/example/shop/.git");
        assert_eq!(id, ProjectId::of("/home/example/shop/.git"));
        assert_ne!(id, ProjectId::of("/home/example/shop2/.git"));
        assert_eq!(id.as_str().parse::<ProjectId>().unwrap(), id);
        assert!("../etc/passwd".parse::<CheckoutId>().is_err());
        assert!("ABCDEF012345".parse::<CheckoutId>().is_err());
    }
}
