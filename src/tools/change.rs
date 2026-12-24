//! Lets Homebrew install and update tools. It cannot put an old version back, and it
//! changes more than what it is asked for. So it is asked first what it would do, each
//! line of that has to be understood, and nothing that a database or a service needs is
//! touched. `docs/tools.md` says what a user can rely on.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use super::{Brew, State, ToolState, quiet, read};
use crate::error::{Error, ErrorCode, quoted};
use crate::hands::outdated;
use crate::look::{Here, Progress};
use crate::model::{DevTool, Formula, FormulaChange, Millis, Refused, Task, UPDATE_MS, UpdateTask};
use crate::operate::{After, Ask, Found, Ready, Tell};
use crate::tool::Tool;

/// Next to what is forbidden for looking. Without the first one Homebrew also updates what
/// uses the formula. It does not say what that needs then, and can even build something.
const ONLY_THIS: [&str; 3] = [
    "HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK",
    "HOMEBREW_NO_AUTOREMOVE",
    "HOMEBREW_NO_ASK",
];

/// What begins like this holds data, also if it does not run now.
const DATABASES: [&str; 14] = [
    "cassandra",
    "couchdb",
    "elasticsearch",
    "influxdb",
    "mariadb",
    "memcached",
    "mongodb",
    "mysql",
    "neo4j",
    "opensearch",
    "percona-server",
    "postgresql",
    "redis",
    "valkey",
];

/// To ask what would change. It gets a small file about each formula from the network.
const PLAN: Duration = Duration::from_secs(120);

/// The version in use of each formula that is installed.
type Versions = BTreeMap<String, Option<String>>;

/// Says that somebody still waits.
type Beat<'a> = &'a mut dyn FnMut() -> Result<(), Error>;

/// A formula that is installed, as its own folders tell it.
struct Keg {
    name: String,
    version: Option<String>,
    /// `None` if it does not say so.
    uses: Option<BTreeSet<String>>,
    /// Why it has to stay as it is, with all that it uses.
    held: Option<&'static str>,
}

/// The Homebrew of this computer, with what it has now.
struct Around {
    brew: PathBuf,
    kegs: Vec<Keg>,
}

impl Brew {
    pub(crate) fn find_updates(
        &self,
        here: &Here<'_>,
        tools: &[DevTool],
        is_all: bool,
        tell: &mut Ask<'_>,
    ) -> Result<Found, Error> {
        let all = read(self, tools, here, tell)?;
        let (Some(homebrew), Some(states)) = (all.homebrew.data(), all.tools.data()) else {
            let problem = all.homebrew.problems().first();
            let unknown = || Error::new(ErrorCode::Unreadable, "nothing is known about Homebrew");
            return Err(problem.map_or_else(unknown, |problem| problem.error.clone()));
        };
        let mut go_on = || tell(Progress::default());
        let around = self.around(&mut go_on)?;
        let mut found = Found::default();
        let mut planned = BTreeSet::new();
        for tool in states.iter().filter(|tool| needs_it(tool, is_all)) {
            let task = can_change(tool).and_then(|()| {
                let is_new = tool.installed.is_none();
                around.plan(&tool.formula, is_new, homebrew.updated_at_ms, &mut go_on)
            });
            // That nobody waits any more is no reason to refuse a tool.
            go_on()?;
            match task {
                Ok(task) if planned.insert(&tool.formula) => {
                    found.steps.push(Task::UpdateTool(task));
                }
                // Two tools of one formula.
                Ok(_) => {}
                Err(error) => found.refused.push(Refused {
                    what: tool.name.to_string(),
                    error,
                }),
            }
        }
        Ok(found)
    }

