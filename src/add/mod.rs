//! Adds another computer in one go: looks what is there, pairs with it and writes it into
//! the configuration. `docs/pairing.md` explains it for people.
//!
//! [`plan`] only looks. [`Plan::carry_out`] does what is missing, in an order in which every
//! step is worth something without the next one, and the configuration comes last. So after
//! any failure the next plan has what is left.

mod access;
mod goods;
mod look;
mod put;

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use goods::Goods;
pub use look::{Facts, Place, Program, Seen};

use crate::config::{self, Draft, Drafted, Entry, Location, Pinned, Scope, extend, load, pin_only};
use crate::contract::{Message, decode, encode};
use crate::error::{Error, ErrorCode, quoted};
use crate::failure::{Began, Failure};
use crate::model::{
    Change, Desired, DesiredTarget, Platform, ProductId, RelativePath, Route, TargetId,
};
use crate::pair::{Invitation, Invited, Present};
use crate::plan::{any_of, is_here};
use crate::products::to_look_for;
use crate::remote::{self, LIMIT};
use crate::ssh::{self, Way};
use crate::sync::Synced;
use crate::version::{PROTOCOL, ProgramVersion};
use put::Copy;

/// How somebody installs Fleet, or brings it up to date.
pub const INSTALL: &str =
    "curl -fsSL https://github.com/WesleySmits/fleet-core/releases/latest/download/install.sh | sh";

/// What somebody typed.
#[derive(Clone, Copy)]
pub struct Wish<'a> {
    /// A host that `ssh` knows, or the name of a target that is there already.
    pub host: &'a str,
    pub name: Option<&'a TargetId>,
    /// Absolute.
    pub ssh_config: Option<&'a str>,
}

/// What the controller may do from now on and could not do before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rights {
    pub products: BTreeMap<ProductId, String>,
    pub instructions: BTreeMap<ProductId, String>,
    pub changes: Vec<Change>,
}

/// A pairing that has to be made.
#[derive(Debug)]
pub struct Pairing {
    invitation: Invitation,
    pub new: Rights,
    /// Whether this computer is the controller now.
    pub is_again: bool,
}

/// What is missing before this computer can manage the other one.
pub struct Plan {
    pub target: TargetId,
    pub route: Route,
    pub seen: Seen,
    /// If Fleet has to come there, or a newer one.
    copy: Option<Copy>,
    pub pairing: Option<Pairing>,
    /// The target is not in the configuration yet.
    pub is_new: bool,
    /// What is placed there.
    pub goods: Goods,
    /// If the configuration has to change.
    draft: Option<Box<Draft>>,
    /// As it will be.
    pub desired: Desired,
}

/// One thing that was done.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Step {
    /// Fleet is there now, or a newer one than before.
    Installed,
    Paired,
    /// It came in the configuration.
    Configured,
}

/// The answer to `fleet add`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Added {
    pub target: TargetId,
    pub ssh: String,
    pub computer: Facts,
    /// Empty if everything was there already.
    pub steps: Vec<Step>,
    pub sync: Synced,
}

impl Message for Added {
    const SCHEMA: &'static str = "fleet.added";
}

/// How to go on after an error of a command that changed something: only like that if
/// [`Failure::resumable`] says that it can be repeated.
pub fn onward(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::OutcomeUnknown => " See what is there before you go on",
        ErrorCode::NotDurable => "",
        _ => " To go on, run the same command again",
    }
}

fn refuse<T>(code: ErrorCode, message: impl AsRef<str>) -> Result<T, Error> {
    Err(Error::new(code, message))
}

