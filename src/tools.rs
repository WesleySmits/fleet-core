//! Tools for development: what Homebrew has of them, and which program a person gets
//! who types their name. `docs/tools.md` says what each value means. It never starts one
//! of them, and Homebrew is only asked for what it knows already.

use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::contract::Message;
use crate::error::{Error, ErrorCode, quoted};
use crate::look::{Here, Progress};
use crate::model::{
    CommandName, DevTool, Formula, Millis, Problems, Source, SourceState, ToolName, UPDATE_MS,
    check_tools,
};
use crate::tool::{self, Tool};

mod change;

/// The answer to `fleet tools`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    /// The clock of the computer that this is about, like all times in it.
    pub now_ms: Millis,
    pub homebrew: Source<Homebrew>,
    /// In the order of the question.
    pub tools: Source<Vec<ToolState>>,
}

impl Message for Tools {
    const SCHEMA: &'static str = "fleet.tools";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Homebrew {
    /// Its folder, such as `/opt/homebrew`.
    pub prefix: String,
    /// When it last asked which versions there are. It knows nothing newer.
    pub updated_at_ms: Millis,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolState {
    pub name: ToolName,
    pub formula: Formula,
    pub command: CommandName,
    pub state: State,
    /// What Homebrew installed. `None` if it did not, or if nobody knows. In the second
    /// case there is no `newest` either.
    pub installed: Option<Installed>,
    /// The newest version that Homebrew knows.
    pub newest: Option<String>,
    /// What starts when a person types the command.
    pub found: Option<Program>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// Homebrew has the newest version that it knows.
    Right,
    Outdated,
    /// Homebrew does not have it, and there is no such command.
    Missing,
    /// There is such a command, and it is not the one of this formula. Homebrew can have
    /// the formula next to it.
    Elsewhere,
    /// Something could not be read. The problems say what.
    Unknown,
}

/// The same word as in JSON.
impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.serialize(f)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    pub version: String,
    pub is_outdated: bool,
    /// The owner told Homebrew to leave it at this version.
    pub is_pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    /// It can hold any character, like the next one.
    pub path: String,
    /// Where it is after all links.
    pub real_path: String,
    pub manager: Manager,
}

/// Who put a program there, as far as its real path tells it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Manager {
    Homebrew { formula: String },
    Corepack,
    Rustup,
    Pipx,
    Mise,
    Volta,
    Nvm,
    System,
    App { name: String },
    Unknown,
}

/// After this Homebrew itself does not trust what it knows without asking.
const OLD_MS: Millis = 7 * 24 * 60 * 60 * 1000;

/// Whether there can well be newer versions than in a list of this moment.
pub fn is_old(now: Millis, listed_at: Millis) -> bool {
    now.saturating_sub(listed_at) > OLD_MS
}

impl Tools {
    pub fn has_failed(&self) -> bool {
        self.homebrew.has_failed() || self.tools.has_failed()
    }

    /// See [`is_old`].
    pub fn is_old(&self) -> bool {
        let homebrew = self.homebrew.data();
        homebrew.is_some_and(|one| is_old(self.now_ms, one.updated_at_ms))
    }
}

/// Where Homebrew can be. Only a test names other places.
#[derive(Clone, Debug)]
pub struct Brew {
    pub prefixes: Vec<PathBuf>,
    /// How long it gets for one tool.
    pub limit: Duration,
}

impl Default for Brew {
    fn default() -> Self {
        Self {
            prefixes: ["/opt/homebrew", "/usr/local"].map(PathBuf::from).into(),
            limit: Duration::from_millis(UPDATE_MS),
        }
    }
}

/// How long all questions to Homebrew together can take.
const LIMIT: Duration = Duration::from_secs(20);

/// It may not get anything new by itself, tell anybody about it, ask, or clean up. And a
/// name is never a file. Without the check of dependents it does not update what uses a
/// formula. It does not say what that needs then, and can even build something.
const QUIET: [&str; 8] = [
    "HOMEBREW_NO_AUTO_UPDATE",
    "HOMEBREW_NO_ANALYTICS",
    "HOMEBREW_NO_ASK",
    "HOMEBREW_NO_AUTOREMOVE",
    "HOMEBREW_NO_ENV_HINTS",
    "HOMEBREW_NO_INSTALL_CLEANUP",
    "HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK",
    "HOMEBREW_FORBID_PACKAGES_FROM_PATHS",
];

