//! Lets Homebrew install and update tools. It cannot put an old version back, and it
//! changes more than what it is asked for. So it is asked first what it would do, each
//! line of that has to be understood, and nothing that a database or a service needs is
//! touched. `docs/tools.md` says what a user can rely on.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::{Answer, Brew, QUIET, State, ToolState, quiet, read};
use crate::error::{Error, ErrorCode, quoted};
use crate::hands::outdated;
use crate::look::{Here, Progress};
use crate::model::{
    CommandName, DevTool, Formula, FormulaChange, FormulaVersion, Millis, Refused, Task, UpdateTask,
};
use crate::operate::{After, Ask, Found, Ready, Tell};
use crate::tool::Tool;

/// What begins like this holds data, also if it does not run now.
const DATABASES: [&str; 24] = [
    "cassandra",
    "couchdb",
    "dolt",
    "elasticsearch",
    "etcd",
    "influxdb",
    "kafka",
    "keydb",
    "mariadb",
    "meilisearch",
    "memcached",
    "minio",
    "mongodb",
    "mysql",
    "neo4j",
    "opensearch",
    "percona-server",
    "postgresql",
    "prometheus",
    "rabbitmq",
    "redis",
    "solr",
    "valkey",
    "zookeeper",
];

/// To ask what would change. It gets a small file about each formula from the network.
const PLAN: Duration = Duration::from_secs(120);

/// To ask what lacks a library, before an update and again after it.
const LINKAGE: Duration = Duration::from_secs(5 * 60);