/// Looks at the other computer and says what has to be done. Changes nothing. `tell` gets
/// what somebody has to do: the steps to get in, or the lines for the configuration.
pub fn plan(
    root: &Path,
    home: &Path,
    location: &Location,
    desired: &Desired,
    wish: Wish<'_>,
    tell: impl Fn(&str),
) -> Result<Plan, Error> {
    let known = find(desired, wish)?;
    let local = local(root, desired)?;
    let route = known.and_then(|(_, target)| target.route.as_ref());
    let way = route.map_or(
        Way {
            host: wish.host,
            ssh_config: wish.ssh_config,
        },
        Way::of,
    );
    let products = to_look_for(local.map(|(_, target)| target), home);
    let seen = look::look(way, route.map(|route| route.fleet.as_str()), &products);
    let seen = seen.map_err(|e| access::explain(e, way, home, &tell))?;
    if seen.is_here {
        let message = format!(
            "{} is this computer itself. It needs no pairing: 'fleet sync' works here already",
            way.host
        );
        return refuse(ErrorCode::WrongTarget, message);
    }
    let platform = platform(&seen, known.map(|(_, target)| target))?;
    let target = identify(desired, &seen, wish, known.map(|(id, _)| id))?;
    let route = match route {
        Some(route) => route.clone(),
        None => new_route(way, &seen)?,
    };
    let copy = missing(&seen, platform)?;

    let mut folders = known.map_or_else(BTreeMap::new, |(_, target)| target.products.clone());
    let mut new = BTreeMap::new();
    for (name, place) in &seen.products {
        let is_used = |folder: &String| folder.eq_ignore_ascii_case(&place.skills);
        if !folders.contains_key(name) && !folders.values().any(is_used) {
            folders.insert(name.clone(), place.skills.clone());
            new.insert(name.clone(), place.skills.clone());
        }
    }
    let files = files(known.map(|(_, target)| target), &seen, &folders);

    let texts = texts(
        local.map(|(_, target)| target),
        known.map(|(_, target)| target),
        &files,
    );

    let is_new = known.is_none();
    let draft = match is_new || !new.is_empty() || !texts.is_empty() {
        true => Some(draft(
            location,
            &Entry {
                target: &target,
                is_new: is_new.then_some((platform, &route)),
                products: &new,
                instructions: parts(local.map(|(_, target)| target), &texts),
                has_text: local.is_some_and(|(_, target)| !target.instructions.is_empty()),
                like: local.map(|(id, _)| id),
            },
            tell,
        )?),
        false => None,
    };
    let desired = draft
        .as_ref()
        .map_or(desired, |draft| &draft.desired)
        .clone();
    let mut plan = Plan {
        pairing: None,
        goods: Goods::of(location, &desired, &target)?,
        target,
        route,
        seen,
        copy,
        is_new,
        draft,
        desired,
    };
    plan.pairing = pairing(root, &plan, folders, files)?;
    Ok(plan)
}

/// The target that this is about, if it is in the configuration.
fn find<'a>(
    desired: &'a Desired,
    wish: Wish<'_>,
) -> Result<Option<(&'a TargetId, &'a DesiredTarget)>, Error> {
    let goes_there = |target: &DesiredTarget| {
        let route = target.route.as_ref();
        route.is_some_and(|route| route.host == wish.host)
    };
    let mut same = desired
        .targets
        .iter()
        .filter(|(_, target)| goes_there(target));
    let named = |id: &TargetId| desired.targets.get_key_value(id);
    let known = match wish.name {
        Some(name) => match (named(name), same.next()) {
            (Some((id, target)), _) if goes_there(target) || wish.host == id.as_str() => {
                Some((id, target))
            }
            (Some((id, _)), _) => return Err(taken(desired, id)),
            (None, Some((id, _))) => {
                let message = format!(
                    "{} is in the configuration already, as {id}; leave out --name",
                    wish.host
                );
                return refuse(ErrorCode::NameConflict, message);
            }
            (None, None) => None,
        },
        None => match wish.host.parse().ok().and_then(|id| named(&id)) {
            Some(known) => Some(known),
            None => match (same.next(), same.next()) {
                (Some((one, _)), Some((other, _))) => {
                    let message =
                        format!("{} can be {one} or {other}; choose with --name", wish.host);
                    return refuse(ErrorCode::NameConflict, message);
                }
                (one, _) => one,
            },
        },
    };
    let Some((id, target)) = known else {
        return Ok(None);
    };
    let Some(route) = &target.route else {
        let message = format!(
            "{id} is the name of this computer in the configuration; give the other one a name \
             with --name"
        );
        return refuse(ErrorCode::NameConflict, message);
    };
    if wish
        .ssh_config
        .is_some_and(|given| route.ssh_config.as_deref() != Some(given))
    {
        let message = format!(
            "{id} is in the configuration already, with another 'ssh_config'; leave out \
             --ssh-config, or change it in fleet.toml first"
        );
        return refuse(ErrorCode::NameConflict, message);
    }
    Ok(Some((id, target)))
}