fn quiet(brew: &Path) -> Tool {
    let tool = Tool::new(brew);
    QUIET.iter().fold(tool, |tool, name| tool.env(*name, "1"))
}

type Tell<'a> = &'a mut dyn FnMut(Progress) -> Result<(), Error>;

pub fn read(
    brew: &Brew,
    tools: &[DevTool],
    here: &Here<'_>,
    tell: Tell<'_>,
) -> Result<Tools, Error> {
    check_tools(tools)?;
    let at = (here.clock)();
    let mut problems = Problems::default();
    // `tell` failing means that nobody waits for the answer, so that is no problem of
    // Homebrew.
    let mut gone = None;
    let mut go_on = || tell(Progress::default()).inspect_err(|e| gone = Some(e.clone()));
    let known = brew.known(tools, here.home, &mut problems, &mut go_on);
    if let Some(gone) = gone {
        return Err(gone);
    }
    let (homebrew, known) = match known {
        Ok((homebrew, known)) => (Source::new(at, homebrew, Problems::default()), known),
        Err(e) => (Source::without(at, e), Vec::new()),
    };
    let states = tools.iter().map(|tool| {
        let known = known.iter().find(|one| one.name == tool.formula.as_str());
        let found = problems.keep(brew.find(&tool.command, here.home));
        let state = brew.judge(tool, known, found.as_ref(), homebrew.state());
        ToolState {
            name: tool.name.clone(),
            formula: tool.formula.clone(),
            command: tool.command.clone(),
            state,
            installed: known.and_then(Known::installed),
            newest: known.and_then(Known::newest),
            found: found.flatten(),
        }
    });
    let states = states.collect();
    Ok(Tools {
        now_ms: (here.clock)(),
        homebrew,
        tools: Source::new(at, states, problems),
    })
}

impl Brew {
    /// The program, and the folder of all that it installs.
    fn place(&self) -> Result<(PathBuf, PathBuf), Error> {
        let places: Vec<_> = self.prefixes.iter().map(|p| p.join("bin/brew")).collect();
        let brew = tool::first(&places)?;
        let prefix = brew.ancestors().nth(2).unwrap_or(brew);
        Ok((brew.into(), prefix.into()))
    }