    /// A step before this one can have done a part of it, if both need the same. All that
    /// is left has to be exactly what was approved.
    pub(crate) fn check_update(
        &self,
        planned: &UpdateTask,
        tell: &mut Tell<'_>,
    ) -> Result<Ready, Error> {
        let mut go_on = || {
            tell(Progress::default());
            Ok(())
        };
        let around = self.around(&mut go_on)?;
        let own = planned.own()?;
        if around.has(own) {
            return Ok(Ready::Already);
        }
        let left = planned.changes.iter().filter(|change| !around.has(change));
        let now = around.ask(&planned.formula, own.from.is_none(), &mut go_on)?;
        if now.iter().collect::<BTreeSet<_>>() != left.collect() {
            return Err(outdated(
                "Homebrew would change something else now than what was planned; ask again",
            ));
        }
        around.guard(&now).map(|()| Ready::Yes)
    }

    /// Gives what is not as it was planned, if there is any.
    pub(crate) fn update(
        &self,
        planned: &UpdateTask,
        beat: &mut dyn FnMut(),
    ) -> Result<Option<String>, Error> {
        let (brew, prefix) = self.place()?;
        let before = versions(&prefix)?;
        let told = only_this(&brew)
            .args(args(&planned.formula, planned.own()?.from.is_none()))
            .limit(Duration::from_millis(UPDATE_MS))
            .most(64 * 1024 * 1024)
            .run_while(&mut || {
                beat();
                Ok(())
            });
        let after = versions(&prefix).ok();
        let remark = after.and_then(|after| remark(planned, &before, &after));
        let ended = told.and_then(|told| match told.code {
            // Something that it started can still go on.
            None => Err(Error::new(ErrorCode::Interrupted, "Homebrew was killed")),
            Some(_) => told.success().map(drop),
        });
        match (ended, remark) {
            (Ok(()), remark) => Ok(remark),
            // The journal cuts off the end, and Homebrew can say a lot.
            (Err(e), Some(remark)) => Err(Error::new(e.code, format!("{remark}. {e}"))),
            (Err(e), None) => Err(e),
        }
    }

    /// Only the folders of Homebrew count, and not what it said.
    pub(crate) fn is_updated(&self, planned: &UpdateTask) -> Result<After, Error> {
        let (_, prefix) = self.place()?;
        let mut arrived = Vec::new();
        for change in &planned.changes {
            let version = version(&prefix, change.formula.as_str())?;
            if version.as_deref() == Some(change.to.as_str()) {
                arrived.push(change);
            }
        }
        let is_done = arrived.contains(&planned.own()?);
        let names = arrived.iter().map(|c| format!("{} {}", c.formula, c.to));
        let part = format!("There now: {}", names.collect::<Vec<_>>().join(", "));
        Ok(After {
            is_done,
            part: (!is_done && !arrived.is_empty()).then_some(part),
            ..After::default()
        })
    }

    fn around(&self, go_on: Beat<'_>) -> Result<Around, Error> {
        let (brew, prefix) = self.place()?;
        let services = quiet(&brew)
            .args(["services", "list", "--json"])
            .limit(Duration::from_secs(30))
            .run_while(go_on)?;
        let services: Vec<Service> = serde_json::from_slice(&services.success()?)
            .map_err(|e| unclear(&format!("about its services: {e}")))?;
        // Without arguments, because those can hold secrets.
        let running = Tool::new("/bin/ps").args(["-axo", "comm="]).run()?;
        let running = running.success()?;
        let running = String::from_utf8_lossy(&running);
        let mut kegs = Vec::new();
        for (name, version) in versions(&prefix)? {
            kegs.push(Keg {
                uses: uses(&prefix.join("Cellar").join(&name)),
                held: held(&prefix, &name, &services, &running)?,
                version,
                name,
            });
        }
        Ok(Around { brew, kegs })
    }
}

/// Whether somebody asked for something that is still to be done.
fn needs_it(tool: &ToolState, is_all: bool) -> bool {
    match tool.state {
        State::Right => false,
        State::Elsewhere => !is_all,
        State::Outdated | State::Missing | State::Unknown => true,
    }
}

