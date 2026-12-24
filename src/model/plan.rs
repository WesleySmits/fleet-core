//! What a plan says, and whether one can be made. `docs/plan.md` explains the
//! rules for people.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{
    Desired, Digest, InstanceId, LinkName, Millis, OwnerId, Package, PackageName, ProductId, RunId,
    Target, TargetId,
};
use crate::contract::{self, Message, Version};
use crate::error::{Error, ErrorCode};

/// How long a plan can be carried out after it was made.
pub const PLAN_MS: Millis = 15 * 60_000;

/// Which target this installation of Fleet is, and whose. Made once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub target: TargetId,
    pub owner: OwnerId,
    pub instance: InstanceId,
}

impl Message for Identity {
    const SCHEMA: &'static str = "fleet.identity";
}

impl Identity {
    pub fn target(&self) -> Target {
        Target {
            id: self.target.clone(),
            instance: self.instance.clone(),
        }
    }

    /// Without this, a plan for one computer could be carried out on another.
    pub fn check(&self, target: &TargetId, owner: &OwnerId) -> Result<(), Error> {
        if self.target != *target {
            let message = format!("this computer is {}, not {target}", self.target);
            return Err(Error::new(ErrorCode::WrongTarget, message));
        }
        if self.owner != *owner {
            let message = format!("this computer belongs to {}, not {owner}", self.owner);
            return Err(Error::new(ErrorCode::ForeignOwner, message));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum PlanAction {
    Install,
    /// Takes one skill away and leaves what it requires.
    Remove,
    /// Undoes an earlier run.
    Rollback {
        reverses: RunId,
    },
}

/// A folder at one moment. Another folder that takes its place has another
/// device or inode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folder {
    /// Absolute and without symbolic links.
    pub path: String,
    pub device: u64,
    pub inode: u64,
}

impl Folder {
    pub fn at(&self, name: &LinkName) -> String {
        format!("{}/{name}", self.path)
    }
}

/// One link in the folder. A tree stands for a link to exactly
/// [`release_path`], `None` for no link, or for the link in `foreign`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkChange {
    pub name: LinkName,
    pub before: Option<Digest>,
    pub after: Option<Digest>,
    /// The text of a link that Fleet did not make, in the place of the side without a
    /// tree: Fleet takes it over, or puts it back. It is left out if there is none, so
    /// that a plan from before this existed keeps its digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign: Option<String>,
}

impl LinkChange {
    /// What undoes it.
    pub fn reversed(&self) -> Self {
        Self {
            name: self.name.clone(),
            before: self.after.clone(),
            after: self.before.clone(),
            foreign: self.foreign.clone(),
        }
    }

    /// The text of the link before and after, `None` for no link.
    pub fn texts(&self, releases: &str) -> [Option<String>; 2] {
        [&self.before, &self.after].map(|tree| match tree {
            Some(tree) => Some(release_path(releases, tree)),
            None => self.foreign.clone(),
        })
    }

    /// The link that Fleet did not make, if this takes it away.
    pub fn taken(&self) -> Option<&str> {
        self.foreign.as_deref().filter(|_| self.before.is_none())
    }
}

/// A link that is right already.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntactLink {
    pub name: LinkName,
    pub tree: Digest,
}

/// Everything that approval covers. The same input gives the same digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanBody {
    pub action: PlanAction,
    pub owner: OwnerId,
    pub target: Target,
    pub product: ProductId,
    /// What was asked for. It can be right already, while something that it
    /// requires is not.
    pub skill: PackageName,
    /// Of the configuration and lock file.
    pub config: Digest,
    pub lock: Digest,
    pub folder: Folder,
    /// The absolute path of the folder with all releases.
    pub releases: String,
    /// In this order: a package comes after what it requires. A rollback goes the
    /// other way.
    pub changes: Vec<LinkChange>,
    /// What else has to be there: the rest of what was asked for, or what a
    /// package that comes back requires. The plan is only right as long as these
    /// links are.
    pub relies_on: Vec<IntactLink>,
    /// What each tree in `changes`, before or after, consists of.
    pub packages: Vec<Package>,
}