fn taken(desired: &Desired, id: &TargetId) -> Error {
    let route = desired
        .targets
        .get(id)
        .and_then(|target| target.route.as_ref());
    let what = route.map_or("this computer".into(), |route| {
        format!("the computer behind 'ssh {}'", route.host)
    });
    let message = format!(
        "{id} is the name of {what} in the configuration already; give this one another name with \
         --name, or change 'ssh' in fleet.toml first if it is the same one"
    );
    Error::new(ErrorCode::NameConflict, message)
}

/// This computer in the configuration.
fn local<'a>(
    root: &Path,
    desired: &'a Desired,
) -> Result<Option<(&'a TargetId, &'a DesiredTarget)>, Error> {
    let targets = desired.targets.iter();
    let mut here = targets.filter(|(id, _)| is_here(root, desired, id).is_ok());
    match (here.next(), here.next()) {
        (Some((one, _)), Some((other, _))) => Err(any_of(&[one.as_str(), other.as_str()])),
        (one, _) => Ok(one),
    }
}

fn platform(seen: &Seen, known: Option<&DesiredTarget>) -> Result<Platform, Error> {
    let found = match &seen.platform {
        Ok(name) | Err(name) => name,
    };
    let platform = Platform::ALL.into_iter().find(|p| p.name() == found);
    match (platform, known) {
        (None, _) => {
            let message = format!(
                "Fleet does not run on that computer, which is {}",
                quoted(found)
            );
            refuse(ErrorCode::InvalidValue, message)
        }
        (Some(platform), Some(known)) if known.platform != platform => {
            let message = format!(
                "that computer is {}, and the configuration says {}",
                platform.name(),
                known.platform.name()
            );
            refuse(ErrorCode::WrongTarget, message)
        }
        (Some(platform), _) => Ok(platform),
    }
}

/// How this target is called. A computer that has a name keeps it.
fn identify(
    desired: &Desired,
    seen: &Seen,
    wish: Wish<'_>,
    known: Option<&TargetId>,
) -> Result<TargetId, Error> {
    let wanted = known.or(wish.name);
    let Some((name, owner)) = &seen.identity else {
        let name = match wanted {
            Some(name) => name.clone(),
            None => named_after(wish.host)?,
        };
        return match known.is_none() && desired.targets.contains_key(&name) {
            true => Err(taken(desired, &name)),
            false => Ok(name),
        };
    };
    if *owner != desired.owner {
        let message = format!(
            "Fleet there belongs to {owner}, and this configuration to {}",
            desired.owner
        );
        return refuse(ErrorCode::ForeignOwner, message);
    }
    if wanted.is_some_and(|wanted| wanted != name) {
        let how = match known {
            Some(known) => format!("change the name {known} in fleet.toml to {name}"),
            None => format!("use --name {name}"),
        };
        let message = format!("Fleet there is called {name} already; {how}");
        return refuse(ErrorCode::WrongTarget, message);
    }
    if known.is_none() && desired.targets.contains_key(name) {
        return Err(taken(desired, name));
    }
    Ok(name.clone())
}

fn named_after(host: &str) -> Result<TargetId, Error> {
    let host = host.split_once('@').map_or(host, |(_, host)| host);
    let name = match host.parse::<IpAddr>() {
        Ok(_) => None,
        Err(_) => remote::name_from(host).ok(),
    };
    name.ok_or_else(|| {
        let message = format!("{host} gives no name for that computer; choose one with --name");
        Error::new(ErrorCode::InvalidValue, message)
    })
}

fn new_route(way: Way<'_>, seen: &Seen) -> Result<Route, Error> {
    let fleet = config::remote_program(&seen.path).map_err(|e| {
        let message = format!(
            "Fleet there would be {}, and that cannot be in the configuration: {e}",
            quoted(&seen.path)
        );
        Error::new(e.code, message)
    })?;
    Ok(Route {
        host: way.host.to_owned(),
        fleet,
        ssh_config: way.ssh_config.map(str::to_owned),
    })
}