fn can_change(tool: &ToolState) -> Result<(), Error> {
    let refuse = |code, message: String| Err(Error::new(code, message));
    if tool.state == State::Elsewhere {
        let path = tool.found.as_ref().map(|found| quoted(&found.path));
        let message = format!(
            "{} is {}, which is not of the formula {}. Fleet does not take it over",
            tool.command,
            path.unwrap_or_else(|| "another program".into()),
            tool.formula
        );
        return refuse(ErrorCode::NotPermitted, message);
    }
    if tool.state == State::Unknown {
        let message = "too little is known about it; 'fleet tools' says why";
        return refuse(ErrorCode::Unreadable, message.into());
    }
    if tool.installed.as_ref().is_some_and(|one| one.is_pinned) {
        let message = format!(
            "somebody told Homebrew to leave it at this version. 'brew unpin {}' ends that",
            tool.formula
        );
        return refuse(ErrorCode::NotPermitted, message);
    }
    Ok(())
}

impl Around {
    fn plan(
        &self,
        formula: &Formula,
        is_new: bool,
        listed_at_ms: Millis,
        go_on: Beat<'_>,
    ) -> Result<UpdateTask, Error> {
        let changes = self.ask(formula, is_new, go_on)?;
        self.guard(&changes)?;
        let stays = |keg: &&Keg| {
            let is_changed = changes.iter().any(|c| c.formula.as_str() == keg.name);
            !is_changed && keg.replaced(&changes).is_some()
        };
        let stay = self.kegs.iter().filter(stays);
        Ok(UpdateTask {
            formula: formula.clone(),
            stay: stay.map(|keg| keg.name.clone()).collect(),
            changes,
            listed_at_ms,
        })
    }

    /// What Homebrew would do for this formula, in its own words. Nothing else knows which
    /// of the formulae that it needs are new enough.
    fn ask(
        &self,
        formula: &Formula,
        is_new: bool,
        go_on: Beat<'_>,
    ) -> Result<Vec<FormulaChange>, Error> {
        let told = only_this(&self.brew)
            .args(args(formula, is_new))
            .args(["--dry-run"])
            .limit(PLAN)
            .run_while(go_on)?;
        let changes = parse(&String::from_utf8_lossy(&told.success()?))?;
        let own = changes.iter().find(|change| change.formula == *formula);
        match own.is_some_and(|own| own.from.is_none() == is_new) {
            true => Ok(changes),
            false => Err(unclear(&format!("about {formula}"))),
        }
    }

    /// Nothing that holds data or runs may change, and nothing that it uses either.
    fn guard(&self, changes: &[FormulaChange]) -> Result<(), Error> {
        let refuse = |message: String| Err(Error::new(ErrorCode::NotPermitted, message));
        if let Some(new) = changes.iter().find(|c| is_database(c.formula.as_str())) {
            return refuse(format!(
                "{} would change, and it is a database",
                new.formula
            ));
        }
        for keg in &self.kegs {
            let Some(why) = keg.held else {
                continue;
            };
            if changes.iter().any(|c| c.formula.as_str() == keg.name) {
                return refuse(format!("{} would change, and it {why}", keg.name));
            }
            if let Some(used) = keg.replaced(changes) {
                let name = &keg.name;
                return refuse(format!(
                    "{used} would change, and {name} can need it, which {why}"
                ));
            }
        }
        Ok(())
    }

    fn has(&self, change: &FormulaChange) -> bool {
        let mut kegs = self.kegs.iter();
        let keg = kegs.find(|keg| keg.name == change.formula.as_str());
        keg.is_some_and(|keg| keg.version.as_deref() == Some(change.to.as_str()))
    }
}

impl Keg {
    /// The first of these that it uses, or can use, and that gets another version.
    fn replaced<'a>(&self, changes: &'a [FormulaChange]) -> Option<&'a Formula> {
        let uses = |change: &&FormulaChange| {
            let name = change.formula.as_str();
            self.uses.as_ref().is_none_or(|uses| uses.contains(name))
        };
        let mut replaced = changes.iter().filter(|change| change.from.is_some());
        replaced.find(uses).map(|change| &change.formula)
    }
}