impl Message for PlanBody {
    const SCHEMA: &'static str = "fleet.plan-body";
    /// 1.1 added `foreign` to a change.
    const VERSION: Version = Version { major: 1, minor: 1 };
}

impl PlanBody {
    /// The package behind one side of a change. The name counts too, because
    /// two packages can have the same files.
    pub fn package(&self, name: &LinkName, tree: &Digest) -> Option<&Package> {
        let mut packages = self.packages.iter();
        packages.find(|p| p.name.link_name() == name.as_str() && p.tree == *tree)
    }

    /// The packages that the new links lead to.
    pub fn arriving(&self) -> impl Iterator<Item = &Package> {
        let after = |change: &LinkChange| self.package(&change.name, change.after.as_ref()?);
        self.changes.iter().filter_map(after)
    }
}

/// A plan as it is stored: the body, and what may differ between two plans for
/// the same thing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub run: RunId,
    pub created_at_ms: Millis,
    /// Private, so that nobody can use it without the check in
    /// [`Plan::valid_until`].
    expires_at_ms: Millis,
    /// Of the body.
    pub digest: Digest,
    /// The absolute folder of the lock file. Package sources are relative to it.
    /// `None` if the files have to come from a controller.
    pub sources: Option<String>,
    pub body: PlanBody,
}

impl Message for Plan {
    const SCHEMA: &'static str = "fleet.plan";
    /// 1.1 added `foreign` to a change.
    const VERSION: Version = Version { major: 1, minor: 1 };
}

impl Plan {
    pub fn new(
        run: RunId,
        now: Millis,
        sources: Option<String>,
        body: PlanBody,
    ) -> Result<Self, Error> {
        Ok(Self {
            run,
            created_at_ms: now,
            expires_at_ms: now.saturating_add(PLAN_MS),
            digest: contract::digest(&body)?,
            sources,
            body,
        })
    }

    /// Refuses a plan that was changed after it was made, that was stored under
    /// the ID of another run, or that another installation made. It says nothing
    /// about whether the plan can still be carried out.
    pub fn check(&self, run: &RunId, identity: &Identity, now: Millis) -> Result<(), Error> {
        let damaged = |why| {
            let message = format!("the plan of run {run} {why}");
            Err(Error::new(ErrorCode::DamagedPlan, message))
        };
        let lasts = self.expires_at_ms.checked_sub(self.created_at_ms);
        if self.run != *run
            || lasts.is_none_or(|ms| ms > PLAN_MS)
            || self.digest != contract::digest(&self.body)?
        {
            return damaged("was changed after it was made");
        }
        let target = &self.body.target;
        identity.check(&target.id, &self.body.owner)?;
        if target.instance != identity.instance {
            let message = format!("the plan of run {run} is for another installation of Fleet");
            return Err(Error::new(ErrorCode::WrongTarget, message));
        }
        if self.created_at_ms > now {
            return damaged("was made later than it is now; check the clock");
        }
        Ok(())
    }

    /// Until when the plan can be carried out. An error if that has passed.
    pub fn valid_until(&self, now: Millis) -> Result<Millis, Error> {
        if now < self.expires_at_ms {
            return Ok(self.expires_at_ms);
        }
        let message = format!("the plan of run {} has expired; make a new one", self.run);
        Err(Error::new(ErrorCode::ExpiredPlan, message))
    }
}

/// Who manages the link at one path. Written when a run commits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerRecord {
    /// The absolute path of the link.
    pub path: String,
    pub owner: OwnerId,
    pub target: Target,
    /// The run that last wrote the link.
    pub run: RunId,
    pub package: Package,
}

impl Message for OwnerRecord {
    const SCHEMA: &'static str = "fleet.owner-record";
}