/// What has to come there before Fleet can answer: nothing, or a copy of this program. An
/// error if somebody has to do that, or if this one is the one that is too old.
fn missing(seen: &Seen, platform: Platform) -> Result<Option<Copy>, Error> {
    if seen.is_noisy {
        let message = "the shell on that computer prints a text before every command, and Fleet \
                       cannot work through that. Let its startup files print only in a terminal, \
                       such as with '[ -t 1 ]' before it in ~/.zshenv or ~/.bashrc, and then run \
                       the same command again";
        return refuse(ErrorCode::InvalidMessage, message);
    }
    let (path, ours) = (quoted(&seen.path), ProgramVersion::current());
    let again = "and then run the same command again";
    let (code, state) = match &seen.program {
        Program::Missing => (
            ErrorCode::NotInstalled,
            format!("Fleet is not on that computer yet: {path} does not exist"),
        ),
        Program::Foreign => {
            let message = format!(
                "{path} on that computer is not a program of Fleet, so it stays. Move it away \
                 there, {again}"
            );
            return refuse(ErrorCode::NotManaged, message);
        }
        Program::Fleet(None) => {
            let message = format!(
                "Fleet at {path} on that computer does not start. Install it there again with \
                 '{INSTALL}', {again}"
            );
            return refuse(ErrorCode::NotInstalled, message);
        }
        Program::Fleet(Some(there)) if there.protocol > PROTOCOL => {
            let message = format!(
                "Fleet {} on that computer is too new for this one, which is {}. Update Fleet \
                 here with '{INSTALL}', {again}",
                quoted(&there.program),
                ours.program
            );
            return refuse(ErrorCode::UnsupportedVersion, message);
        }
        Program::Fleet(Some(there)) if is_older(&there.program, &ours.program) => (
            ErrorCode::UnsupportedVersion,
            format!(
                "Fleet {} at {path} on that computer is older than this one, which is {}",
                quoted(&there.program),
                ours.program
            ),
        ),
        Program::Fleet(Some(_)) => return Ok(None),
    };
    let usual = format!("{}/.local/bin/fleet", seen.facts.home);
    let how = if seen.path != usual {
        format!(
            "The configuration has this place, so it is yours. Put the new one there, or let \
             'fleet' in fleet.toml be {}, {again}",
            quoted(&usual)
        )
    } else if seen.is_managed {
        format!(
            "Something else decides about that place, through a symbolic link or as another user. \
             Update it there in the way it was installed, {again}"
        )
    } else if let Some(folder) = &seen.open {
        format!(
            "Somebody else on that computer can write in {0}, and so could replace Fleet there. \
             End that with 'chmod go-w {0}' there, {again}",
            quoted(folder)
        )
    } else if platform.name() != ours.platform {
        format!(
            "That computer is {}, and this program is for {}. Install it there with '{INSTALL}', \
             {again}",
            platform.name(),
            ours.platform
        )
    } else {
        return Copy::of_this(seen.said.clone()).map(Some);
    };
    refuse(code, format!("{state}. {how}"))
}

/// Not if one of them has another form than `1.2.3`, because then nobody can tell.
fn is_older(version: &str, than: &str) -> bool {
    let numbers = |text: &str| {
        let parts = text.split('.').map(|part| part.parse::<u32>().ok());
        parts.collect::<Option<Vec<_>>>()
    };
    let pair = numbers(version).zip(numbers(than));
    pair.is_some_and(|(version, than)| version < than)
}

/// The instruction files that the pairing has to allow: of every product, whether or not
/// the configuration has instructions for it. So those can come later without a new yes.
fn files(
    known: Option<&DesiredTarget>,
    seen: &Seen,
    products: &BTreeMap<ProductId, String>,
) -> BTreeMap<ProductId, String> {
    let known = known.into_iter().flat_map(|target| &target.instructions);
    let known = known.map(|(name, given)| (name.clone(), given.file.clone()));
    let mut files: BTreeMap<_, _> = known.collect();
    for (name, place) in &seen.products {
        let Some(file) = &place.instructions else {
            continue;
        };
        let is_used = |other: &String| other.eq_ignore_ascii_case(file);
        if products.contains_key(name) && !files.contains_key(name) && !files.values().any(is_used)
        {
            files.insert(name.clone(), file.clone());
        }
    }
    files
}