fn only_this(brew: &Path) -> Tool {
    let tool = quiet(brew);
    ONLY_THIS
        .iter()
        .fold(tool, |tool, name| tool.env(*name, "1"))
}

fn args(formula: &Formula, is_new: bool) -> [&str; 3] {
    let verb = if is_new { "install" } else { "upgrade" };
    [verb, "--formula", formula.as_str()]
}

fn unclear(what: &str) -> Error {
    let message = format!("Fleet does not understand what Homebrew says {what}");
    Error::new(ErrorCode::Internal, message)
}

/// Reads what `--dry-run` says. That is text for people, so everything in it has to be
/// known: a line that is not can be a change that nobody approved.
fn parse(text: &str) -> Result<Vec<FormulaChange>, Error> {
    let unknown = |line: &str| unclear(&quoted(line));
    let mut changes: Vec<FormulaChange> = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let downloads = [
            "==> Downloading ",
            "Already downloaded: ",
            "✔︎ Bottle Manifest ",
        ];
        if line.is_empty() || downloads.iter().any(|start| line.starts_with(start)) {
            continue;
        }
        let (count, is_new) = heading(line).ok_or_else(|| unknown(line))?;
        for _ in 0..count {
            let line = lines.next().ok_or_else(|| unknown(line))?;
            let change = change(line, is_new).ok_or_else(|| unknown(line))?;
            if changes.iter().any(|one| one.formula == change.formula) {
                return Err(unknown(line));
            }
            changes.push(change);
        }
    }
    Ok(changes)
}

/// How many lines follow, and whether those are of formulae that are not installed.
fn heading(line: &str) -> Option<(usize, bool)> {
    let words = line.strip_prefix("==> Would ")?.trim_end_matches(':');
    let (verb, rest) = words.split_once(' ')?;
    let (count, what) = rest.split_once(' ')?;
    let is_new = match verb {
        "install" => true,
        "upgrade" => false,
        _ => return None,
    };
    let what = what.split_once(" for ").map_or(what, |(what, _)| what);
    let is_known = matches!(
        what,
        "formula" | "dependency" | "dependencies" | "requested outdated package"
    );
    Some((count.parse().ok().filter(|_| is_known)?, is_new))
}

/// `gh 2.90.0 -> 2.91.0 (14MB)`, or `gh 2.91.0 (14MB)` for a new one.
fn change(line: &str, is_new: bool) -> Option<FormulaChange> {
    let mut words: Vec<_> = line.split_whitespace().collect();
    let is_size = |word: &&str| word.starts_with('(') && word.ends_with("B)");
    if words.last().is_some_and(is_size) {
        words.pop();
    }
    let (name, from, to) = match (&words[..], is_new) {
        ([name, to], true) => (name, None, to),
        ([name, from, "->", to], false) => (name, Some(from.parse().ok()?), to),
        _ => return None,
    };
    Some(FormulaChange {
        formula: name.parse().ok()?,
        from,
        to: to.parse().ok()?,
    })
}

/// What changed next to what was planned, and what was planned and did not change.
fn remark(planned: &UpdateTask, before: &Versions, after: &Versions) -> Option<String> {
    let is_planned = |name: &str, version: Option<&str>| {
        let mut changes = planned.changes.iter();
        changes.any(|c| c.formula.as_str() == name && version == Some(c.to.as_str()))
    };
    let now = |name: &str| after.get(name).and_then(Option::as_deref);
    let names: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let more = names
        .into_iter()
        .filter(|name| before.get(*name) != after.get(*name) && !is_planned(name, now(name)));
    let more: Vec<_> = more
        .map(|name| format!("{name} is {} now", now(name).unwrap_or("nothing")))
        .collect();
    let names = planned.changes.iter().map(|c| c.formula.as_str());
    let less: Vec<_> = names.filter(|name| !is_planned(name, now(name))).collect();
    let said = [
        ("Changed without being planned", more.join(", ")),
        ("Planned and not changed", less.join(", ")),
    ];
    let said = said.into_iter().filter(|(_, names)| !names.is_empty());
    let said: Vec<_> = said
        .map(|(what, names)| format!("{what}: {names}"))
        .collect();
    (!said.is_empty()).then(|| said.join(". "))
}