/// The text of a link to a release. Fleet recognizes its links by this exact
/// text.
pub fn release_path(releases: &str, tree: &Digest) -> String {
    format!("{releases}/{}", tree.hex())
}

/// Whether a text goes through a release, as the links of any installation of Fleet do.
fn leads_to_a_release(to: &str) -> bool {
    // A Mac finds a folder in capitals too.
    let to = to.to_ascii_lowercase();
    let is_tree = |name: &str| format!("sha256:{name}").parse::<Digest>().is_ok();
    let parts = Path::new(&to).components().map(|part| part.as_os_str());
    let next = parts.clone().skip(1).filter_map(OsStr::to_str);
    parts
        .zip(next)
        .any(|(folder, name)| folder == "releases" && is_tree(name))
}

/// What is on disk for one plan or question. Nothing in it was judged yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observed {
    /// The skills folder, or why Fleet cannot use it.
    pub folder: Result<Folder, Refusal>,
    pub releases: String,
    /// Empty if the folder cannot be used.
    pub links: BTreeMap<LinkName, ObservedLink>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedLink {
    pub place: Place,
    /// An error if there is a record that cannot be used.
    pub recorded: Result<Option<Recorded>, Error>,
    /// Why the release that the lock file asks for cannot be used as it is on
    /// disk. One that is not there yet is no problem.
    pub blocked: Option<Error>,
}

/// What Fleet last did at one path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub record: OwnerRecord,
    /// Whether the release that the record names is intact.
    pub release: Result<(), Error>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Absent,
    File,
    Folder,
    /// Such as a socket.
    Other,
    /// The text of the link, whatever it leads to.
    Link(String),
}

/// Why nothing can be done at one path. It was left alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refusal {
    pub path: String,
    pub reason: Error,
}

impl Observed {
    /// The text of a link that Fleet did not make and could take over, or `None` if there
    /// is no such link. An error says why it has to be left alone.
    pub fn foreign(&self, name: &LinkName, identity: &Identity) -> Result<Option<&str>, Error> {
        let Some(link) = self.links.get(name).filter(|link| self.is_foreign(link)) else {
            return Ok(None);
        };
        self.known(name, link, identity)?;
        match &link.place {
            // It has to be possible to put back the same.
            Place::Link(to) if to.contains(char::REPLACEMENT_CHARACTER) => {
                let message = "a link that Fleet did not make leads to a path that is not UTF-8";
                Err(Error::new(ErrorCode::NotManaged, message))
            }
            Place::Link(to) if leads_to_a_release(to) => {
                let message = format!(
                    "the link leads to {to:?}, which looks like a release of another \
                     installation of Fleet"
                );
                Err(Error::new(ErrorCode::ForeignOwner, message))
            }
            Place::Link(to) => Ok(Some(to)),
            _ => Ok(None),
        }
    }

    /// Whether there is something that is no link to a release of ours.
    fn is_others(&self, name: &LinkName) -> bool {
        let is_others = |link: &ObservedLink| match &link.place {
            Place::Absent => false,
            Place::Link(_) => self.is_foreign(link),
            _ => true,
        };
        self.links.get(name).is_some_and(is_others)
    }

    /// The packages that Fleet installed here, by the name of their link. One of which
    /// the files were edited counts too: it is still in use.
    pub(super) fn installed(&self) -> impl Iterator<Item = (&LinkName, &Package)> {
        self.links.iter().filter_map(|(name, link)| {
            let package = &link.recorded.as_ref().ok()?.as_ref()?.record.package;
            let text = release_path(&self.releases, &package.tree);
            let is_there = link.place == Place::Link(text) && package.name.link() == *name;
            is_there.then_some((name, package))
        })
    }

    fn is_foreign(&self, link: &ObservedLink) -> bool {
        matches!(&link.place, Place::Link(to) if !to.starts_with(&format!("{}/", self.releases)))
    }