/// The files that get the same general instructions as this computer has: of every product
/// that has them here and not there.
fn texts(
    local: Option<&DesiredTarget>,
    known: Option<&DesiredTarget>,
    files: &BTreeMap<ProductId, String>,
) -> BTreeMap<ProductId, String> {
    let has = |target: Option<&DesiredTarget>, name| {
        target.is_some_and(|target| target.instructions.contains_key(name))
    };
    let new = files
        .iter()
        .filter(|(name, _)| has(local, name) && !has(known, name));
    new.map(|(name, file)| (name.clone(), file.clone()))
        .collect()
}

/// The file for each of these, with the parts that this computer has.
fn parts<'a>(
    local: Option<&'a DesiredTarget>,
    files: &'a BTreeMap<ProductId, String>,
) -> BTreeMap<&'a ProductId, (&'a str, &'a [RelativePath])> {
    let own = |name| Some(local?.instructions.get(name)?.parts.as_slice());
    let files = files.iter();
    files
        .filter_map(|(name, file)| Some((name, (file.as_str(), own(name)?))))
        .collect()
}

fn draft(
    location: &Location,
    entry: &Entry<'_>,
    tell: impl FnOnce(&str),
) -> Result<Box<Draft>, Error> {
    match extend(location, entry)? {
        Drafted::Fits(draft) => Ok(draft),
        Drafted::NoChoice { lines, profiles } => {
            no_choice(location, entry.target, &lines, &profiles, tell)
        }
        Drafted::ByHand { lines, reason } => {
            tell(&format!(
                "Add this to {}:\n\n{lines}\n",
                quoted(&location.path)
            ));
            let message = format!(
                "nothing was changed: the lines for {} cannot be added to the configuration as \
                 text ({reason}). They are on standard error. Add them yourself, and run the same \
                 command again",
                entry.target
            );
            refuse(ErrorCode::InvalidValue, message)
        }
    }
}

/// Nobody said which skills this target gets, and Fleet does not guess that.
fn no_choice<T>(
    location: &Location,
    target: &TargetId,
    lines: &str,
    profiles: &[String],
    tell: impl FnOnce(&str),
) -> Result<T, Error> {
    let path = quoted(&location.path);
    let (how, why) = match profiles {
        [] => (
            format!(
                "Add a profile to {path}, with the skills to share, such as:\n\n\
                 [profiles.main]\nskills = [\"example/format-note\"]\n"
            ),
            "there is none yet. Standard error shows how to add one. Then".to_owned(),
        ),
        _ => (
            format!(
                "Add this to {path}, and leave out the profiles that {target} does not \
                 get:\n\n{lines}\n"
            ),
            format!(
                "there is more than one: {}. Standard error has the lines to add. Then",
                profiles.join(", ")
            ),
        ),
    };
    tell(&how);
    let message = format!(
        "nothing was changed: the configuration does not say which skills {target} gets. This \
         computer has no profile in it, and {why} run the same command again"
    );
    refuse(ErrorCode::InvalidValue, message)
}

/// `None` if the pairing that both have allows all of this and works.
fn pairing(
    root: &Path,
    plan: &Plan,
    products: BTreeMap<ProductId, String>,
    instructions: BTreeMap<ProductId, String>,
) -> Result<Option<Pairing>, Error> {
    let there = &plan.seen.present;
    let ours = remote::enrolled(root, &plan.target);
    let ours = ours.filter(|ours| *there == Present::Pairing(ours.pairing.clone()));
    let is_again = ours.is_some();
    let new = match &ours {
        Some(ours) => {
            let news = |wanted: &BTreeMap<ProductId, String>, had: &BTreeMap<ProductId, String>| {
                let wanted = wanted
                    .iter()
                    .filter(|(name, path)| had.get(*name) != Some(*path));
                wanted
                    .map(|(name, path)| (name.clone(), path.clone()))
                    .collect()
            };
            let changes = Change::ALL
                .into_iter()
                .filter(|change| !ours.changes.contains(change));
            Rights {
                products: news(&products, &ours.products),
                instructions: news(&instructions, &ours.instructions),
                changes: changes.collect(),
            }
        }
        None => Rights {
            products: products.clone(),
            instructions: instructions.clone(),
            changes: Change::ALL.to_vec(),
        },
    };
    if ours.is_some_and(|ours| ours.products == products)
        && new == Rights::default()
        // A Fleet that is missing or older has to come first.
        && (plan.copy.is_some() || remote::knows(root, &plan.desired, &plan.target)?)
    {
        return Ok(None);
    }
    Ok(Some(Pairing {
        invitation: Invitation {
            target: plan.target.clone(),
            owner: plan.desired.owner.clone(),
            products,
            instructions,
            changes: Change::ALL.to_vec(),
            replaces: there.clone(),
            machine: plan.seen.machine.clone(),
        },
        new,
        is_again,
    }))
}

