//! Asks Git about a repository without changing it, without a network and without
//! letting the repository start a program. `docs/projects.md` says what that takes.

mod changes;
mod compare;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::str::from_utf8;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::config::unreadable;
use crate::error::{Error, ErrorCode};
use crate::model::{GitOperation, Millis, Upstream, is_inside, not_understood};
use crate::tool::{self, Told, Tool};

pub use changes::{Change, Changes, Version};
pub use compare::{Different, Pointer};

const GIT: &str = "/usr/bin/git";

/// These win from the settings of the repository and of the user. The first three
/// name programs, the next two make Git start itself or reach for a network. With
/// another value of the last two Git does not see a change that keeps the size and
/// puts the time back.
const SETTINGS: [&str; 8] = [
    "core.fsmonitor=false",
    "core.hooksPath=/dev/null",
    "log.showSignature=false",
    "status.submoduleSummary=false",
    "protocol.allow=never",
    "core.trustctime=true",
    "core.checkStat=default",
    // Fleet names each repository itself, also one without files of its own.
    "safe.bareRepository=all",
];

const VARIABLES: [(&str, &str); 7] = [
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_TERMINAL_PROMPT", "0"),
    // Some repositories leave out contents and fetch them when they are needed.
    // Older versions of Git only know the second way to refuse that: a list of what
    // is allowed, which also wins from the settings of the repository.
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_ALLOW_PROTOCOL", "none"),
    ("GIT_SSH_COMMAND", "false"),
    // Somebody can tell Git to show another history than the one that there is.
    ("GIT_NO_REPLACE_OBJECTS", "1"),
    // No such file. Git warns about each one that is there, also an empty one.
    ("GIT_GRAFT_FILE", "/dev/null/none"),
];

/// Where a person can keep settings and attributes for Git. They can name a filter.
const PLACES: [&str; 2] = ["XDG_CONFIG_HOME", "GIT_CONFIG_GLOBAL"];

/// Then the mode of a file counts, and so does whether it is a link, whatever the
/// repository says. A name with other capitals is always another name: a repository can
/// come from a disk where it was not.
const STRICT: [&str; 6] = [
    "-c",
    "core.fileMode=true",
    "-c",
    "core.symlinks=true",
    "-c",
    "core.ignoreCase=false",
];

/// The most output of one question. Four are asked at the same time.
const MAX_OUTPUT: usize = 8 * 1024 * 1024;

/// The most names of ignored files, all together.
const MAX_IGNORED: usize = 4 * 1024 * 1024;

/// The most names of files with a conflict that are kept for one checkout, and how long
/// they are together. A person who has more than this to solve needs the number.
const MAX_CONFLICTED: usize = 20;
const MAX_CONFLICTED_BYTES: usize = 8 * 1024;

/// How somebody can let Git forget the worktrees that are gone. This never deletes a
/// folder with files of a person, which `git worktree remove` does with whatever is at the
/// path.
pub const PRUNE: &str = "'git worktree prune -n' in the project shows what Git would forget, also \
                         worktrees on a disk that is not connected, and 'git worktree prune' does \
                         it";

/// More filters than this in one repository are no filters.
const MAX_FILTERS: usize = 100;

/// The same for hooks that have a name in the settings.
const MAX_HOOKS: usize = 100;

/// A file in which Git says where another folder is.
const MAX_POINTER: u64 = 16 * 1024;

/// Git on this computer. All its questions together end at the deadline.
#[derive(Clone)]
pub struct Git {
    program: PathBuf,
    deadline: Instant,
    stop: Arc<AtomicBool>,
}

/// One line of `git worktree list`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    pub is_bare: bool,
    pub is_detached: bool,
    pub is_locked: bool,
    /// Without `refs/heads/`.
    pub branch: Option<String>,
    /// `None` before the first commit.
    pub head: Option<String>,
}

/// What `git status` says about one checkout.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<Upstream>,
    pub changed: u32,
    pub staged: u32,
    pub untracked: u32,
    pub conflicted: u32,
    /// Some of those, below the checkout: what can be shown and fits in the limits.
    pub conflicted_files: Vec<String>,
    /// How many of those have a name that nobody can be shown.
    pub conflicted_unnamed: u32,
}

impl Status {
    /// Every one counts, also if its name is not kept.
    fn conflict(&mut self, name: &[u8]) {
        self.conflicted += 1;
        let Some(name) = from_utf8(name).ok().filter(|name| is_inside(name)) else {
            self.conflicted_unnamed += 1;
            return;
        };
        let length: usize = self.conflicted_files.iter().map(String::len).sum();
        if self.conflicted_files.len() < MAX_CONFLICTED
            && length + name.len() <= MAX_CONFLICTED_BYTES
        {
            self.conflicted_files.push(name.into());
        }
    }
}

/// What Git says about the checkouts of one repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Worktrees {
    /// The main one first.
    pub all: Vec<Worktree>,
    /// How many have a path that is no text.
    pub unnamed: u32,
    /// Why there can be more than Git says.
    pub hidden: Option<Error>,
}

/// What `git ls-files` says about a file that `git status` does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quiet {
    /// Somebody told Git not to look at it. It does not have to be there.
    Hidden,
    /// A program changes it before Git keeps it, so what is here can be more than what
    /// Git has. Git only remembers the size and the times of what is here.
    Filtered,
    Submodule,
}

/// The settings of a repository that Fleet needs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// Each filter that is a program. Git takes any bytes as a name, and one that was
    /// changed into text would name another filter.
    filters: BTreeSet<OsString>,
    /// Name and address. An address can hold a password, so never show it.
    remotes: Vec<(String, String)>,
}