fn is_database(name: &str) -> bool {
    DATABASES.iter().any(|database| name.starts_with(database))
}

#[derive(Deserialize)]
struct Service {
    name: String,
    /// Such as `started`, `scheduled` or `error`. `none` if nobody uses it.
    status: String,
}

/// Why this formula has to stay as it is, if it has to.
fn held(
    prefix: &Path,
    name: &str,
    services: &[Service],
    running: &str,
) -> Result<Option<&'static str>, Error> {
    if is_database(name) {
        return Ok(Some("is a database"));
    }
    if let Some(service) = services.iter().find(|service| service.name == name) {
        if service.status != "none" {
            return Ok(Some("is in use as a service"));
        }
        // Somebody can also have started it by hand.
        let folders = ["opt", "Cellar"].map(|folder| prefix.join(folder).join(name));
        let is_running = |folder: &PathBuf| running.contains(&format!("{}/", folder.display()));
        return Ok(folders.iter().any(is_running).then_some("runs now"));
    }
    // Homebrew does not tell about a service of a tap that it does not trust.
    let files = match fs::read_dir(prefix.join("opt").join(name)) {
        Ok(files) => files,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(name, &e)),
    };
    let is_service = |file: fs::DirEntry| {
        let file = PathBuf::from(file.file_name());
        let extension = file.extension();
        extension.is_some_and(|extension| extension == "plist" || extension == "service")
    };
    let has_service = files.flatten().any(is_service);
    Ok(has_service.then_some("has a service of which Homebrew does not say whether it runs"))
}

fn unreadable(name: &str, e: &io::Error) -> Error {
    let message = format!("cannot read what Homebrew has of {}: {e}", quoted(name));
    Error::new(ErrorCode::Unreadable, message)
}

fn versions(prefix: &Path) -> Result<Versions, Error> {
    let failed = |e| unreadable("all formulae", &e);
    let folders = match fs::read_dir(prefix.join("Cellar")) {
        Ok(folders) => folders,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Versions::new()),
        Err(e) => return Err(failed(e)),
    };
    let mut versions = Versions::new();
    for folder in folders {
        let folder = folder.map_err(failed)?;
        let name = folder.file_name().to_string_lossy().into_owned();
        if folder.path().is_dir() {
            let version = version(prefix, &name)?;
            versions.insert(name, version);
        }
    }
    Ok(versions)
}

/// The version that `opt` leads to. `None` if it leads to nothing.
fn version(prefix: &Path, name: &str) -> Result<Option<String>, Error> {
    match prefix.join("opt").join(name).canonicalize() {
        Ok(real) => {
            // An old name of a formula can lead to another one.
            let is_its = real.parent().and_then(Path::file_name) == Some(name.as_ref());
            let version = real.file_name().filter(|_| is_its);
            Ok(version.map(|version| version.to_string_lossy().into_owned()))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unreadable(name, &e)),
    }
}

#[derive(Deserialize)]
struct Receipt {
    runtime_dependencies: Vec<Used>,
}

#[derive(Deserialize)]
struct Used {
    full_name: String,
}

/// What any version of it uses, also through something else. `None` if one of them does
/// not say so, as a very old one.
fn uses(folder: &Path) -> Option<BTreeSet<String>> {
    let mut all = BTreeSet::new();
    for version in fs::read_dir(folder).ok()? {
        let version = version.ok()?.path();
        if !version.is_dir() {
            continue;
        }
        let receipt = fs::read(version.join("INSTALL_RECEIPT.json")).ok()?;
        let receipt: Receipt = serde_json::from_slice(&receipt).ok()?;
        let used = receipt.runtime_dependencies.into_iter();
        all.extend(used.map(|used| used.full_name));
    }
    Some(all)
}