const NOT_LOOKED: &str = "Nobody saw whether what uses it still works. 'brew linkage --test' tells";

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
    /// Whether Homebrew knows no newer version. It does not tell about every tap.
    is_current: bool,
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
        let around = self.around(here.home, &mut go_on)?;
        let mut found = Found::default();
        let mut planned = BTreeSet::new();
        for tool in states.iter().filter(|tool| needs_it(tool, is_all)) {
            let task = can_change(tool).and_then(|()| {
                let listed_at_ms = homebrew.updated_at_ms;
                around.plan(&tool.formula, &tool.command, listed_at_ms, &mut go_on)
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
        home: Option<&Path>,
        tell: &mut Tell<'_>,
    ) -> Result<Ready, Error> {
        let mut go_on = || {
            tell(Progress::default());
            Ok(())
        };
        let around = self.around(home, &mut go_on)?;
        if around.has(planned.own()?) {
            return Ok(Ready::Already);
        }
        let UpdateTask {
            formula, command, ..
        } = planned;
        let found = self.find(command, home)?;
        if let Some(other) = found.filter(|found| !self.is_of(found, formula)) {
            return Err(taken(command, &other.path, formula));
        }
        let now = around.plan(formula, command, planned.listed_at_ms, &mut go_on)?;
        let left = planned.changes.iter().filter(|change| !around.has(change));
        let is_known = |now: &[String], then: &[String]| now.iter().all(|name| then.contains(name));
        if now.changes.iter().collect::<BTreeSet<_>>() == left.collect()
            && is_known(&now.stay, &planned.stay)
            && is_known(&now.can_break, &planned.can_break)
        {
            return Ok(Ready::Yes);
        }
        Err(outdated(
            "Homebrew would change something else now than what was planned, or something else \
             uses it; ask again",
        ))
    }

    /// Gives what is not as it was planned, and what does not work any more.
    pub(crate) fn update(
        &self,
        planned: &UpdateTask,
        home: Option<&Path>,
        beat: &mut dyn FnMut(),
    ) -> Result<Option<String>, Error> {
        let (brew, prefix) = self.place()?;
        let mut go_on = || {
            beat();
            Ok(())
        };
        let before = versions(&prefix)?;
        let lacked = lacking(&brew, planned, &before, &mut go_on);
        let told = quiet(&brew)
            .args(["install", "--formula", planned.formula.as_str()])
            .limit(self.limit)
            .most(64 * 1024 * 1024)
            .run_while(&mut go_on);
        let mut remarks = Vec::new();
        let mut unseen = None;
        if let Ok(after) = versions(&prefix) {
            let lacks = lacking(&brew, planned, &after, &mut go_on);
            let broken;
            (broken, unseen) = newly(&lacked, &lacks);
            remarks.extend(broken);
            if after.get(planned.formula.as_str()) != before.get(planned.formula.as_str()) {
                remarks.extend(self.unlinked(planned, home));
            }
            remarks.extend(unplanned(planned, &before, &after));
        } else {
            remarks.push(format!("Nobody saw what else changed. {NOT_LOOKED}"));
        }
        // What somebody did see is worth more, and the end can be cut off.
        remarks.extend(unseen);
        let remark = (!remarks.is_empty()).then(|| remarks.join(". "));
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
    pub(crate) fn is_updated(
        &self,
        planned: &UpdateTask,
        home: Option<&Path>,
        ended_well: bool,
    ) -> Result<After, Error> {
        let (_, prefix) = self.place()?;
        let mut arrived = Vec::new();
        for change in &planned.changes {
            let version = version(&prefix, change.formula.as_str())?;
            if version.as_deref() == Some(change.to.as_str()) {
                arrived.push(change);
            }
        }
        let is_done = arrived.contains(&planned.own()?);
        let part = if is_done {
            let link = self.unlinked(planned, home).into_iter();
            let all: Vec<_> = link.chain([NOT_LOOKED.to_owned()]).collect();
            (!ended_well).then(|| all.join(". "))
        } else {
            let names = arrived.iter().map(|c| format!("{} {}", c.formula, c.to));
            let names: Vec<_> = names.collect();
            (!names.is_empty()).then(|| format!("There now: {}", names.join(", ")))
        };
        Ok(After {
            is_done,
            part,
            ..After::default()
        })
    }

    /// Homebrew puts the version there first and links its commands after that.
    fn unlinked(&self, planned: &UpdateTask, home: Option<&Path>) -> Option<String> {
        let UpdateTask {
            formula, command, ..
        } = planned;
        let found = self.find(command, home).ok().flatten();
        let is_there = found.is_some_and(|found| self.is_of(&found, formula));
        (!is_there).then(|| {
            format!("The command {command} does not lead to it. 'brew link {formula}' can help")
        })
    }

    fn around(&self, home: Option<&Path>, go_on: Beat<'_>) -> Result<Around, Error> {
        let (brew, prefix) = self.place()?;
        check_settings(&prefix, home)?;
        let services = quiet(&brew)
            .args(["services", "list", "--json"])
            .limit(Duration::from_secs(30))
            .run_while(go_on)?;
        let services: Vec<Service> = serde_json::from_slice(&services.success()?)
            .map_err(|e| unclear(&format!("about its services: {e}")))?;
        let known = quiet(&brew)
            .args(["info", "--json=v2", "--formula", "--installed"])
            .limit(Duration::from_secs(30))
            .most(64 * 1024 * 1024)
            .run_while(go_on)?;
        let known: Answer = serde_json::from_slice(&known.success()?)
            .map_err(|e| unclear(&format!("about what is installed: {e}")))?;
        // Without arguments, because those can hold secrets.
        let running = Tool::new("/bin/ps").args(["-axo", "comm="]).run()?;
        let running = running.success()?;
        let running = String::from_utf8_lossy(&running);
        let mut kegs = Vec::new();
        for (name, version) in versions(&prefix)? {
            kegs.push(Keg {
                uses: uses(&prefix, &name),
                is_current: known
                    .formulae
                    .iter()
                    .any(|one| one.name == name && !one.outdated),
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
        let path = tool.found.as_ref().map_or("", |found| &found.path);
        return Err(taken(&tool.command, path, &tool.formula));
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

fn taken(command: &CommandName, path: &str, formula: &Formula) -> Error {
    let message = format!(
        "{command} is {}, which is not of the formula {formula}. Fleet does not take it over",
        quoted(path)
    );
    Error::new(ErrorCode::NotPermitted, message)
}

/// Homebrew reads these files itself, and what they say goes before what Fleet says.
fn check_settings(prefix: &Path, home: Option<&Path>) -> Result<(), Error> {
    let mut folders = vec![PathBuf::from("/etc/homebrew"), prefix.join("etc/homebrew")];
    folders.extend(home.map(|home| home.join(".homebrew")));
    for file in folders.iter().map(|folder| folder.join("brew.env")) {
        let text = match fs::read(&file) {
            Ok(text) => text,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                continue;
            }
            Err(e) => return Err(unreadable(&file.to_string_lossy(), &e)),
        };
        // It would get a new list anyway, not update anything, or read another file too.
        let more = [
            "HOMEBREW_FORCE_API_AUTO_UPDATE",
            "HOMEBREW_NO_INSTALL_UPGRADE",
            "HOMEBREW_XDG_CONFIG_HOME",
        ];
        let ours = |name: &str| QUIET.iter().chain(&more).any(|our| *our == name);
        let text = String::from_utf8_lossy(&text);
        let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let mut names = text
            .lines()
            .filter_map(|line| line.trim_start().split(|c| !is_name(c)).next());
        if let Some(name) = names.find(|name| ours(name)) {
            let file = quoted(&file.to_string_lossy());
            let message =
                format!("{file} sets {name}. Then Homebrew can do something else than Fleet asks");
            return Err(Error::new(ErrorCode::NotPermitted, message));
        }
    }
    Ok(())
}

impl Around {
    fn plan(
        &self,
        formula: &Formula,
        command: &CommandName,
        listed_at_ms: Millis,
        go_on: Beat<'_>,
    ) -> Result<UpdateTask, Error> {
        let changes = self.ask(formula, go_on)?;
        self.guard(&changes)?;
        let stays = |keg: &&Keg| {
            let is_changed = changes.iter().any(|c| c.formula.as_str() == keg.name);
            !is_changed && keg.replaced(&changes).is_some()
        };
        let stay = self.kegs.iter().filter(stays);
        let (stay, can_break): (Vec<_>, Vec<_>) = stay.partition(|keg| keg.is_current);
        let names = |kegs: Vec<&Keg>| kegs.iter().map(|keg| keg.name.clone()).collect();
        let task = UpdateTask {
            formula: formula.clone(),
            command: command.clone(),
            stay: names(stay),
            can_break: names(can_break),
            changes,
            listed_at_ms,
        };
        // Or this one would cost the plan of all others.
        task.check().map(|()| task)
    }

    /// What Homebrew would do for this formula, in its own words. Nothing else knows which
    /// of the formulae that it needs are new enough. `install` updates too, and `upgrade`
    /// can also build `pkgconf` again.
    fn ask(&self, formula: &Formula, go_on: Beat<'_>) -> Result<Vec<FormulaChange>, Error> {
        let told = quiet(&self.brew)
            .args(["install", "--formula", formula.as_str(), "--dry-run"])
            .limit(PLAN)
            .run_while(go_on)?;
        let changes = parse(&String::from_utf8_lossy(&told.success()?), formula)?;
        match changes.iter().any(|change| change.formula == *formula) {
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

fn unclear(what: &str) -> Error {
    let message = format!("Fleet does not understand what Homebrew says {what}");
    Error::new(ErrorCode::Internal, message)
}

/// Reads what `--dry-run` says. That is text for people, so everything in it has to be
/// known: a line that is not can be a change that nobody approved.
fn parse(text: &str, formula: &Formula) -> Result<Vec<FormulaChange>, Error> {
    let unknown = |line: &str| unclear(&quoted(line));
    if text.chars().any(|c| c.is_control() && c != '\n') {
        return Err(unknown(text));
    }
    let mut changes: Vec<FormulaChange> = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.is_empty() || is_download(line) || is_notice(line, formula) {
            continue;
        }
        let (count, is_new) = heading(line, formula).ok_or_else(|| unknown(line))?;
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

fn is_download(line: &str) -> bool {
    if let Some(manifest) = line.strip_prefix("✔︎ Bottle Manifest ") {
        let words = manifest
            .strip_suffix(')')
            .and_then(|all| all.split_once(" ("));
        return words.is_some_and(|(name, version)| {
            name.parse::<Formula>().is_ok() && version.parse::<FormulaVersion>().is_ok()
        });
    }
    let mut starts = ["==> Downloading ", "Already downloaded: "].iter();
    let place = starts.find_map(|start| line.strip_prefix(start));
    place.is_some_and(|place| !place.is_empty() && !place.contains(char::is_whitespace))
}

/// That it is there and outdated. The version is left out of a formula without links.
fn is_notice(line: &str, formula: &Formula) -> bool {
    let end = " is already installed but outdated (so it will be upgraded).";
    let version = line.strip_prefix(formula.as_str());
    let version = version.and_then(|rest| rest.strip_prefix(' ')?.strip_suffix(end));
    version.is_some_and(|one| one.is_empty() || one.parse::<FormulaVersion>().is_ok())
}

/// How many lines follow, and whether those are of formulae that are not installed.
fn heading(line: &str, formula: &Formula) -> Option<(usize, bool)> {
    let words = line.strip_prefix("==> Would ")?.strip_suffix(':')?;
    let (verb, what) = words.split_once(' ')?;
    let is_new = match verb {
        "install" => true,
        "upgrade" => false,
        _ => return None,
    };
    if what == "1 formula" {
        return Some((1, is_new));
    }
    let needed = what.strip_suffix(&format!(" for {formula}"))?;
    let (count, word) = needed.split_once(' ')?;
    match (count.parse().ok()?, word) {
        (1, "dependency") => Some((1, is_new)),
        (count @ 2.., "dependencies") => Some((count, is_new)),
        _ => None,
    }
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

/// Every library that a formula does not find. `None` if nobody can tell.
type Lacks = Option<BTreeSet<String>>;

/// About the tool, and all that uses something of this and stays. One at a time, because
/// Homebrew says nothing about the others after one that it does not trust.
fn lacking(
    brew: &Path,
    planned: &UpdateTask,
    there: &Versions,
    go_on: Beat<'_>,
) -> BTreeMap<String, Lacks> {
    let start = Instant::now();
    let names = planned.can_break.iter().chain(&planned.stay);
    let names = names.map(String::as_str).chain([planned.formula.as_str()]);
    let mut lacks = |name: &str| {
        let told = quiet(brew)
            // Or Homebrew takes the owner for one of its developers from now on.
            .env("HOMEBREW_DEV_CMD_RUN", "1")
            .args(["linkage", "--test", name])
            .limit(LINKAGE.checked_sub(start.elapsed())?)
            .run_while(go_on)
            .ok()?;
        // It ends with 1 if it finds something, but also if it cannot look. Then it does
        // not say what it found.
        match told.code {
            Some(0) => {}
            Some(1) if !told.output.trim_ascii().is_empty() => {}
            _ => return None,
        }
        let (mut lacks, mut is_lack) = (BTreeSet::new(), false);
        for line in str::from_utf8(&told.output).ok()?.lines() {
            match line.strip_prefix("  ") {
                Some(library) if is_lack => drop(lacks.insert(library.to_owned())),
                Some(_) => {}
                None => is_lack = matches!(line, "Missing libraries:" | "Broken dependencies:"),
            }
        }
        Some(lacks)
    };
    let names = names.filter(|name| there.contains_key(*name));
    names.map(|name| (name.to_owned(), lacks(name))).collect()
}

/// What lacks something now that it did not lack before, and of what nobody can tell.
fn newly(
    before: &BTreeMap<String, Lacks>,
    after: &BTreeMap<String, Lacks>,
) -> (Option<String>, Option<String>) {
    let (mut broken, mut unseen) = (Vec::new(), Vec::new());
    for (name, after) in after {
        match (before.get(name), after) {
            (Some(None), _) | (_, None) => unseen.push(&name[..]),
            (Some(Some(before)), Some(after)) if after.is_subset(before) => {}
            (None, Some(after)) if after.is_empty() => {}
            _ => broken.push(&name[..]),
        }
    }
    let broken = (!broken.is_empty()).then(|| {
        let names = broken.join(", ");
        format!("BROKEN NOW, because a library is gone: {names}. 'brew upgrade NAME' can help")
    });
    let unseen = (!unseen.is_empty()).then(|| {
        let (first, more) = unseen.split_at(unseen.len().min(3));
        let more = match more.len() {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        let first = first.join(", ");
        format!("Nobody could see whether these still work: {first}{more}")
    });
    (broken, unseen)
}

/// What changed next to what was planned, and what was planned and did not change.
fn unplanned(planned: &UpdateTask, before: &Versions, after: &Versions) -> Vec<String> {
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
    said.map(|(what, names)| format!("{what}: {names}"))
        .collect()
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
        // Somebody can also have started it by hand, and `ps` only tells what was typed. So
        // another program with the same name counts too.
        let mut programs = files(prefix, name, "bin")?;
        programs.extend(files(prefix, name, "sbin")?);
        let folders = ["opt", "Cellar"].map(|folder| prefix.join(folder).join(name));
        let is_running = |line: &str| {
            let program = Path::new(line).file_name().map(Path::new);
            folders
                .iter()
                .any(|folder| Path::new(line).starts_with(folder))
                || program.is_some_and(|program| programs.iter().any(|one| one == program))
        };
        return Ok(running.lines().any(is_running).then_some("runs now"));
    }
    // Homebrew does not tell about a service of a tap that it does not trust.
    let is_service = |file: &PathBuf| {
        let extension = file.extension();
        extension.is_some_and(|extension| extension == "plist" || extension == "service")
    };
    let has_service = files(prefix, name, "")?.iter().any(is_service);
    Ok(has_service.then_some("has a service of which Homebrew does not say whether it runs"))
}

/// The names in a folder of a formula. None if there is no such folder.
fn files(prefix: &Path, name: &str, folder: &str) -> Result<Vec<PathBuf>, Error> {
    let files = match fs::read_dir(prefix.join("opt").join(name).join(folder)) {
        Ok(files) => files,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(unreadable(name, &e)),
    };
    let names = files.map(|file| file.map(|file| file.file_name().into()));
    names
        .collect::<Result<_, _>>()
        .map_err(|e| unreadable(name, &e))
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
    let real = leads_to(prefix, name)?;
    // An old name of a formula can lead to another one.
    Ok(real.and_then(|(keg, version)| (keg == name).then_some(version)))
}

/// The formula and the version behind a name.
fn leads_to(prefix: &Path, name: &str) -> Result<Option<(String, String)>, Error> {
    let real = match prefix.join("opt").join(name).canonicalize() {
        Ok(real) => real,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(name, &e)),
    };
    let text = |name: &OsStr| name.to_string_lossy().into_owned();
    let keg = real.parent().and_then(Path::file_name);
    Ok(keg.map(text).zip(real.file_name().map(text)))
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
fn uses(prefix: &Path, name: &str) -> Option<BTreeSet<String>> {
    let mut all = BTreeSet::new();
    for version in fs::read_dir(prefix.join("Cellar").join(name)).ok()? {
        let version = version.ok()?.path();
        if !version.is_dir() {
            continue;
        }
        let receipt = fs::read(version.join("INSTALL_RECEIPT.json")).ok()?;
        let receipt: Receipt = serde_json::from_slice(&receipt).ok()?;
        for Used { full_name } in receipt.runtime_dependencies {
            // It can have another name since then.
            all.extend(leads_to(prefix, &full_name).ok()?.map(|(keg, _)| keg));
            all.insert(full_name);
        }
    }
    Some(all)
}