impl Settings {
    /// The address of `origin`, or else of the first remote. It can hold a password.
    pub fn remote(&self) -> Option<&str> {
        let origin = self.remotes.iter().find(|(name, _)| name == "origin");
        let remote = origin.or(self.remotes.first());
        remote.map(|(_, url)| url.as_str())
    }
}

fn git_program() -> Result<PathBuf, Error> {
    if cfg!(target_os = "macos") {
        static REAL: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
        let found = REAL.get_or_init(|| find_developer_tools().map_err(|e| e.to_string()));
        found
            .clone()
            .map_err(|msg| Error::new(ErrorCode::NotInstalled, msg))
    } else {
        tool::first(&[GIT]).map(|_| PathBuf::from(GIT))
    }
}

impl Git {
    /// `not-installed` if there is no Git. Everything stops within about a second
    /// when `stop` becomes true.
    pub fn find(stop: Arc<AtomicBool>) -> Result<Self, Error> {
        let program = git_program()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        Ok(Self {
            program,
            deadline,
            stop,
        })
    }

    /// The same Git with this much time from now on.
    pub fn within(&self, limit: Duration) -> Self {
        Self {
            program: self.program.clone(),
            deadline: Instant::now() + limit,
            stop: self.stop.clone(),
        }
    }

    /// Asks one question about the repository in exactly this folder, never about
    /// one around it. Only for commands of Git that read, and that do not look at
    /// the contents of files: see [`Git::status`] for those.
    pub fn ask(&self, folder: &Path, args: &[&str]) -> Result<Told, Error> {
        self.run(&self.tool(folder, args))
    }

    /// The same with names of files, and with a limit on the output.
    pub(crate) fn ask_about(
        &self,
        folder: &Path,
        args: &[&str],
        paths: &[&OsStr],
        most: usize,
    ) -> Result<Told, Error> {
        self.run(&self.tool(folder, args).args(paths).most(most))
    }

    fn run(&self, tool: &Tool) -> Result<Told, Error> {
        self.run_using(tool, &mut |_| Ok(()))
    }

    /// Gives each line that ends with a zero to `read`, and keeps none of them. There can
    /// be one for each file of the repository. The rest is in the answer.
    fn run_lines(
        &self,
        tool: &Tool,
        read: &mut dyn FnMut(&[u8]) -> Result<(), Error>,
    ) -> Result<Told, Error> {
        self.run_using(tool, &mut |output| {
            let Some(end) = output.iter().rposition(|b| *b == 0) else {
                return Ok(());
            };
            output[..end].split(|b| *b == 0).try_for_each(&mut *read)?;
            output.drain(..=end);
            Ok(())
        })
    }

    fn run_using(
        &self,
        tool: &Tool,
        take: &mut dyn FnMut(&mut Vec<u8>) -> Result<(), Error>,
    ) -> Result<Told, Error> {
        let mut go_on = || match self.stop.load(Ordering::Relaxed) {
            true => Err(Error::new(
                ErrorCode::Internal,
                "nobody waits for Git any more",
            )),
            false => Ok(()),
        };
        let told = tool.run_using(&mut go_on, take);
        // It has what is left of the time for several questions, and that number
        // says nothing to anybody.
        told.map_err(|e| match e.code {
            ErrorCode::TimedOut => Error::new(e.code, "Git gave no answer in time"),
            _ => e,
        })
    }

    fn tool(&self, folder: &Path, args: &[&str]) -> Tool {
        let around = folder.parent().unwrap_or(folder);
        let mut tool = Tool::new(&self.program)
            .args(["--no-pager", "--no-optional-locks"])
            .limit(self.deadline.saturating_duration_since(Instant::now()))
            .most(MAX_OUTPUT)
            .env("GIT_CEILING_DIRECTORIES", around);
        for (name, value) in VARIABLES {
            tool = tool.env(name, value);
        }
        for name in PLACES {
            if let Some(value) = std::env::var_os(name) {
                tool = tool.env(name, value);
            }
        }
        for setting in SETTINGS {
            tool = tool.args(["-c", setting]);
        }
        tool.args([OsString::from("-C"), folder.into()]).args(args)
    }

    /// The start of a question for which Git writes an index or a reference, also if that
    /// is in a folder of Fleet. Git starts a hook for each of those. `core.hooksPath` only
    /// stops the ones that are files: since 2.54 the settings can name others, and these
    /// have to be turned off one by one.
    pub fn without_hooks(&self, folder: &Path, args: &[&str]) -> Result<Tool, Error> {
        let wanted = r"^hook\.(.*\.)?(command|event)$";
        let named = ["config", "-z", "--name-only", "--get-regexp", wanted];
        let told = self.ask(folder, &named)?;
        let names = match told.code == Some(1) && told.output.is_empty() {
            true => BTreeSet::new(),
            false => hooks(&success(told)?),
        };
        if names.len() > MAX_HOOKS {
            let message = format!("the settings of Git name more than {MAX_HOOKS} hooks");
            return Err(Error::new(ErrorCode::NotPermitted, message));
        }
        // Not with `-c`: the name of a hook can hold a `=`.
        let off = names.iter().map(|name| {
            let mut off = OsString::from("--config-env=hook.");
            off.push(name);
            off.push(".enabled=FLEET_OFF");
            off
        });
        let tool = self.tool(folder, &[]).env("FLEET_OFF", "false");
        Ok(tool.args(off).args(args))
    }