impl Plan {
    /// Whether nothing is missing.
    pub fn is_done(&self) -> bool {
        self.copy.is_none() && self.pairing.is_none() && self.draft.is_none()
    }

    /// Whether Fleet has to come there, and the version that it replaces.
    pub fn installs(&self) -> Option<Option<&str>> {
        self.copy.as_ref().map(|_| match &self.seen.program {
            Program::Fleet(Some(version)) => Some(version.program.as_str()),
            _ => None,
        })
    }

    /// The new lines in the configuration.
    pub fn lines(&self) -> Option<&str> {
        self.draft.as_ref().map(|draft| draft.lines.as_str())
    }

    /// All that a yes to this is for. A text for people leaves some of it out.
    pub fn whole(&self) -> impl Serialize {
        let (seen, target) = (&self.seen, &self.desired.targets[&self.target]);
        (
            (&self.target, &self.route, target.platform.name()),
            &self.goods,
            (&seen.machine, &seen.facts, &seen.path, &seen.program),
            &self.copy,
            (&seen.identity, &seen.controller),
            self.pairing.as_ref().map(|pairing| &pairing.invitation),
            (self.is_new, self.draft.is_some()),
        )
    }

    /// Does what is missing. Every error says what is there then, and how to go on if it can.
    pub fn carry_out(&self, root: &Path, location: &Location) -> Result<Vec<Step>, Failure> {
        let id = &self.target;
        let stopped = |e: Error, state: &str| {
            let message = format!("{e}. {state}{}", onward(e.code));
            Error::new(e.code, message)
        };
        let now = || match &self.draft {
            Some(draft) => {
                draft.is_current()?;
                self.is_right(location, draft.read_again().as_ref())
            }
            None => self.is_right(location, load(location).desired.as_ref()),
        };
        let unchanged = |e: Error| Failure::told(stopped(e, "Nothing was changed."));
        now().map_err(unchanged)?;
        if self.pairing.is_some() {
            remote::can_accept(root, &self.desired, id).map_err(unchanged)?;
        }
        // The same command does what is still to be done.
        let changing = |e| Failure::resumable(e, Began::Unknown);
        let mut steps = Vec::new();
        if let Some(copy) = &self.copy {
            let put = copy.put(Way::of(&self.route), &self.seen);
            put.map_err(|e| match e.code {
                ErrorCode::WrongTarget => unchanged(e),
                _ => changing(stopped(
                    e,
                    "Fleet there is as it was before, or it is the new one, and never a part of \
                     it.",
                )),
            })?;
            steps.push(Step::Installed);
        }
        if let Some(pairing) = &self.pairing {
            let invited = self.invite(&pairing.invitation).map_err(|e| {
                let state = match e.code {
                    ErrorCode::WrongTarget => "No pairing was changed.",
                    _ => {
                        "No pairing was changed. An offer that nobody can use can be left there, \
                         for ten minutes."
                    }
                };
                changing(stopped(e, state))
            })?;
            remote::accept(root, &self.desired, id, &invited.code, LIMIT).map_err(|e| {
                let state = "Whether the pairing is there now is not certain, and one from before \
                             can have ended.";
                changing(stopped(e, state))
            })?;
            steps.push(Step::Paired);
        }
        if let Some(draft) = &self.draft {
            // Once more, because from then on every sync places it.
            let saved = now().and_then(|()| draft.save());
            saved.map_err(|e| {
                let state = match e.code {
                    ErrorCode::NotDurable => {
                        format!("The pairing with {id} is right, and {id} is in the configuration.")
                    }
                    _ => format!("The pairing with {id} is right, and the configuration is not."),
                };
                changing(stopped(e, &state))
            })?;
            steps.push(Step::Configured);
        }
        Ok(steps)
    }

