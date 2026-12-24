//! Finds out whether the work of a checkout is in the default branch of the remote,
//! and which commits would be gone with the checkout. It asks only the Git on this
//! computer, without a network. `docs/worktrees.md` says how sure each answer is.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use crate::error::{Error, ErrorCode};
use crate::git::{Git, commit, success};
use crate::model::{Merge, MergeState, not_understood};
use crate::store::Store;

/// The default branch of the remote, as `git clone` and `git remote set-head` keep it.
const DEFAULT: &str = "refs/remotes/origin/HEAD";

/// It has to lead to one of these. A branch of this computer proves nothing.
const REMOTE: &str = "refs/remotes/origin/";

/// The most entries of a log. One question can hold far more commits than this.
const MAX_ENTRIES: usize = 5000;

/// The most files that the own commits changed, and the most bytes of their names. The
/// names are arguments of a question, and Fleet has to hold them all.
const MAX_OWN: usize = 2000;
const MAX_NAMES: usize = 128 * 1024;

/// The most that Git can say about that many files.
const MAX_LIST: usize = 1024 * 1024;

/// The most bytes of one file to compare. Several are held at the same time.
const MAX_TEXT: usize = 4 * 1024 * 1024;

/// The most files that both sides changed. Each one takes some questions.
const MAX_BOTH: usize = 100;

/// How the message in the log of a checkout begins if it got a commit there.
const WORK: [&str; 7] = [
    "commit",
    "am",
    "cherry-pick",
    "merge",
    "pull",
    "rebase",
    "revert",
];

/// Where Git keeps a commit from before it moved a checkout, also without a log. The
/// others, such as `MERGE_HEAD`, are only there while something is not finished. What is
/// in `FETCH_HEAD` came from somewhere else.
const BEFORE: [&str; 2] = ["ORIG_HEAD", "REBASE_HEAD"];

/// What a checkout has at this moment.
#[derive(Clone, Copy, Debug)]
pub struct Head<'a> {
    /// The whole number of the commit.
    pub commit: &'a str,
    /// Without `refs/heads/`. `None` if it is detached.
    pub branch: Option<&'a str>,
}

/// One checkout, and where files can be that Git has to compare.
#[derive(Clone, Copy)]
pub struct Work<'a> {
    pub git: &'a Git,
    pub folder: &'a Path,
    pub head: Head<'a>,
    pub store: &'a Store,
}

/// What the default branch is.
struct Base {
    name: String,
    commit: String,
}

/// A file in one commit: its kind and its contents.
type Entry = (String, String);

/// A file that is not the same in two commits. `None` where there is none.
struct Difference {
    old: Option<Entry>,
    new: Option<Entry>,
}

type Differences = BTreeMap<Vec<u8>, Difference>;