    /// All checkouts of a repository.
    pub fn worktrees(&self, folder: &Path) -> Result<Worktrees, Error> {
        let shared = dirs(folder)?.shared;
        let before = registered(&shared);
        let told = self.ask(folder, &["worktree", "list", "--porcelain", "-z"])?;
        if told.code == Some(129) {
            let message = "this version of Git is too old; Fleet needs 2.36 or newer";
            return Err(Error::new(ErrorCode::UnsupportedVersion, message));
        }
        let mut found = worktrees(&success(told)?)?;
        found.hidden = hidden(&found, before, &shared);
        Ok(found)
    }

    /// The commit that a reference is at. `None` if there is no such reference.
    pub fn commit_at(&self, folder: &Path, name: &str) -> Result<Option<String>, Error> {
        let told = self.ask(folder, &["rev-parse", "--verify", "--quiet", name])?;
        match told.code == Some(1) && told.output.is_empty() {
            true => Ok(None),
            false => Ok(commit(success(told)?.trim_ascii_end())),
        }
    }

    pub fn settings(&self, folder: &Path) -> Result<Settings, Error> {
        let wanted = r"^(filter\..*\.(clean|process)|remote\..*\.url)$";
        let told = self.ask(folder, &["config", "-z", "--get-regexp", wanted])?;
        // That there is none is no error.
        if told.code == Some(1) && told.output.is_empty() {
            return Ok(Settings::default());
        }
        Ok(settings(&success(told)?))
    }

    /// What differs from the last commit. A filter would be a program that the
    /// repository chooses, so all of them are off. A submodule only counts if
    /// another commit of it is checked out: Fleet does not look inside.
    ///
    /// A branch that follows one of the same repository has no upstream here, because
    /// that says nothing about whether its commits are anywhere else. A remote can also
    /// be set to change the own branches, and then a branch follows itself.
    pub fn status(&self, folder: &Path) -> Result<Status, Error> {
        self.look(folder, &[], "--ignored=no")
            .map(|(status, _)| status)
    }

    /// The same with the files and folders that Git ignores, below this one. A folder
    /// is there once if a rule is about the folder itself. Here it also counts if only
    /// the mode of a file changed, or a link became a file, whatever the settings say.
    /// On a disk that cannot keep these every file can seem to be changed.
    pub fn status_with_ignored(&self, folder: &Path) -> Result<(Status, Vec<PathBuf>), Error> {
        self.look(folder, &STRICT, "--ignored=matching")
    }

    fn look(
        &self,
        folder: &Path,
        settings: &[&str],
        ignored: &str,
    ) -> Result<(Status, Vec<PathBuf>), Error> {
        let mut reading = StatusLines::default();
        self.status_of(folder, settings, ignored, &mut |line| reading.add(line))?;
        let (mut found, ignored) = reading.end()?;
        if let (Some(branch), Some(_)) = (&found.branch, &found.upstream) {
            // The name that Git gave is a short one, and can be of either kind.
            let branch = format!("refs/heads/{branch}");
            let asked = ["for-each-ref", "--format=%(upstream)", &branch];
            if success(self.ask(folder, &asked)?)?.starts_with(b"refs/heads/") {
                found.upstream = None;
            }
        }
        Ok((found, ignored))
    }

    /// Gives each line of `git status` to `read`, in the form of Git.
    fn status_of(
        &self,
        folder: &Path,
        settings: &[&str],
        ignored: &str,
        read: &mut dyn FnMut(&[u8]) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let args = [
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--ahead-behind",
            "--no-renames",
            "--untracked-files=normal",
            "--ignore-submodules=dirty",
            ignored,
        ];
        let tool = self.without_filters(folder, &[settings, &args].concat())?;
        compare::saw_everything(self.run_lines(&tool, read)?)
    }

    /// A question about the files in this folder that starts no filter.
    fn without_filters(&self, folder: &Path, args: &[&str]) -> Result<Tool, Error> {
        let Settings { filters, .. } = self.settings(folder)?;
        if filters.len() > MAX_FILTERS {
            let message = format!("the repository has more than {MAX_FILTERS} filters");
            return Err(Error::new(ErrorCode::NotPermitted, message));
        }
        // The repository can say that its files are in another folder.
        let mut tool = self.tool(folder, args).env("GIT_WORK_TREE", folder);
        // Not with `-c`: the name of a filter can hold a `=`.
        let off = [("clean", ""), ("process", ""), ("required", "false")];
        let off = filters.iter().flat_map(|name| {
            off.map(|(key, value)| {
                let around = [
                    OsStr::new("filter."),
                    name,
                    OsStr::new("."),
                    OsStr::new(key),
                ];
                (around.into_iter().collect::<OsString>(), value)
            })
        });
        let mut count = 0;
        for (key, value) in off {
            tool = tool
                .env(format!("GIT_CONFIG_KEY_{count}"), key)
                .env(format!("GIT_CONFIG_VALUE_{count}"), value);
            count += 1;
        }
        Ok(tool.env("GIT_CONFIG_COUNT", count.to_string()))
    }

    /// Gives `tell` each file that `git status` would say nothing about, and each
    /// submodule.
    pub fn quiet_files(
        &self,
        folder: &Path,
        tell: &mut dyn FnMut(Quiet, &Path) -> Result<(), Error>,
    ) -> Result<(), Error> {
        // The same folder as for the status, whatever the repository says.
        let ask = |args: &[&str]| self.tool(folder, args).env("GIT_WORK_TREE", folder);
        let tool = ask(&["ls-files", "-v", "--stage", "-z"]);
        is_whole(self.run_lines(&tool, &mut |line| quiet_file(line, tell))?)?;
        // Every file with any filter. Git LFS keeps all of a file in the repository. The
        // settings of the whole computer can name one too.
        let tool = ask(&[
            "ls-files",
            "-z",
            "--",
            ":(exclude,top,attr:!filter)",
            ":(exclude,top,attr:-filter)",
            ":(exclude,top,attr:filter=lfs)",
        ])
        .env("GIT_CONFIG_NOSYSTEM", "0");
        is_whole(self.run_lines(&tool, &mut |line| {
            tell(Quiet::Filtered, Path::new(OsStr::from_bytes(line)))
        })?)
    }