    /// Homebrew itself, and what it knows about each formula. About one that it cannot
    /// tell anything about there is a problem.
    fn known(
        &self,
        tools: &[DevTool],
        home: Option<&Path>,
        problems: &mut Problems,
        go_on: &mut dyn FnMut() -> Result<(), Error>,
    ) -> Result<(Homebrew, Vec<Known>), Error> {
        let (brew, prefix) = self.place()?;
        let homebrew = Homebrew {
            prefix: prefix.display().to_string(),
            updated_at_ms: updated_at(home)?,
        };
        let mut names: Vec<_> = tools.iter().map(|tool| tool.formula.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        let known = ask(&brew, &names, problems, go_on)?;
        Ok((homebrew, known))
    }

    /// What a shell takes for this command, if it looks in the folders of `docs/tools.md`.
    fn find(&self, command: &CommandName, home: Option<&Path>) -> Result<Option<Program>, Error> {
        let own = [".local/bin", ".cargo/bin", ".bun/bin"];
        let own = own.iter().filter_map(|folder| Some(home?.join(folder)));
        let managers = [
            ".volta/bin",
            ".local/share/mise/shims",
            ".asdf/shims",
            ".pyenv/shims",
        ];
        let managers = managers.iter().filter_map(|below| Some(home?.join(below)));
        let nvm = home.map(nvm).transpose()?.unwrap_or_default();
        let brewed = self.prefixes.iter().map(|prefix| prefix.join("bin"));
        let system = ["/usr/bin", "/bin"].map(PathBuf::from);
        for folder in own.chain(brewed).chain(system).chain(managers).chain(nvm) {
            let path = folder.join(command.as_str());
            let there = path.metadata();
            let real = there.and_then(|there| Ok((there, path.canonicalize()?)));
            match real {
                // A shell passes over anything that it cannot start.
                Ok((there, _)) if !there.is_file() || there.permissions().mode() & 0o111 == 0 => {}
                Ok((_, real)) => {
                    return Ok(Some(Program {
                        path: path.display().to_string(),
                        real_path: real.display().to_string(),
                        manager: self.manager(&real),
                    }));
                }
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
                Err(e) => {
                    let message =
                        format!("cannot look at {}: {e}", quoted(&path.to_string_lossy()));
                    return Err(Error::new(ErrorCode::Unreadable, message));
                }
            }
        }
        Ok(None)
    }

    fn manager(&self, real: &Path) -> Manager {
        let text = real.to_string_lossy();
        // It comes with the formula of Node, but it is what decides about the version.
        if text.contains("/node_modules/corepack/") {
            return Manager::Corepack;
        }
        if let Some(formula) = self.formula(real) {
            return Manager::Homebrew { formula };
        }
        let is_rustup = real.file_name().is_some_and(|name| name == "rustup");
        for (is_it, manager) in [
            (is_rustup || text.contains("/.rustup/"), Manager::Rustup),
            (text.contains("/pipx/venvs/"), Manager::Pipx),
            (text.contains("/mise/installs/"), Manager::Mise),
            (text.contains("/.volta/"), Manager::Volta),
            (text.contains("/.nvm/"), Manager::Nvm),
        ] {
            if is_it {
                return manager;
            }
        }
        let app = text.split_once("/Applications/");
        if let Some((name, _)) = app.and_then(|(_, rest)| rest.split_once(".app/")) {
            return Manager::App { name: name.into() };
        }
        let system = ["/usr", "/bin", "/sbin", "/System", "/Library/Developer"];
        let is_system = system.iter().any(|folder| real.starts_with(folder));
        match is_system && !real.starts_with("/usr/local") {
            true => Manager::System,
            false => Manager::Unknown,
        }
    }

    /// The formula that this file belongs to.
    fn formula(&self, real: &Path) -> Option<String> {
        self.prefixes.iter().find_map(|prefix| {
            let cellar = prefix.canonicalize().ok()?.join("Cellar");
            let formula = real.strip_prefix(cellar).ok()?.components().next()?;
            Some(formula.as_os_str().to_string_lossy().into_owned())
        })
    }

    fn is_of(&self, program: &Program, formula: &Formula) -> bool {
        self.formula(Path::new(&program.real_path)).as_deref() == Some(formula.as_str())
    }

    /// `found` is `None` if nobody could look.
    fn judge(
        &self,
        tool: &DevTool,
        known: Option<&Known>,
        found: Option<&Option<Program>>,
        homebrew: SourceState,
    ) -> State {
        let Some(found) = found else {
            return State::Unknown;
        };
        if found
            .as_ref()
            .is_some_and(|program| !self.is_of(program, &tool.formula))
        {
            return State::Elsewhere;
        }
        match known {
            Some(known) if known.installed.is_empty() => State::Missing,
            Some(known) if known.outdated => State::Outdated,
            Some(_) => State::Right,
            None if homebrew == SourceState::Absent && found.is_none() => State::Missing,
            None => State::Unknown,
        }
    }
}

/// The folder of each version of Node that nvm has, the last name first.
fn nvm(home: &Path) -> Result<Vec<PathBuf>, Error> {
    let folder = home.join(".nvm/versions/node");
    let versions = match fs::read_dir(&folder) {
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Vec::new());
        }
        versions => versions.and_then(Iterator::collect::<Result<Vec<_>, _>>),
    };
    let versions = versions.map_err(|e| {
        let message = format!("cannot look at {}: {e}", quoted(&folder.to_string_lossy()));
        Error::new(ErrorCode::Unreadable, message)
    })?;
    let mut bins: Vec<_> = versions.iter().map(|one| one.path().join("bin")).collect();
    bins.sort_unstable_by(|a, b| b.cmp(a));
    Ok(bins)
}

/// When Homebrew got its list of versions. Without one it would get it now, which is no
/// looking.
fn updated_at(home: Option<&Path>) -> Result<Millis, Error> {
    let unreadable = |message: String| Error::new(ErrorCode::Unreadable, message);
    let home = home.ok_or_else(|| unreadable("HOME is not set".into()))?;
    let folder = home.join("Library/Caches/Homebrew/api/internal");
    let files = match fs::read_dir(&folder) {
        Ok(files) => files.collect(),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    };
    let files = files.map_err(|e| unreadable(format!("cannot read {}: {e}", folder.display())))?;
    let lists = files.iter().filter(|file| {
        let name = file.file_name();
        let name = name.to_string_lossy();
        name.starts_with("packages.") && name.ends_with(".jws.json")
    });
    let times = lists.filter_map(|file| {
        let time = file.metadata().and_then(|there| there.modified()).ok()?;
        time.duration_since(UNIX_EPOCH).ok()
    });
    let newest = times.max().ok_or_else(|| {
        let message = "Homebrew has no list of versions yet. 'brew update' gets it, and Fleet \
                       needs Homebrew 7 or newer";
        unreadable(message.into())
    })?;
    Ok(newest.as_millis().try_into().unwrap_or(Millis::MAX))
}