impl Work<'_> {
    /// Whether all commits up to this one are in the default branch.
    pub fn merge(&self) -> Merge {
        let base = match self.base() {
            Ok(base) => base,
            Err(e) => return Merge::unknown(e),
        };
        let own = match self.own_commits(&base) {
            Ok(own) => own,
            Err(e) => {
                return Merge {
                    into: Some(base.name),
                    ..Merge::unknown(e)
                };
            }
        };
        let compared = self.compare(&base, own);
        Merge {
            state: *compared.as_ref().unwrap_or(&MergeState::Unknown),
            into: Some(base.name),
            own_commits: Some(own),
            is_unused: match own {
                // Only a hint, so that it is not known is no problem.
                0 => self.log("HEAD").ok().and_then(|log| is_unused(&log)),
                _ => Some(false),
            },
            problem: compared.err(),
        }
    }

    fn base(&self) -> Result<Base, Error> {
        let format = "--format=%(symref) %(objectname)";
        let output = success(
            self.git
                .ask(self.folder, &["for-each-ref", format, DEFAULT])?,
        )?;
        let text = String::from_utf8(output).map_err(|_| not_understood("the default branch"))?;
        let parts: Vec<_> = text.trim_end().split(' ').collect();
        let is_commit = |text: &str| commit(text.as_bytes()).is_some();
        match parts[..] {
            [name, at] if name.starts_with(REMOTE) && is_commit(at) => Ok(Base {
                name: name.into(),
                commit: at.into(),
            }),
            _ => {
                let message = "it is not known here what the default branch of 'origin' is; \
                               'git remote set-head origin --auto' asks the remote";
                Err(Error::new(ErrorCode::MissingFile, message))
            }
        }
    }

    fn count(&self, args: &[&str]) -> Result<u32, Error> {
        let output = success(self.git.ask(self.folder, args)?)?;
        let count = std::str::from_utf8(&output).ok();
        let count = count.and_then(|text| text.trim_end().parse().ok());
        count.ok_or_else(|| not_understood("a number of commits"))
    }

    fn own_commits(&self, base: &Base) -> Result<u32, Error> {
        let not_in = format!("^{}", base.commit);
        self.count(&["rev-list", "--count", self.head.commit, &not_in, "--"])
    }

    fn compare(&self, base: &Base, own: u32) -> Result<MergeState, Error> {
        match own {
            0 => Ok(MergeState::Ancestor),
            _ => self.has_same_result(base),
        }
    }

    /// Whether merging would change nothing: each file that the own commits changed is
    /// in the default branch in the same way, or with later changes next to it.
    ///
    /// Git can merge everything at once, but that writes in the repository. This looks
    /// at each path alone, so work in a file that got another name there is not found.
    fn has_same_result(&self, base: &Base) -> Result<MergeState, Error> {
        let args = ["merge-base", "--all", &base.commit, self.head.commit];
        let told = self.git.ask(self.folder, &args)?;
        if told.code == Some(1) && told.output.is_empty() {
            // They have nothing in common.
            return Ok(MergeState::NotMerged);
        }
        let start = success(told)?;
        let start = start.trim_ascii_end();
        if start.contains(&b'\n') {
            // Seen from one of them, work of the other can look as if nobody did it.
            let message = "both sides were merged into each other, so their history has more \
                           than one beginning";
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        let start = commit(start).ok_or_else(|| not_understood("the history"))?;
        let own = self.differences(&start, self.head.commit, &[])?;
        let names: Vec<_> = own.keys().map(|path| OsStr::from_bytes(path)).collect();
        if names.iter().map(|name| name.len()).sum::<usize>() > MAX_NAMES {
            return Err(too_many());
        }
        // Without the names this would be everything that others did since then.
        let mut there = match names.is_empty() {
            true => Differences::new(),
            false => self.differences(self.head.commit, &base.commit, &names)?,
        };
        // A name can be that of a folder there, with other files in it.
        there.retain(|path, _| own.contains_key(path));
        if there.len() > MAX_BOTH {
            let message = format!("more than {MAX_BOTH} files were changed on both sides");
            return Err(Error::new(ErrorCode::MessageTooLarge, message));
        }
        let mut texts = Vec::new();
        for (path, there) in &there {
            // What is the same on both sides is not in `there`.
            let (before, ours, theirs) = (&own[path].old, &there.old, &there.new);
            let (Some(before), Some(ours), Some(theirs)) = (before, ours, theirs) else {
                return Ok(MergeState::NotMerged);
            };
            let is_file = |entry: &Entry| entry.0.starts_with("100");
            let has_mode = before.0 == ours.0 || ours.0 == theirs.0;
            if ![before, ours, theirs].into_iter().all(is_file) || !has_mode {
                return Ok(MergeState::NotMerged);
            }
            if before.1 != ours.1 {
                texts.push([&theirs.1, &before.1, &ours.1]);
            }
        }
        let place = self.store.scratch()?;
        for texts in texts {
            if !self.is_in(place.path(), texts)? {
                return Ok(MergeState::NotMerged);
            }
        }
        Ok(MergeState::SameResult)
    }

    /// Which files are not the same. With `names` it is only about those.
    fn differences(&self, old: &str, new: &str, names: &[&OsStr]) -> Result<Differences, Error> {
        let args = [
            "--literal-pathspecs",
            "diff-tree",
            "-r",
            "-z",
            "--raw",
            "--no-renames",
            "--full-index",
            // The repository can say that a submodule never differs.
            "--ignore-submodules=none",
            old,
            new,
            "--",
        ];
        let told = self.git.ask_about(self.folder, &args, names, MAX_LIST);
        let output = success(told.map_err(|e| match e.code {
            ErrorCode::MessageTooLarge => too_many(),
            _ => e,
        })?)?;
        let found = differences(&output);
        let found = found.ok_or_else(|| not_understood("what differs between two commits"))?;
        match found.len() > MAX_OWN {
            true => Err(too_many()),
            false => Ok(found),
        }
    }

    /// Whether the first text stays the same if the change from the second to the third
    /// is made in it.
    fn is_in(&self, place: &Path, texts: [&String; 3]) -> Result<bool, Error> {
        let names = ["theirs", "before", "ours"];
        let mut theirs = None;
        for (name, text) in names.into_iter().zip(texts) {
            let args = ["cat-file", "blob", text];
            let told = self.git.ask_about(self.folder, &args, &[], MAX_TEXT)?;
            let text = success(told)?;
            fs::write(place.join(name), &text).map_err(|e| {
                let message = format!("cannot write a temporary file: {e}");
                Error::new(ErrorCode::Internal, message)
            })?;
            theirs.get_or_insert(text);
        }
        // In a folder without a repository, so no setting of one counts. It ends with
        // how many places do not go together, or with 255 for what is no text.
        let args = [
            "merge-file",
            "--stdout",
            "--quiet",
            names[0],
            names[1],
            names[2],
        ];
        let told = self.git.ask_about(place, &args, &[], 2 * MAX_TEXT)?;
        Ok(told.code == Some(0) && Some(told.output) == theirs)
    }

    /// How many commits only this checkout still knows, because it is detached, or
    /// because of its own log or of [`BEFORE`]. What the log of its branch holds stays.
    pub fn only_here(&self) -> Result<u32, Error> {
        let mut own: BTreeSet<_> = self.log("HEAD")?.into_iter().map(|(at, _)| at).collect();
        own.insert(self.head.commit.to_owned());
        for name in BEFORE {
            own.extend(self.git.commit_at(self.folder, name)?);
        }
        let mut kept = BTreeSet::new();
        if let Some(branch) = self.head.branch {
            let log = self.log(&format!("refs/heads/{branch}"))?;
            kept.extend(log.into_iter().map(|(at, _)| at));
        }
        own.retain(|at| !kept.contains(at));
        // Git keeps these for each checkout, and all others for the whole repository.
        let mut args = vec!["rev-list", "--count", "--ignore-missing"];
        args.extend(own.iter().map(String::as_str));
        args.extend([
            "--glob=refs/worktree/*",
            "--glob=refs/bisect/*",
            "--glob=refs/rewritten/*",
        ]);
        args.push("--not");
        args.extend(["--exclude=refs/worktree/*", "--exclude=refs/bisect/*"]);
        args.extend(["--exclude=refs/rewritten/*", "--glob=refs/*"]);
        args.extend(kept.iter().map(String::as_str));
        args.push("--");
        self.count(&args)
    }

    /// Where a branch or `HEAD` was before, the newest first, and what it was for.
    fn log(&self, name: &str) -> Result<Vec<(String, String)>, Error> {
        let most = format!("--max-count={}", MAX_ENTRIES + 1);
        let args = [
            "log",
            "--walk-reflogs",
            "--format=%H %gs",
            &most,
            name,
            "--",
        ];
        let output = success(self.git.ask(self.folder, &args)?)?;
        let text = String::from_utf8_lossy(&output);
        let entries = text.lines().map(|line| {
            let (at, what) = line.split_once(' ')?;
            Some((commit(at.as_bytes())?, what.to_owned()))
        });
        let entries: Option<Vec<_>> = entries.collect();
        let entries = entries.ok_or_else(|| not_understood("the log of a checkout"))?;
        if entries.len() > MAX_ENTRIES {
            let message = format!("the log of a checkout has more than {MAX_ENTRIES} entries");
            return Err(Error::new(ErrorCode::MessageTooLarge, message));
        }
        Ok(entries)
    }
}