    /// The first file in the folder `below` this repository that Git keeps. `is_it` says
    /// whether a path from the repository leads to that folder. Only the disk knows: Git
    /// can have written the same name with other capitals, or its accents in another way.
    /// An error if the repository has its files in another folder.
    pub fn first_kept(
        &self,
        folder: &Path,
        below: &Path,
        is_it: impl Fn(&Path) -> bool,
    ) -> Result<Option<String>, Error> {
        self.is_at_home(folder)?;
        // What Git finds by itself is this much of the path.
        let plain = below.iter().take_while(|part| part.is_ascii());
        let mut wanted = OsString::from(":(top,icase,literal)");
        wanted.push(plain.collect::<PathBuf>());
        let tool = self.tool(folder, &["ls-files", "-z", "--cached", "--"]);
        // Also of a repository that says it has no files.
        let told = self.run(&tool.args([wanted]).env("GIT_WORK_TREE", folder))?;
        let (output, depth) = (success(told)?, below.iter().count());
        let mut seen = BTreeSet::new();
        let first = output.split(|b| *b == 0).find(|name| {
            let start = Path::new(OsStr::from_bytes(name)).iter().take(depth);
            let start: PathBuf = start.collect();
            start.iter().count() == depth && seen.insert(start.clone()) && is_it(&start)
        });
        Ok(first.map(|name| String::from_utf8_lossy(name).into_owned()))
    }

    /// An error if the files of this repository are in another folder. The names that Git
    /// keeps are then not below this one. Only Git knows which of its settings count here:
    /// a linked worktree does not follow the `core.worktree` of the repository.
    fn is_at_home(&self, folder: &Path) -> Result<(), Error> {
        let told = self.ask(folder, &["rev-parse", "--show-toplevel"])?;
        let is_here = match told.code {
            Some(0) => {
                let output = success(told)?;
                let there = output.strip_suffix(b"\n").unwrap_or(&output);
                let there = Path::new(OsStr::from_bytes(there)).canonicalize();
                there.is_ok_and(|there| folder.canonicalize().is_ok_and(|here| here == there))
            }
            // It says that it has no files, or it is broken, and then the next question
            // fails too.
            _ => {
                let told = self.ask(folder, &["config", "-z", "--get", "core.worktree"])?;
                told.code == Some(1) && told.output.is_empty() || success(told)?.is_empty()
            }
        };
        if is_here {
            return Ok(());
        }
        let message = "Git says that its files are in another folder";
        Err(Error::new(ErrorCode::NotPermitted, message))
    }

    /// When these commits were made. One that is not there is left out.
    pub fn commit_times(
        &self,
        folder: &Path,
        commits: &BTreeSet<&str>,
    ) -> Result<BTreeMap<String, Millis>, Error> {
        if commits.is_empty() {
            return Ok(BTreeMap::new());
        }
        let mut args = vec!["rev-list", "--no-walk", "--timestamp", "--ignore-missing"];
        args.extend(commits);
        args.push("--");
        let output = success(self.ask(folder, &args)?)?;
        let text = String::from_utf8_lossy(&output);
        let times = text.lines().filter_map(|line| {
            let (seconds, commit) = line.split_once(' ')?;
            let seconds: Millis = seconds.parse().ok()?;
            Some((commit.to_owned(), seconds.checked_mul(1000)?))
        });
        Ok(times.collect())
    }
}

/// `/usr/bin/git` is always there on a Mac. Without the developer tools it opens a
/// window that offers to install them, so look for the real one first.
fn find_developer_tools() -> Result<PathBuf, Error> {
    let told = Tool::new("/usr/bin/xcode-select").args(["-p"]).run()?;
    if told.code != Some(0) {
        let message = "Git is not on this computer: there are no developer tools";
        return Err(Error::new(ErrorCode::NotInstalled, message));
    }
    let folder = String::from_utf8_lossy(&told.output);
    let path = Path::new(folder.trim_end()).join("usr/bin/git");
    tool::first(&[path.as_path()])?;
    Ok(path)
}

/// Nothing is left if each line had its end.
fn is_whole(told: Told) -> Result<(), Error> {
    match success(told)?.is_empty() {
        true => Ok(()),
        false => Err(not_understood("an answer that stops halfway")),
    }
}

/// The output, or what the error of Git means.
pub(crate) fn success(told: Told) -> Result<Vec<u8>, Error> {
    if told.errors.contains("dubious ownership") {
        let message = "Git does not read it, because the folder belongs to another user";
        return Err(Error::new(ErrorCode::NotPermitted, message));
    }
    told.success()
}

/// Where Git keeps the things of one checkout, and what all of them share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitDirs {
    pub own: PathBuf,
    pub shared: PathBuf,
}