    /// What Fleet knows about this path, if that is about a link of ours.
    fn known<'a>(
        &self,
        name: &LinkName,
        link: &'a ObservedLink,
        identity: &Identity,
    ) -> Result<Option<&'a Recorded>, Error> {
        let unknown = |why: &str| Err(Error::new(ErrorCode::NotManaged, why));
        let folder = self.folder.as_ref().map_err(|e| e.reason.clone())?;
        let recorded = link.recorded.as_ref().map_err(Error::clone)?.as_ref();
        let Some(Recorded { record, .. }) = recorded else {
            return Ok(None);
        };
        if record.owner != identity.owner || record.target != identity.target() {
            let by = &record.target;
            let message = format!(
                "it is managed for {} by the installation {} of {}",
                record.owner, by.instance, by.id
            );
            return Err(Error::new(ErrorCode::ForeignOwner, message));
        }
        if record.path != folder.at(name) {
            return unknown("Fleet's record of it is about another path");
        }
        if record.package.name.link() != *name {
            return unknown("Fleet's record of it is about a skill with another name");
        }
        Ok(recorded)
    }

    /// The record of a link that is provably ours, or `None` if the name is
    /// free. An error says why the name has to be left alone.
    pub fn managed(
        &self,
        name: &LinkName,
        identity: &Identity,
    ) -> Result<Option<&OwnerRecord>, Error> {
        let unknown = |why: &str| Err(Error::new(ErrorCode::NotManaged, why));
        self.folder.as_ref().map_err(|e| e.reason.clone())?;
        let not_looked = || Error::new(ErrorCode::Internal, "nobody looked what is there");
        let link = self.links.get(name).ok_or_else(not_looked)?;
        let to = match &link.place {
            Place::Absent => None,
            Place::File => return unknown("a file that Fleet did not make is in the way"),
            Place::Folder => return unknown("a folder that Fleet did not make is in the way"),
            Place::Other => return unknown("something that Fleet did not make is in the way"),
            Place::Link(to) if self.is_foreign(link) => {
                return unknown(&format!("a link that Fleet did not make leads to {to:?}"));
            }
            Place::Link(to) => Some(to),
        };
        match (to, self.known(name, link, identity)?) {
            // With a record, somebody removed the link. The name is free.
            (None, _) => Ok(None),
            (Some(_), None) => unknown("it leads to a release, but Fleet has no record of it"),
            (Some(to), Some(Recorded { record, release })) => {
                if *to != release_path(&self.releases, &record.package.tree) {
                    return unknown("it leads to another release than Fleet put there");
                }
                release.clone().map(|()| Some(record))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Everything is as it was asked for. Holds the packages whose files were
    /// installed under another name, version or license.
    Unchanged(Vec<Package>),
    /// Every reason. One is enough to change nothing at all.
    Refused(Vec<Refusal>),
    Change(Box<PlanBody>),
}

/// What has to change to install one skill, or why that cannot be done. A link that
/// Fleet did not make is only replaced if `take_over`.
pub fn decide(
    desired: &Desired,
    identity: &Identity,
    product: &ProductId,
    skill: &PackageName,
    observed: &Observed,
    take_over: bool,
) -> Result<Decision, Error> {
    let folder = match &observed.folder {
        Ok(folder) => folder,
        Err(refusal) => return Ok(Decision::Refused(vec![refusal.clone()])),
    };
    let (mut changes, mut packages, mut refused) = (Vec::new(), Vec::new(), Vec::new());
    let (mut relies_on, mut installed_as) = (Vec::new(), Vec::new());
    for package in desired.closure(skill)? {
        let name = package.name.link();
        let foreign = match take_over {
            true => observed.foreign(&name, identity),
            false => Ok(None),
        };
        let found = foreign.and_then(|foreign| match foreign {
            Some(_) => Ok((None, foreign)),
            None => match observed.managed(&name, identity) {
                Err(e) if matches!(observed.foreign(&name, identity), Ok(Some(_))) => {
                    let message = format!("{e}; 'fleet sync --take-over' replaces it");
                    Err(Error::new(e.code, message))
                }
                managed => Ok((managed?, None)),
            },
        });
        let (before, foreign) = match found {
            Ok((record, foreign)) => (record.map(|record| &record.package), foreign),
            Err(reason) => {
                let path = folder.at(&name);
                refused.push(Refusal { path, reason });
                continue;
            }
        };
        if let Some(before) = before.filter(|before| before.tree == package.tree) {
            let label = |p: &Package| (p.name.clone(), p.version.clone(), p.license.clone());
            if label(before) != label(package) {
                installed_as.push(before.clone());
            }
            let tree = package.tree.clone();
            relies_on.push(IntactLink { name, tree });
            continue;
        }
        if let Some(reason) = &observed.links[&name].blocked {
            refused.push(Refusal {
                path: release_path(&observed.releases, &package.tree),
                reason: reason.clone(),
            });
            continue;
        }
        changes.push(LinkChange {
            name,
            before: before.map(|before| before.tree.clone()),
            after: Some(package.tree.clone()),
            foreign: foreign.map(Into::into),
        });
        packages.extend(before.cloned().map(Package::sorted));
        packages.push(package.clone().sorted());
    }
    if !refused.is_empty() {
        return Ok(Decision::Refused(refused));
    }
    if changes.is_empty() {
        return Ok(Decision::Unchanged(installed_as));
    }
    Ok(Decision::Change(Box::new(PlanBody {
        action: PlanAction::Install,
        owner: identity.owner.clone(),
        target: identity.target(),
        product: product.clone(),
        skill: skill.clone(),
        config: desired.config.clone(),
        lock: desired.lock.clone(),
        folder: folder.clone(),
        releases: observed.releases.clone(),
        changes,
        relies_on,
        packages,
    })))
}

/// What has to change to remove one skill that Fleet installed, or why that cannot be
/// done. `observed` has every link in the folder that Fleet has a record of. `files` are
/// the digests of the configuration and its lock file.
pub fn decide_removal(
    identity: &Identity,
    product: &ProductId,
    skill: &PackageName,
    files: [&Digest; 2],
    observed: &Observed,
) -> Decision {
    let folder = match &observed.folder {
        Ok(folder) => folder,
        Err(refusal) => return Decision::Refused(vec![refusal.clone()]),
    };
    let name = skill.link();
    let refuse = |reason| {
        let path = folder.at(&name);
        Decision::Refused(vec![Refusal { path, reason }])
    };
    let package = match observed.managed(&name, identity) {
        Ok(Some(record)) if record.package.name == *skill => &record.package,
        Ok(_) => return Decision::Unchanged(Vec::new()),
        Err(_) if observed.is_others(&name) => {
            let message = "Fleet did not make this, so it stays";
            return refuse(Error::new(ErrorCode::NotManaged, message));
        }
        Err(reason) => return refuse(reason),
    };
    let others = observed.installed().filter(|(link, _)| **link != name);
    let needs_it = others.filter(|(_, other)| other.requires.contains(skill));
    let needs_it: Vec<_> = needs_it.map(|(_, other)| other.name.as_str()).collect();
    if !needs_it.is_empty() {
        let message = format!("{} requires it; remove that first", needs_it.join(" and "));
        return refuse(Error::new(ErrorCode::StillRequired, message));
    }
    let [config, lock] = files.map(Clone::clone);
    Decision::Change(Box::new(PlanBody {
        action: PlanAction::Remove,
        owner: identity.owner.clone(),
        target: identity.target(),
        product: product.clone(),
        skill: skill.clone(),
        config,
        lock,
        folder: folder.clone(),
        releases: observed.releases.clone(),
        changes: vec![LinkChange {
            name,
            before: Some(package.tree.clone()),
            after: None,
            foreign: None,
        }],
        relies_on: Vec::new(),
        packages: vec![package.clone().sorted()],
    }))
}