fn too_many() -> Error {
    let message = format!("more than {MAX_OWN} files were changed, or their names are too long");
    Error::new(ErrorCode::MessageTooLarge, message)
}

/// Reads lines like `:100644 000000 <old> <new> D`, each with a path after it.
fn differences(output: &[u8]) -> Option<Differences> {
    let mut parts = output.split(|b| *b == 0);
    let mut found = Differences::new();
    while let Some(line) = parts.next().filter(|line| !line.is_empty()) {
        let line = std::str::from_utf8(line).ok()?.strip_prefix(':')?;
        let parts_of_line: Vec<_> = line.split(' ').collect();
        let [old_kind, new_kind, old, new, _] = parts_of_line[..] else {
            return None;
        };
        let entry = |kind: &str, at: &str| Some((kind.to_owned(), commit(at.as_bytes())?));
        let difference = Difference {
            old: entry(old_kind, old),
            new: entry(new_kind, new),
        };
        found.insert(parts.next()?.to_owned(), difference);
    }
    Some(found)
}

/// Whether nobody made a commit, from the log of the checkout. `None` if the log is
/// gone or says something else, such as that another branch was here.
fn is_unused(log: &[(String, String)]) -> Option<bool> {
    let is_work = |what: &str| WORK.iter().any(|word| what.starts_with(word));
    if log.iter().any(|(_, what)| is_work(what)) {
        return Some(false);
    }
    // Making a checkout gives one entry without a text, and then this one.
    let is_new = |what: &str| what.is_empty() || what == "reset: moving to HEAD";
    let is_all_new = !log.is_empty() && log.iter().all(|(_, what)| is_new(what));
    is_all_new.then_some(true)
}