/// Looks this up without Git, so that it is also known if Git refuses the
/// repository or gives no answer. `folder` can also be a bare repository.
pub fn dirs(folder: &Path) -> Result<GitDirs, Error> {
    let dot = folder.join(".git");
    let own = match fs::metadata(&dot) {
        Ok(found) if found.is_dir() => dot,
        Ok(_) => {
            let text = pointer(&dot)?.ok_or_else(|| not_there(&dot))?;
            let path = text.strip_prefix("gitdir: ");
            folder.join(path.ok_or_else(|| not_understood("where a repository is"))?)
        }
        Err(_) if is_bare(folder) => folder.to_owned(),
        Err(e) => return Err(failed(&dot, &e)),
    };
    let shared = match pointer(&own.join("commondir"))? {
        Some(path) => own.join(path),
        None => own.clone(),
    };
    let real = |path: PathBuf| fs::canonicalize(&path).map_err(|e| failed(&path, &e));
    Ok(GitDirs {
        own: real(own)?,
        shared: real(shared)?,
    })
}

/// Whether this folder is a repository without a checkout of its own.
pub fn is_bare(folder: &Path) -> bool {
    folder.join("HEAD").is_file() && folder.join("objects").is_dir() && folder.join("refs").is_dir()
}

/// The path in a file of Git. `None` if there is no such file.
fn pointer(file: &Path) -> Result<Option<String>, Error> {
    let found = match fs::metadata(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        found => found.map_err(|e| failed(file, &e))?,
    };
    if !found.is_file() || found.len() > MAX_POINTER {
        return Err(not_understood("where a repository is"));
    }
    let text = fs::read_to_string(file).map_err(|e| failed(file, &e))?;
    Ok(Some(text.trim_end_matches(['\r', '\n']).to_owned()))
}

fn failed(path: &Path, e: &std::io::Error) -> Error {
    let (code, reason) = unreadable(e);
    Error::new(code, format!("{} {reason}", path.display()))
}

fn not_there(path: &Path) -> Error {
    failed(path, &std::io::ErrorKind::NotFound.into())
}

/// What Git is in the middle of in the checkout whose own folder this is.
pub fn operation(own: &Path) -> Option<GitOperation> {
    let is_there = |name: &str| own.join(name).exists();
    // A rebase can stop at a cherry-pick, so it comes first.
    let signs = [
        ("rebase-merge", GitOperation::Rebase),
        ("rebase-apply/applying", GitOperation::ApplyMailbox),
        ("rebase-apply", GitOperation::Rebase),
        ("MERGE_HEAD", GitOperation::Merge),
        ("CHERRY_PICK_HEAD", GitOperation::CherryPick),
        ("REVERT_HEAD", GitOperation::Revert),
        ("BISECT_LOG", GitOperation::Bisect),
    ];
    let sign = signs.into_iter().find(|(name, _)| is_there(name));
    sign.map(|(_, operation)| operation)
        .or_else(|| several(&own.join("sequencer/todo")))
}

/// Several commits to pick or revert. If somebody commits one after a conflict, only
/// the list of what is left tells that there are more.
fn several(todo: &Path) -> Option<GitOperation> {
    if !todo.exists() {
        return None;
    }
    let mut start = Vec::new();
    let read = fs::File::open(todo).and_then(|file| file.take(6).read_to_end(&mut start));
    match read.is_ok() && start == b"revert" {
        true => Some(GitOperation::Revert),
        false => Some(GitOperation::CherryPick),
    }
}

/// The folder that each linked checkout has in the repository.
fn registered(shared: &Path) -> Result<BTreeSet<OsString>, Error> {
    let folder = shared.join("worktrees");
    let entries = match fs::read_dir(&folder) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        entries => entries.map_err(|e| failed(&folder, &e))?,
    };
    let mut found = BTreeSet::new();
    for entry in entries {
        let entry = entry.map_err(|e| failed(&folder, &e))?;
        if entry.file_type().map_err(|e| failed(&folder, &e))?.is_dir() {
            found.insert(entry.file_name());
        }
    }
    Ok(found)
}