/// One name that Homebrew cannot use costs the answer about all of them. So after an
/// error each half is asked again.
fn ask(
    brew: &Path,
    names: &[&str],
    problems: &mut Problems,
    go_on: &mut dyn FnMut() -> Result<(), Error>,
) -> Result<Vec<Known>, Error> {
    let start = Instant::now();
    let (mut known, mut last) = (Vec::new(), None);
    let mut open = vec![names];
    while let Some(names) = open.pop() {
        if names.is_empty() {
            continue;
        }
        let left = LIMIT.saturating_sub(start.elapsed());
        if left.is_zero() {
            let message = "Homebrew took all the time that there is, so it was not asked about \
                           every tool";
            problems.add(Error::new(ErrorCode::TimedOut, message));
            break;
        }
        let told = quiet(brew)
            .args(["info", "--json=v2", "--formula"])
            .args(names)
            .limit(left)
            .run_while(go_on)?;
        match told.success() {
            Ok(answer) => known.extend(parse(&answer, names, problems)?),
            Err(_) if names.len() > 1 => {
                let (first, second) = names.split_at(names.len() / 2);
                open.extend([second, first]);
            }
            Err(e) => {
                let message = format!("nothing is known about {}: {e}", names[0]);
                last = Some(Error::new(e.code, &message));
                problems.add(Error::new(e.code, message));
            }
        }
    }
    match last {
        // It is not about one of the names then.
        Some(e) if known.is_empty() && names.len() > 1 => Err(e),
        _ => Ok(known),
    }
}

#[derive(Deserialize)]
struct Answer {
    formulae: Vec<Known>,
}

/// What Fleet uses of all that Homebrew tells about a formula.
#[derive(Deserialize)]
struct Known {
    name: String,
    /// Other names for it. They can go to another formula later.
    aliases: Vec<String>,
    oldnames: Vec<String>,
    tap: Option<String>,
    versions: Versions,
    revision: u64,
    installed: Vec<Keg>,
    linked_keg: Option<String>,
    outdated: bool,
    pinned: bool,
}

#[derive(Deserialize)]
struct Versions {
    stable: Option<String>,
}

#[derive(Deserialize)]
struct Keg {
    version: String,
}

impl Known {
    fn newest(&self) -> Option<String> {
        let stable = self.versions.stable.as_ref()?;
        Some(match self.revision {
            0 => stable.clone(),
            revision => format!("{stable}_{revision}"),
        })
    }

    fn installed(&self) -> Option<Installed> {
        let last = self.installed.last()?.version.clone();
        Some(Installed {
            version: self.linked_keg.clone().unwrap_or(last),
            is_outdated: self.outdated,
            is_pinned: self.pinned,
        })
    }
}

fn parse(answer: &[u8], names: &[&str], problems: &mut Problems) -> Result<Vec<Known>, Error> {
    let answer: Answer = serde_json::from_slice(answer).map_err(|e| {
        let message = format!("Fleet does not understand what Homebrew says: {e}");
        Error::new(ErrorCode::Internal, message)
    })?;
    let mut known = answer.formulae;
    for name in names {
        let is_other = |one: &Known| one.aliases.iter().chain(&one.oldnames).any(|n| n == name);
        let message = match known.iter().find(|one| one.name == *name) {
            Some(one) if one.tap.as_deref() == Some("homebrew/core") => continue,
            Some(_) => format!("{name} is not a formula of Homebrew itself"),
            None => match known.iter().find(|one| is_other(one)) {
                Some(one) => format!(
                    "{name} is another name of the formula {0}. Write formula = {0:?}",
                    one.name
                ),
                None => format!("Homebrew says nothing about {name}"),
            },
        };
        problems.add(Error::new(ErrorCode::InvalidValue, message));
    }
    known.retain(|one| one.tap.as_deref() == Some("homebrew/core"));
    Ok(known)
}