    /// An error if something else would be placed there now than what the list had.
    fn is_right(&self, location: &Location, desired: Option<&Desired>) -> Result<(), Error> {
        let now = desired.map(|desired| Goods::of(location, desired, &self.target));
        if matches!(now, Some(Ok(now)) if now == self.goods) {
            return Ok(());
        }
        let message = format!(
            "the skills or instructions for {} changed after the list was made",
            self.target
        );
        refuse(ErrorCode::Busy, message)
    }

    /// Brings the lock file in line with the skills of the list and no others. An error if
    /// something else would be placed than what the list had.
    pub fn pin(&self, location: &Location) -> Result<Pinned, Error> {
        self.is_right(location, load(location).desired.as_ref())?;
        let scope = Scope {
            only: Some(&self.goods.trees()),
            ..Scope::default()
        };
        let pinned = pin_only(location, scope)?;
        // Another program can have been quick.
        self.is_right(location, pinned.checked.desired.as_ref())?;
        Ok(pinned)
    }

    /// Lets the other computer make an offer. Whoever can log in there can do everything
    /// that this offer allows already. The code is only in this answer, and no error may
    /// have a part of that.
    fn invite(&self, invitation: &Invitation) -> Result<Invited, Error> {
        let mut line = encode(invitation)?;
        line.push(b'\n');
        let there = format!("{} pair invite --json", self.route.fleet);
        let invited = ssh::ask(Way::of(&self.route), &there, &line, LIMIT, invited)?;
        // Before the code is used, because that ends the pairing of before.
        let wanted = &self.desired.targets[&self.target];
        let offered = &invited.enrolment;
        offered.check(&self.target, &self.desired.owner, wanted)?;
        for (name, file) in &invitation.instructions {
            offered.check_instructions(name, file)?;
        }
        Ok(invited)
    }
}

fn invited(answer: &[u8]) -> Result<Invited, Error> {
    // A login script can print a text first, also without a new line after it.
    let start = b"{\"data\":";
    let mut parts = answer.windows(start.len());
    let at = parts.position(|part| part == start);
    let rest = &answer[at.unwrap_or(answer.len())..];
    let document = rest.split(|b| *b == b'\n').next().unwrap_or_default();
    if let Ok(invited) = decode(document) {
        return Ok(invited);
    }
    Err(match decode::<Failure>(document) {
        Ok(Failure { error: e, .. }) => Error::new(e.code, format!("the computer there says: {e}")),
        Err(_) => {
            let message = "Fleet there does not make an offer. The key can be limited to one \
                           command there, or that Fleet is another one than this";
            Error::new(ErrorCode::InvalidMessage, message)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_comes_from_the_first_part_of_the_host() {
        let name = |host| named_after(host).map(String::from).ok();
        for (host, expected) in [
            ("laptop", Some("laptop")),
            ("alice@Alices-MacBook.example.com", Some("alices-macbook")),
            ("Alices_Mac--Book.", Some("alices-mac-book")),
            ("alice@192.0.2.7", None),
            ("__", None),
        ] {
            assert_eq!(name(host).as_deref(), expected, "{host}");
        }
    }

    #[test]
    fn people_only_hear_to_repeat_what_can_be_repeated() {
        for (code, name, _) in crate::error::CODES {
            let failure = Failure::resumable(Error::new(code, "why"), Began::Unknown);
            let is_told = onward(code).contains("same command again");
            assert_eq!(is_told, failure.action.unwrap().can_repeat, "{name}");
        }
    }

    #[test]
    fn only_a_version_that_can_be_compared_is_older() {
        for (version, than, expected) in [
            ("0.1.0", "0.2.0", true),
            ("0.9.0", "0.10.0", true),
            ("0.2.0", "0.2.0", false),
            ("1.0.0", "0.9.9", false),
            ("0.1.0-dev", "0.2.0", false),
            ("", "0.2.0", false),
        ] {
            assert_eq!(is_older(version, than), expected, "{version} {than}");
        }
    }
}