/// Whether Git keeps something for a linked checkout at this path, which is maybe not
/// there. More than one can say the same path.
pub fn is_registered(shared: &Path, path: &Path) -> Result<bool, Error> {
    // Links in the folders around it do not count, and neither does how it is written.
    let plain = |path: &Path| {
        let around = path.parent()?.canonicalize().ok()?;
        Some(around.join(path.file_name()?))
    };
    let wanted = plain(path);
    for name in registered(shared)? {
        let own = shared.join("worktrees").join(name);
        let Some(file) = pointer(&own.join("gitdir"))? else {
            continue;
        };
        // It can be a path from there.
        let file = own.join(file);
        let there = file.parent().unwrap_or(&file);
        if there == path || wanted.is_some() && plain(there) == wanted {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Git leaves out what it cannot read there, and does not say so. `before` is from
/// before it was asked: only what was there all the time has to be in the answer.
fn hidden(
    found: &Worktrees,
    before: Result<BTreeSet<OsString>, Error>,
    shared: &Path,
) -> Option<Error> {
    let known = before.and_then(|before| {
        let after = registered(shared)?;
        Ok(before.intersection(&after).cloned().collect::<Vec<_>>())
    });
    // The first one is what the repository was made with.
    let listed = found.all.len() + found.unnamed as usize - 1;
    match known {
        Err(e) => Some(Error::new(
            e.code,
            format!("Git does not say which checkouts it left out: {e}"),
        )),
        Ok(known) if known.len() > listed => {
            let folder = shared.join("worktrees");
            // Without this file nobody knows where the checkout is, or was.
            let is_half = |name: &OsString| !folder.join(name).join("gitdir").exists();
            let message = format!(
                "Git left out {} without saying so, because of what is in {}; {}",
                match known.len() - listed {
                    1 => "a checkout".into(),
                    more => format!("{more} checkouts"),
                },
                folder.display(),
                match known.iter().any(is_half) {
                    true => PRUNE,
                    false => "'git worktree repair' in such a checkout can put that right",
                }
            );
            Some(Error::new(ErrorCode::Unreadable, message))
        }
        Ok(_) => None,
    }
}

fn worktrees(output: &[u8]) -> Result<Worktrees, Error> {
    let (mut all, mut unnamed) = (Vec::new(), 0);
    let mut lines = output.split(|b| *b == 0).peekable();
    while lines.peek().is_some_and(|line| !line.is_empty()) {
        let mut tree = Worktree::default();
        let mut is_named = true;
        // Each one ends with an empty line.
        for line in lines.by_ref().take_while(|line| !line.is_empty()) {
            let space = line.iter().position(|b| *b == b' ').unwrap_or(line.len());
            let (name, value) = line.split_at(space);
            let value = value.strip_prefix(b" ").unwrap_or_default();
            let text = || String::from_utf8_lossy(value).into_owned();
            match name {
                b"worktree" => match from_utf8(value) {
                    Ok(path) => tree.path = path.into(),
                    Err(_) => is_named = false,
                },
                b"bare" => tree.is_bare = true,
                b"detached" => tree.is_detached = true,
                b"locked" => tree.is_locked = true,
                b"HEAD" => tree.head = commit(value),
                b"branch" => {
                    let name = text();
                    tree.branch = Some(name.strip_prefix("refs/heads/").unwrap_or(&name).into());
                }
                // Newer versions can say more.
                _ => {}
            }
        }
        match is_named {
            true if !tree.path.starts_with('/') => return Err(not_understood("the checkouts")),
            true => all.push(tree),
            false => unnamed += 1,
        }
    }
    match all.is_empty() && unnamed == 0 {
        true => Err(not_understood("the checkouts")),
        false => Ok(Worktrees {
            all,
            unnamed,
            hidden: None,
        }),
    }
}

/// `None` before the first commit, which Git writes in more than one way.
pub(crate) fn commit(value: &[u8]) -> Option<String> {
    let is_commit = value.iter().all(u8::is_ascii_hexdigit) && value.iter().any(|b| *b != b'0');
    is_commit.then(|| String::from_utf8_lossy(value).into_owned())
}

fn settings(output: &[u8]) -> Settings {
    let mut found = Settings::default();
    for line in output.split(|b| *b == 0) {
        let end = line.iter().position(|b| *b == b'\n').unwrap_or(line.len());
        let (key, value) = (&line[..end], line.get(end + 1..).unwrap_or_default());
        // The name in the middle can hold dots of its own.
        let first = key.iter().position(|b| *b == b'.');
        let last = key.iter().rposition(|b| *b == b'.');
        let Some((first, last)) = first.zip(last).filter(|(first, last)| first < last) else {
            continue;
        };
        let name = OsStr::from_bytes(&key[first + 1..last]);
        match &key[..first] {
            b"filter" => {
                found.filters.insert(name.into());
            }
            _ => {
                let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
                let name = text(name.as_bytes());
                found.remotes.push((name, text(value)));
            }
        }
    }
    found
}

/// The names in settings like `hook.<name>.event`. Git also starts one without a name.
fn hooks(output: &[u8]) -> BTreeSet<OsString> {
    let keys = output.split(|b| *b == 0);
    let names = keys.filter_map(|key| {
        let name = key.strip_prefix(b"hook.")?;
        // It can hold dots of its own.
        let end = name.iter().rposition(|b| *b == b'.').unwrap_or(0);
        Some(OsStr::from_bytes(&name[..end]).into())
    });
    names.collect()
}

/// Reads a line like `H 100644 <contents> 0\t<path>`. The path is below the checkout.
fn quiet_file(
    line: &[u8],
    tell: &mut dyn FnMut(Quiet, &Path) -> Result<(), Error>,
) -> Result<(), Error> {
    let wrong = || not_understood("the files of a checkout");
    let tab = line.iter().position(|b| *b == b'\t').ok_or_else(wrong)?;
    let path = Path::new(OsStr::from_bytes(&line[tab + 1..]));
    let [sign, b' ', about @ ..] = &line[..tab] else {
        return Err(wrong());
    };
    // A small letter is `--assume-unchanged`, and this one `--skip-worktree`.
    if sign.is_ascii_lowercase() || *sign == b'S' {
        tell(Quiet::Hidden, path)?;
    }
    if about.starts_with(b"160000 ") {
        tell(Quiet::Submodule, path)?;
    }
    Ok(())
}

/// The path in a line about a conflict, without the `u` at its start.
fn conflicted(rest: &[u8]) -> Option<&[u8]> {
    rest.splitn(10, |b| *b == b' ').nth(9)
}

/// Reads the answer of `git status`, one line after the other.
#[derive(Default)]
struct StatusLines {
    found: Status,
    ignored: Vec<PathBuf>,
    /// How long the names of those are together.
    length: usize,
    has_branch: bool,
    /// The next line is the name from before a rename.
    has_old_name: bool,
}

impl StatusLines {
    fn add(&mut self, line: &[u8]) -> Result<(), Error> {
        let wrong = || not_understood("the state of a checkout");
        if std::mem::take(&mut self.has_old_name) {
            return Ok(());
        }
        let found = &mut self.found;
        match line {
            [b'#', b' ', header @ ..] => self.header(&String::from_utf8_lossy(header))?,
            [kind @ (b'1' | b'2'), b' ', staged, changed, b' ', ..] => {
                found.staged += u32::from(*staged != b'.');
                found.changed += u32::from(*changed != b'.');
                self.has_old_name = *kind == b'2';
            }
            [b'u', b' ', rest @ ..] => found.conflict(conflicted(rest).ok_or_else(wrong)?),
            [b'?', b' ', ..] => found.untracked += 1,
            [b'!', b' ', path @ ..] => {
                self.length += path.len();
                if self.length > MAX_IGNORED {
                    let message = "Git ignores too many files to look at each of them";
                    return Err(Error::new(ErrorCode::MessageTooLarge, message));
                }
                self.ignored.push(OsStr::from_bytes(path).into());
            }
            _ => return Err(wrong()),
        }
        Ok(())
    }

    fn header(&mut self, header: &str) -> Result<(), Error> {
        let wrong = || not_understood("the state of a checkout");
        let found = &mut self.found;
        let (name, value) = header.split_once(' ').ok_or_else(wrong)?;
        match name {
            "branch.oid" => found.head = commit(value.as_bytes()),
            "branch.head" => {
                self.has_branch = true;
                found.branch = (value != "(detached)").then(|| value.into());
            }
            "branch.upstream" => {
                found.upstream = Some(Upstream {
                    name: value.into(),
                    ahead: None,
                    behind: None,
                });
            }
            "branch.ab" => {
                let (ahead, behind) = value.split_once(' ').ok_or_else(wrong)?;
                let number = |text: &str, sign| text.strip_prefix(sign)?.parse().ok();
                let upstream = found.upstream.as_mut().ok_or_else(wrong)?;
                upstream.ahead = Some(number(ahead, '+').ok_or_else(wrong)?);
                upstream.behind = Some(number(behind, '-').ok_or_else(wrong)?);
            }
            _ => {}
        }
        Ok(())
    }

    /// An empty answer is not a clean checkout.
    fn end(self) -> Result<(Status, Vec<PathBuf>), Error> {
        match self.has_branch && !self.has_old_name {
            true => Ok((self.found, self.ignored)),
            false => Err(not_understood("the state of a checkout")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<u8> {
        text.replace('\n', "\0").into_bytes()
    }

    fn status(text: &str) -> Result<(Status, Vec<PathBuf>), Error> {
        let mut reading = StatusLines::default();
        text.lines()
            .try_for_each(|line| reading.add(line.as_bytes()))?;
        reading.end()
    }

    fn quiet_files(lines: &[&[u8]]) -> Result<Vec<(Quiet, PathBuf)>, Error> {
        let mut found = Vec::new();
        for line in lines {
            quiet_file(line, &mut |kind, path| {
                found.push((kind, path.to_owned()));
                Ok(())
            })?;
        }
        Ok(found)
    }

    #[test]
    fn the_checkouts_of_a_repository_are_read() {
        let commit = "ab".repeat(20);
        let text = format!(
            "worktree /home/example/my shop\nHEAD {commit}\nbranch refs/heads/a/b\n\n\
             worktree /tmp/x\nHEAD {commit}\ndetached\nlocked on a disk\nprunable gone\nnew x\n\n\
             worktree /tmp/new\nHEAD {}\nbranch refs/heads/main\nlocked\n\n",
            "0".repeat(40)
        );
        let told = worktrees(&lines(&text)).unwrap();
        let found = told.all;
        assert_eq!((found.len(), told.unnamed), (3, 0));
        assert_eq!(found[0].path, "/home/example/my shop");
        assert_eq!(found[0].branch.as_deref(), Some("a/b"));
        assert_eq!(found[0].head.as_deref(), Some(&*commit));
        assert!(!found[0].is_locked && !found[0].is_detached);
        assert!(found[1].is_locked && found[1].is_detached && found[1].branch.is_none());
        assert!(found[2].is_locked && found[2].head.is_none());

        let bare = worktrees(b"worktree /srv/shop.git\0bare\0\0").unwrap().all;
        assert!(bare[0].is_bare);
        let odd = worktrees(b"worktree /a/\xff\0HEAD 1\0\0worktree /b\0\0").unwrap();
        assert_eq!((odd.all.len(), odd.unnamed), (1, 1));
        for wrong in [&b""[..], b"worktree a\0\0", b"hello\0\0"] {
            assert_eq!(
                worktrees(wrong).unwrap_err().code,
                ErrorCode::InvalidMessage
            );
        }
    }

    #[test]
    fn a_state_has_a_number_for_each_kind_of_change() {
        let text = "# branch.oid 12ab\n# branch.head main\n# branch.upstream origin/main\n\
            # branch.ab +2 -13\n# stash 4\n1 .M N... 1 1 1 a a a b\n1 M. N... 1 1 1 a a a b\n\
            1 MM N... 1 1 1 a a a ? odd\n2 R. N... 1 1 1 a a R100 new\nu old\n\
            u UU N... 1 1 1 1 a a a c\n? d/\n? 1 x\n! e\n";
        let (found, ignored) = status(text).unwrap();
        assert_eq!(ignored, [Path::new("e")]);
        assert_eq!(
            (
                found.changed,
                found.staged,
                found.untracked,
                found.conflicted
            ),
            (2, 3, 2, 1)
        );
        assert_eq!(found.conflicted_files, ["c"]);
        let upstream = found.upstream.unwrap();
        assert_eq!((upstream.ahead, upstream.behind), (Some(2), Some(13)));
        assert_eq!(found.head.as_deref(), Some("12ab"));
    }

    #[test]
    fn every_conflict_counts_also_without_a_name_to_show() {
        let read = |names: &[&[u8]]| {
            let mut reading = StatusLines::default();
            reading.add(b"# branch.head main").unwrap();
            for name in names {
                let line = [b"u UU N... 1 1 1 1 a a a ", *name].concat();
                reading.add(&line).unwrap();
            }
            reading.end().unwrap().0
        };
        let odd = read(&[
            b"a b\n\x1b",
            b"c\xff",
            b"../d",
            b".git/e",
            "f/\u{e9}".as_bytes(),
        ]);
        assert_eq!((odd.conflicted, odd.conflicted_unnamed), (5, 3));
        assert_eq!(odd.conflicted_files, ["a b\n\u{1b}", "f/\u{e9}"]);

        let many = read(&[&b"x"[..]; MAX_CONFLICTED + 12]);
        assert_eq!(many.conflicted as usize, MAX_CONFLICTED + 12);
        assert_eq!(many.conflicted_files.len(), MAX_CONFLICTED);
        // One that is too long does not take the place of the others.
        let long = read(&[b"a", &[b'x'; MAX_CONFLICTED_BYTES], b"b"]);
        assert_eq!((long.conflicted, long.conflicted_unnamed), (3, 0));
        assert_eq!(long.conflicted_files, ["a", "b"]);
        assert!(status("# branch.head main\nu UU N... 1 c\n").is_err());
    }

    #[test]
    fn what_git_does_not_say_stays_unknown() {
        let read = |text: &str| status(text).unwrap().0;
        let none = read("# branch.oid 12ab\n# branch.head main\n");
        assert_eq!(none.upstream, None);
        let gone = read("# branch.oid 12ab\n# branch.head main\n# branch.upstream origin/x\n");
        let gone = gone.upstream.unwrap();
        assert_eq!((gone.ahead, gone.behind), (None, None));
        let detached = read("# branch.oid 12ab\n# branch.head (detached)\n");
        assert_eq!(detached.branch, None);
        let new = read("# branch.oid (initial)\n# branch.head main\n");
        assert_eq!((new.head, new.branch.as_deref()), (None, Some("main")));
        // An empty answer is not a clean checkout.
        for wrong in ["", "x\n", "# branch.head a\n# branch.ab +1 -1\n"] {
            assert!(status(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn files_that_git_does_not_look_at_are_known() {
        let text: [&[u8]; 6] = [
            b"H 100644 1a 0\ta",
            b"S 100644 1a 0\tb\tc",
            b"h 100644 1a 0\td\xff",
            b"s 100644 1a 0\te",
            b"M 100644 1a 2\tf",
            b"H 160000 1a 0\tg",
        ];
        let expected = [
            (Quiet::Hidden, &b"b\tc"[..]),
            (Quiet::Hidden, b"d\xff"),
            (Quiet::Hidden, b"e"),
            (Quiet::Submodule, b"g"),
        ];
        let expected = expected.map(|(kind, path)| (kind, OsStr::from_bytes(path).into()));
        assert_eq!(quiet_files(&text).unwrap(), expected);
        assert!(quiet_files(&[b"a"]).is_err() && quiet_files(&[b""]).is_err());
    }

    #[test]
    fn no_hook_of_the_settings_starts_when_git_writes_an_index() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().canonicalize().unwrap();
        let git = Git::find(Arc::default()).unwrap();
        success(git.ask(&folder, &["init", "--quiet"]).unwrap()).unwrap();
        let ran = folder.join("ran");
        let names = [
            &b" \"a=b.c\""[..],
            b" \"\"",
            b"",
            b" \"Upper case\"",
            b" \"\xff\"",
        ];
        let mut settings = Vec::new();
        for name in names {
            let quoted = ran.display();
            settings.extend([b"[hook", name, b"]\n"].concat());
            settings.extend(format!("command = \"touch '{quoted}'; :\"\n").bytes());
            // Also if the repository says that it has to run.
            settings.extend(b"event = post-index-change\nenabled = true\n");
        }
        let file = folder.join(".git/config");
        fs::write(&file, [fs::read(&file).unwrap(), settings].concat()).unwrap();

        let args = ["read-tree", "--empty"];
        success(
            git.run(&git.without_hooks(&folder, &args).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert!(!ran.exists());
        // An older Git does not know these hooks. Any other one shows that they work.
        let told = success(git.ask(&folder, &["version"]).unwrap()).unwrap();
        let version = String::from_utf8(told).unwrap();
        let mut parts = version.split([' ', '.']).skip(2);
        let mut number = || parts.next().unwrap().parse::<u32>().unwrap();
        let knows_them = (number(), number()) >= (2, 54);
        success(git.ask(&folder, &args).unwrap()).unwrap();
        assert_eq!(ran.exists(), knows_them, "{version}");

        let more = (0..=MAX_HOOKS).map(|at| format!("[hook \"{at}\"]\nevent = update\n"));
        fs::write(&file, more.collect::<String>()).unwrap();
        let error = git.without_hooks(&folder, &args).err().unwrap();
        assert_eq!(error.code, ErrorCode::NotPermitted);
    }

    #[test]
    fn origin_is_the_remote_and_every_filter_is_known() {
        let found = settings(
            b"remote.a.b.url\nhttps://x\0remote.origin.url\nwork:shop\0\
              filter.lfs.clean\ngit-lfs clean\0filter.a=b.process\nx\0filter.empty.clean\0\
              filter.\xff.clean\nx\0filter.clean\nx\0",
        );
        assert_eq!(found.remote(), Some("work:shop"));
        let names = |set: &BTreeSet<OsString>| {
            let names = set.iter().map(|name| name.as_bytes().to_owned());
            names.collect::<Vec<_>>()
        };
        let filters = [&b"a=b"[..], b"empty", b"lfs", b"\xff"];
        assert_eq!(names(&found.filters), filters);
        assert_eq!(settings(b"").remote(), None);
        assert_eq!(settings(b"remote.b.url\nx:y\0").remote(), Some("x:y"));
    }
}
