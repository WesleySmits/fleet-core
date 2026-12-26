//! Finds the skills and the general instructions that the AI tools on this computer have
//! already, and puts them in the configuration, so that nobody has to write one. It never
//! chooses between two versions of a skill. `docs/share.md` says what a user can rely on.

mod find;
mod own;
mod texts;
mod write;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use self::find::Copy;
use self::texts::Texts;
pub use self::texts::{Common, NewText};
pub use self::write::write;
use crate::config::{self, Change, Checked, Line, Location, PinnedPackage, Scope, Setting};
use crate::contract::Message;
use crate::error::{Error, ErrorCode, quoted};
use crate::model::{
    Decision, Desired, DesiredTarget, Digest, Identity, LinkName, Millis, OwnerId, Package,
    PackageFile, PackageName, Plan, Platform, ProductId, Refusal, ResourceKind, RunId, TakeOver,
    TargetId, decide, fitting, reserved, split, tree_digest,
};
use crate::pair;
use crate::plan::{self, SourcePlaces, any_of, is_here, observe, read_identity, real_root};
use crate::remote::system_name;
use crate::store::Store;
use crate::sync::{Goal, Synced};
use crate::version::platform;

/// The profile of a new configuration.
const PROFILE: &str = "shared";

/// Where to look.
#[derive(Clone, Copy)]
pub struct Here<'a> {
    /// The state folder.
    pub root: &'a Path,
    pub location: &'a Location,
    /// Looks up an environment variable.
    pub env: &'a dyn Fn(&str) -> Option<OsString>,
    /// New skills that the owner does not want to share this time, with or without the
    /// owner in front.
    pub without: &'a [String],
}

impl Here<'_> {
    fn home(&self) -> Result<PathBuf, Error> {
        let home = (self.env)("HOME").map(PathBuf::from);
        home.filter(|home| home.is_absolute()).ok_or_else(|| {
            let message = "HOME has to be the absolute path of your home folder";
            Error::new(ErrorCode::Usage, message)
        })
    }
}

pub enum Look {
    /// The configuration that is there has problems.
    Broken(Box<Checked>),
    Found(Box<Found>),
}

/// Everything that one `fleet share` would do. Two looks with the same answer are equal,
/// also in what is in each file, so a yes to the one counts for the other.
#[derive(Clone, PartialEq, Serialize)]
pub struct Found {
    /// The full path of the configuration.
    pub config: String,
    pub is_new: bool,
    /// What this computer is called in it.
    pub target: TargetId,
    pub tools: Vec<Tool>,
    /// Skills that the profile does not have yet.
    pub skills: Vec<Skill>,
    /// The older text of Fleet's own skill, if this program has a newer one.
    pub old_skill: Option<String>,
    /// Texts for the tools that have no instructions in the configuration yet.
    pub texts: Vec<NewText>,
    pub common_text: Common,
    /// The tools that get none, because the others do not all have the same.
    pub without_text: Vec<ProductId>,
    /// The digest of the instructions for each tool that gets them now.
    pub text_digests: BTreeMap<ProductId, Digest>,
    /// What the configuration asks for already, but what is not there.
    pub waiting: Vec<Waiting>,
    /// What these skills require and what is not in the configuration for this computer. It is
    /// placed too.
    pub required: BTreeSet<PackageName>,
    pub left_alone: Vec<LeftAlone>,
    /// Other computers with the same profile, which get the new skills too.
    pub others: Vec<TargetId>,
    /// All that is placed, and nothing else is.
    pub goals: BTreeSet<Goal>,
    /// All that is pinned, with the digest of its files, and nothing else is.
    pub pins: BTreeMap<PackageName, Digest>,
    /// Which of these have to change in the lock file, without the new skills.
    pub repinned: Vec<PackageName>,
    /// Whether the configuration asks for more than this. That is for `fleet sync`.
    pub has_more: bool,
    /// A run that stopped halfway and has to be finished first.
    pub halfway: Option<RunId>,
    pub edit: Edit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub name: ProductId,
    /// The full path of its skills folder.
    pub skills: String,
    /// Whether the configuration does not have it yet.
    pub is_new: bool,
    /// Whether Fleet has to make that folder.
    pub is_missing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    pub name: PackageName,
    /// The full paths where it is now. None for the one that comes with Fleet.
    pub from: Vec<String>,
    /// The tools that have it already, and those that get it.
    pub had_by: Vec<ProductId>,
    pub new_for: Vec<ProductId>,
    pub files: Vec<PackageFile>,
    /// Where it really is, for each link that leads to another place than these. Edits there
    /// do not count any more.
    pub links: Vec<String>,
    /// Whether the folder of the configuration has exactly these files already.
    pub is_copied: bool,
}

/// The general instructions for one or more tools. What they say is not in any answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedText {
    /// The files next to the configuration that make up this text.
    pub parts: Vec<String>,
    /// The full paths where it is now.
    pub from: Vec<String>,
    /// Where it really is, for each link that leads to another file than these. Edits there
    /// do not count any more.
    pub links: Vec<String>,
    /// The tools that have it already, and those that get it.
    pub had_by: Vec<ProductId>,
    pub new_for: Vec<ProductId>,
    /// The full paths where Fleet makes a file for these.
    pub to: Vec<String>,
    /// Whether it takes in another file with an `@`, which not every tool does.
    pub has_import: bool,
    pub sha256: Digest,
    pub size: u64,
    /// Whether these files are there already.
    pub is_copied: bool,
}

/// Something that is not shared, or not where the configuration wants it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeftAlone {
    /// A name from the disk, which can hold any character.
    pub what: String,
    pub paths: Vec<String>,
    pub reason: Error,
}

/// What happens to the text of the configuration.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Edit {
    Nothing,
    Write {
        old: Option<String>,
        new: String,
    },
    /// The lines that somebody has to add, because Fleet cannot do that safely.
    ByHand(String),
}

/// The answer to `fleet share`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shared {
    /// The full path of the configuration.
    pub config: String,
    /// Empty if there is no AI tool that Fleet knows.
    pub tools: Vec<Tool>,
    /// Those that were not in the profile yet.
    pub skills: Vec<Skill>,
    /// Whether Fleet's own skill gets a newer text.
    pub updates_own_skill: bool,
    /// Those for tools that had none in the configuration yet.
    pub instructions: Vec<SharedText>,
    pub left_alone: Vec<LeftAlone>,
    /// Whether the configuration asks for more than this, which `fleet sync` places.
    pub has_more: bool,
    /// The lines that somebody has to add to the configuration, because Fleet cannot do
    /// that safely. Then nothing was changed.
    pub add_by_hand: Option<String>,
    /// What was placed. `None` if nothing was changed.
    pub sync: Option<Synced>,
}

impl Message for Shared {
    const SCHEMA: &'static str = "fleet.share";
}

/// The answer to `fleet share --review`: what it found, and what somebody has to decide.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareReview {
    pub share: Shared,
    /// `None` if there is nothing to say yes to.
    pub question: Option<String>,
    /// What `--yes` needs, only after a person said yes to exactly this question.
    pub approval_code: Option<String>,
}

impl Message for ShareReview {
    const SCHEMA: &'static str = "fleet.share-review";
}

impl Found {
    /// Whether there is anything to say yes to.
    pub fn has_news(&self) -> bool {
        let has_new_tool = !self.is_new && self.tools.iter().any(|tool| tool.is_new);
        let has_new_text = !self.texts.is_empty();
        let is_empty = self.skills.is_empty() && self.waiting.is_empty();
        !is_empty || has_new_text || has_new_tool || self.halfway.is_some()
    }

    pub fn answer(self, sync: Option<Synced>) -> Shared {
        Shared {
            config: self.config,
            tools: self.tools,
            skills: self.skills,
            updates_own_skill: self.old_skill.is_some(),
            instructions: self.texts.into_iter().map(|text| text.shown).collect(),
            left_alone: self.left_alone,
            has_more: self.has_more,
            add_by_hand: match self.edit {
                Edit::ByHand(lines) => Some(lines),
                _ => None,
            },
            sync,
        }
    }
}

/// The folders that would show that a known AI tool is here, with its name.
pub fn known(here: &Here) -> Result<Vec<(&'static str, PathBuf)>, Error> {
    let looked = find::looked(here)?.into_iter();
    Ok(looked.map(|(known, folder)| (known.name, folder)).collect())
}

/// Looks and changes nothing.
pub fn look(here: &Here) -> Result<Look, Error> {
    let store = Store::open_existing(here.root)?;
    let known = store.as_ref().map(read_identity).transpose()?.flatten();
    let (old, desired, changed) = match config::current(here.location)? {
        None => (None, nothing_yet(here, known.as_ref())?, Vec::new()),
        Some((text, pinned)) => match pinned.checked.desired {
            None => return Ok(Look::Broken(pinned.checked.into())),
            Some(desired) => (Some(text), desired, pinned.packages),
        },
    };
    let mut base = Base::new(here, desired, old.as_deref(), known.as_ref())?;
    let (tools, mut left_alone) = find::tools(here, base.target())?;
    let folders = tools.iter().map(|t| (t.name.clone(), t.skills.clone()));
    base.target_mut().products = folders.collect();

    let (mut skills, taken) = base.choose_all(here, &tools, &mut left_alone)?;
    let mut older = own::choose(here, &mut base, &tools, &mut skills, &left_alone)?;
    let now = Now {
        here,
        halfway: Halfway::find(store.as_ref(), known.as_ref())?,
        store: store.as_ref(),
        identity: plan::identity(&base.id, &base.desired.owner, known)?,
        places: SourcePlaces::find(&base.desired, here.location.folder())?,
        releases: real_root(here.root)?.join("releases"),
    };
    let mut waiting = base.waiting(&now, &tools, &taken, &mut skills, &mut left_alone)?;
    let texts = texts::choose(&now, &mut base, &tools, (&mut waiting, &mut left_alone))?;
    Waiting::settle(&mut waiting);
    base.leave_out(here.without, &mut skills, &waiting, &mut left_alone)?;
    left_alone.sort_by(|a, b| a.what.cmp(&b.what));
    let mut edit = base.edit(old.clone(), &tools, &skills, &texts);
    let own = skills.iter().position(|skill| skill.from.is_empty());
    if let (Edit::ByHand(_), Some(own)) = (&edit, own) {
        // Nobody can copy the one that is in the program.
        base.forget(&skills.remove(own).name);
        edit = base.edit(old, &tools, &skills, &texts);
    }
    let is_own = |name: &PackageName| name.link_name() == own::NAME;
    older.take_if(|_| !waiting.iter().any(|one| is_own(&one.name)));
    // The others get it from 'fleet sync'.
    let has_others = !base.others.is_empty();
    if skills.is_empty() {
        base.others.clear();
    }
    let text_digests = base.text_digests(&texts, &waiting);
    let pins = base.pins(&skills, &waiting, &changed)?;
    let required = base.required(&skills, &waiting)?;
    let required = required.into_keys().cloned().collect();
    let has_more = base.has_more(&changed, &pins) || (older.is_some() && has_others);
    let is_repinned = |one: &PinnedPackage| pins.contains_key(&one.name);
    let repinned = changed.into_iter().filter(is_repinned);
    if let Edit::Write { new, .. } = &edit {
        // Now it still has the older text.
        let mut pins = pins.clone();
        let is_own = |(name, _): &(&PackageName, &mut Digest)| is_own(name);
        if let Some(((_, pin), text)) = pins.iter_mut().find(is_own).zip(older.as_deref()) {
            *pin = tree_digest(&own::files(text)?)?;
        }
        base.check(here, new, &pins, (&skills, &texts))?;
    }
    let found = Found {
        config: here.location.path.clone(),
        is_new: base.is_new,
        target: base.id.clone(),
        goals: base.goals(&tools, &skills, &waiting, text_digests.keys())?,
        others: base.others,
        repinned: repinned.map(|one| one.name).collect(),
        pins,
        has_more,
        tools,
        skills,
        old_skill: older,
        texts: texts.new,
        text_digests,
        common_text: texts.common,
        without_text: texts.without,
        waiting,
        required,
        left_alone,
        halfway: now.halfway.run,
        edit,
    };
    if found.has_news() && !matches!(found.edit, Edit::ByHand(_)) {
        let folder = here.location.folder();
        find::can_be_made(folder).map_err(|e| {
            let folder = quoted(&folder.to_string_lossy());
            let message = format!(
                "Fleet cannot put anything in {folder}, the folder of the configuration: {e}"
            );
            Error::new(ErrorCode::NotPermitted, message)
        })?;
    }
    Ok(Look::Found(Box::new(found)))
}

/// Something that the configuration has already, for a tool that does not have it yet.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Waiting {
    pub name: PackageName,
    pub tool: ProductId,
    /// Its place.
    pub at: String,
    /// Where the link leads that is there now. Edits there do not count any more.
    pub link: Option<String>,
}

impl Waiting {
    fn new(name: PackageName, tool: &Tool, at: String, releases: &Path) -> Self {
        let place = Path::new(&at);
        let is_ours = std::fs::read_link(place).is_ok_and(|to| to.starts_with(releases));
        let real = (place.is_symlink() && !is_ours).then(|| std::fs::canonicalize(place).ok());
        Self {
            name,
            tool: tool.name.clone(),
            link: real.flatten().map(|to| to.to_string_lossy().into_owned()),
            at,
        }
    }

    /// Whether these are general instructions. No skill can have their name.
    pub fn is_text(&self) -> bool {
        self.name.link_name() == "instructions"
    }

    /// A link to a place that is replaced with the same is nothing to tell.
    fn settle(all: &mut [Self]) {
        let own = all.iter().filter(|one| !Path::new(&one.at).is_symlink());
        let own =
            own.filter_map(|one| Some((one.name.clone(), std::fs::canonicalize(&one.at).ok()?)));
        let own: Vec<_> = own.collect();
        for one in all {
            let leads = |(name, real): &(PackageName, PathBuf)| {
                *name == one.name && one.link.as_deref().is_some_and(|to| Path::new(to) == real)
            };
            if own.iter().any(leads) {
                one.link = None;
            }
        }
    }
}

/// All refusals of one skill in one folder as one, with the path of the first.
fn together(refusals: &[Refusal]) -> Option<(String, Error)> {
    let path = refusals.first()?.path.clone();
    Some((path, Refusal::together(refusals)?))
}

/// What the owner wants if there is no configuration. An error if another computer
/// decides that.
fn nothing_yet(here: &Here, known: Option<&Identity>) -> Result<Desired, Error> {
    if let Some(name) = pair::controller(here.root)? {
        let message = format!(
            "this computer gets its skills from {name}; run 'fleet share' there. Fleet does not \
             fetch the skills that are only on this one, but you can copy them to {name} by hand"
        );
        return Err(Error::new(ErrorCode::WrongTarget, message));
    }
    let home = here.home()?;
    let names = ["USER", "LOGNAME"].map(|name| (here.env)(name).unwrap_or_default());
    let names = names
        .iter()
        .map(OsString::as_os_str)
        .chain(home.file_name());
    let mut names = names.map(|name| fitting(&name.to_string_lossy()));
    let owner = match known {
        Some(known) => known.owner.clone(),
        None => names
            .find_map(|name| name.parse().ok())
            .map_or_else(|| "owner".parse(), Ok::<OwnerId, _>)?,
    };
    Ok(Desired {
        config: Digest::of(b""),
        lock: Digest::of(b""),
        owner,
        profiles: BTreeMap::new(),
        targets: BTreeMap::new(),
        packages: BTreeMap::new(),
        tools: Vec::new(),
    })
}

/// Names in the folders of these tools that stay as they are.
type Taken = BTreeSet<(ProductId, String)>;

/// What is on this computer at this moment, to compare the wishes with.
struct Now<'a> {
    here: &'a Here<'a>,
    store: Option<&'a Store>,
    identity: Identity,
    halfway: Halfway,
    places: SourcePlaces,
    /// Where the links of Fleet lead.
    releases: PathBuf,
}

/// The configuration as it would be, and what in it is new.
struct Base {
    is_new: bool,
    desired: Desired,
    /// What this computer is called in it.
    id: TargetId,
    is_new_target: bool,
    profile: String,
    /// Whether the target does not have the profile yet.
    is_new_profile: bool,
    others: Vec<TargetId>,
}

impl Base {
    fn new(
        here: &Here,
        mut desired: Desired,
        old: Option<&str>,
        known: Option<&Identity>,
    ) -> Result<Self, Error> {
        let found = this_computer(here.root, &desired)?;
        let is_new_target = found.is_none();
        let id = match found {
            Some(id) => id,
            None => new_target(&mut desired, known)?,
        };
        let text = old.unwrap_or_default();
        let profiles = |id: &TargetId| config::listed(text, &["targets", id.as_str()], "profiles");
        let own = profiles(&id);
        let has_usual = own.iter().any(|name| name == PROFILE);
        let is_new_profile = own.is_empty();
        let profile = match own.into_iter().next() {
            Some(first) if !has_usual => first,
            None => {
                // One with that name can hold what this computer should not get.
                let numbered = (2..).map(|n| format!("{PROFILE}-{n}"));
                let mut names = [PROFILE.to_owned()].into_iter().chain(numbered);
                let is_free = |name: &String| !desired.profiles.contains_key(name);
                names.find(is_free).unwrap_or_default()
            }
            _ => PROFILE.into(),
        };
        let others = desired.targets.iter().filter(|(other, target)| {
            let mut extra = target.extra.values().flatten();
            **other != id
                && (profiles(other).contains(&profile) || extra.any(|name| *name == profile))
        });
        Ok(Self {
            is_new: old.is_none(),
            others: others.map(|(other, _)| other.clone()).collect(),
            desired,
            id,
            is_new_target,
            profile,
            is_new_profile,
        })
    }

    fn target(&self) -> &DesiredTarget {
        &self.desired.targets[&self.id]
    }

    fn target_mut(&mut self) -> &mut DesiredTarget {
        let target = self.desired.targets.get_mut(&self.id);
        target.expect("it was there when this was made")
    }

    /// Adds every skill of these tools that can be shared to what is wanted. Also gives
    /// which places have a name that only looks like that of a skill in the configuration.
    fn choose_all(
        &mut self,
        here: &Here,
        tools: &[Tool],
        left_alone: &mut Vec<LeftAlone>,
    ) -> Result<(Vec<Skill>, Taken), Error> {
        let releases = real_root(here.root)?.join("releases");
        let everywhere = tools.iter().map(|tool| &tool.name);
        let selected = self.desired.selected(self.target(), everywhere);
        let selected: BTreeSet<_> = selected.keys().map(PackageName::link_name).collect();
        let (mut skills, mut taken) = (Vec::new(), BTreeSet::new());
        for (folded, copies) in find::skills(tools, &releases)? {
            let mut names: BTreeSet<_> = copies.iter().map(|copy| copy.name.clone()).collect();
            if selected.contains(&*folded) {
                names.insert(folded.clone());
            }
            let is_disputed = names.len() > 1;
            for name in &names {
                let same = copies.iter().filter(|copy| copy.name == *name);
                let paths: Vec<_> = same.map(|copy| copy.path.clone()).collect();
                let reason = if is_disputed {
                    lookalike(name, &names)
                } else {
                    match self.choose(here, name, &copies, tools) {
                        Ok(None) => continue,
                        Ok(Some(skill)) => {
                            skills.push(skill);
                            continue;
                        }
                        Err(reason) => reason,
                    }
                };
                // That of the configuration can have no place yet.
                if !paths.is_empty() {
                    left_alone.push(LeftAlone {
                        what: name.clone(),
                        paths,
                        reason,
                    });
                }
            }
            if is_disputed {
                let places = copies.into_iter().map(|copy| (copy.tool, folded.clone()));
                taken.extend(places);
            }
        }
        Ok((skills, taken))
    }

    /// Adds a skill that was found to what is wanted. `None` if it is no news, and an
    /// error if it has to be left alone.
    fn choose(
        &mut self,
        here: &Here,
        name: &str,
        copies: &[Copy],
        tools: &[Tool],
    ) -> Result<Option<Skill>, Error> {
        let owner = &self.desired.owner;
        let package_name = format!("{owner}/{name}").parse::<PackageName>();
        let package_name = package_name.map_err(|_| {
            let message = "its name has to be of lowercase letters, digits and single hyphens, \
                           with at most 63 of them";
            Error::new(ErrorCode::InvalidValue, message)
        })?;
        let everywhere = tools.iter().map(|tool| &tool.name);
        let selected = self.desired.selected(self.target(), everywhere);
        if selected.keys().any(|skill| skill.link_name() == name) {
            return Ok(None);
        }
        if package_name == reserved(owner)? {
            return conflict("Fleet uses this name for the general instructions");
        }
        let mut same = None;
        for copy in copies {
            let files = copy.files.as_ref().map_err(Clone::clone)?;
            if *same.get_or_insert(files) != files {
                return conflict(
                    "the tools have different files under this name. Make them the same, or \
                     give one of them another name, and run 'fleet share' again",
                );
            }
        }
        let files = same.cloned().unwrap_or_default();
        self.add(here, package_name, copies, files, tools).map(Some)
    }

    /// Adds a skill with these files to what is wanted.
    fn add(
        &mut self,
        here: &Here,
        package_name: PackageName,
        copies: &[Copy],
        files: Vec<PackageFile>,
        tools: &[Tool],
    ) -> Result<Skill, Error> {
        let name = package_name.link_name();
        let from = copies.iter().map(|copy| copy.path.clone()).collect();
        let had_by: Vec<_> = copies.iter().map(|copy| copy.tool.clone()).collect();
        // A place that is shared as this skill gets the same link itself.
        let is_shared = |link: &Copy| copies.iter().any(|c| !c.is_link && c.real == link.real);
        let links = copies
            .iter()
            .filter(|copy| copy.is_link && !is_shared(copy));
        let links = links.filter_map(|copy| Some(copy.real.as_ref()?.to_string_lossy()));
        let links: BTreeSet<_> = links.map(Cow::into_owned).collect();
        let tree = tree_digest(&files)?;
        let mut pinned = self.desired.packages.values();
        let (package, is_copied) = match pinned.find(|p| p.name.link_name() == name) {
            Some(package) if package.tree == tree => (package.clone(), true),
            Some(other) => {
                let message = format!(
                    "the configuration has other files for it, as {}",
                    other.name
                );
                return conflict(&message);
            }
            None => {
                let package = Package {
                    name: package_name.clone(),
                    kind: ResourceKind::Skill,
                    version: "1".into(),
                    license: "unknown".into(),
                    source: format!("skills/{name}").parse()?,
                    requires: BTreeSet::new(),
                    files: files.clone(),
                    tree,
                };
                let is_copied = is_copied(here.location, &package)?;
                (package, is_copied)
            }
        };
        let name = package.name.clone();
        self.desired.packages.insert(name.clone(), package);
        let profile = self.profile.clone();
        let skills = &mut self.target_mut().skills;
        skills.insert(name.clone(), [profile].into());
        let new_for = tools.iter().map(|tool| tool.name.clone());
        Ok(Skill {
            name,
            from,
            new_for: new_for.filter(|tool| !had_by.contains(tool)).collect(),
            had_by,
            files,
            links: links.into_iter().collect(),
            is_copied,
        })
    }

    /// Which skills of the configuration are not in their place yet. What Fleet cannot
    /// place goes to `left_alone`, and is not new any more.
    fn waiting(
        &mut self,
        now: &Now,
        tools: &[Tool],
        taken: &Taken,
        skills: &mut Vec<Skill>,
        left_alone: &mut Vec<LeftAlone>,
    ) -> Result<Vec<Waiting>, Error> {
        let mut waiting = Vec::new();
        for tool in tools {
            let selected = self.desired.selected(self.target(), [&tool.name]);
            for name in selected.into_keys() {
                if taken.contains(&(tool.name.clone(), name.link_name().into())) {
                    continue;
                }
                let refused = self.refusals(now, tool, &name)?;
                let place = skills.iter().position(|skill| skill.name == name);
                let Some((path, reason)) = refused.as_ref().and_then(|all| together(all)) else {
                    if refused.is_some() && place.is_none() {
                        let at = format!("{}/{}", tool.skills, name.link_name());
                        waiting.push(Waiting::new(name, tool, at, &now.releases));
                    }
                    continue;
                };
                // A new one goes everywhere or nowhere.
                let from = place.map(|place| skills.remove(place).from);
                if from.is_some() {
                    self.forget(&name);
                }
                left_alone.push(LeftAlone {
                    what: name.link_name().into(),
                    // The one that comes with Fleet is nowhere yet.
                    paths: from
                        .filter(|all| !all.is_empty())
                        .unwrap_or_else(|| vec![path]),
                    reason,
                });
            }
        }
        Ok(waiting)
    }

    /// Takes back what [`add`](Self::add) did.
    fn forget(&mut self, name: &PackageName) {
        self.target_mut().skills.remove(name);
    }

    /// Takes the new skills with these names out again.
    fn leave_out(
        &mut self,
        names: &[String],
        skills: &mut Vec<Skill>,
        waiting: &[Waiting],
        left_alone: &mut Vec<LeftAlone>,
    ) -> Result<(), Error> {
        let is_called = |skill: &Skill, name: &String| {
            *name == skill.name.link_name() || *name == skill.name.to_string()
        };
        let is_other = |name: &&String| !skills.iter().any(|skill| is_called(skill, name));
        if let Some(other) = names.iter().find(is_other) {
            let new: Vec<_> = skills.iter().map(|skill| skill.name.link_name()).collect();
            let target = self.target();
            let shared = self.desired.selected(target, target.products.keys());
            let mut shared = shared.keys();
            let is_it =
                |name: &&PackageName| *other == name.link_name() || *other == name.to_string();
            let new = match (shared.find(is_it), new.is_empty()) {
                (Some(name), _) => format!(
                    "{name} is in fleet.toml already. To take it away, take it out of there and run \
                     'fleet remove {name}'"
                ),
                (None, true) => "nothing is new".to_owned(),
                (None, false) => format!("the new ones are {}", new.join(", ")),
            };
            let message = format!(
                "--without {}: there is no such new skill; {new}",
                quoted(other)
            );
            return Err(Error::new(ErrorCode::Usage, message));
        }
        let all = std::mem::take(skills).into_iter();
        let (out, rest): (Vec<_>, _) =
            all.partition(|skill| names.iter().any(|name| is_called(skill, name)));
        *skills = rest;
        let is_new = |name: &PackageName| skills.iter().any(|skill| skill.name == *name);
        for skill in &out {
            self.forget(&skill.name);
        }
        let required = self.required(skills, waiting)?;
        for skill in out {
            let name = skill.name;
            if let Some(by) = required.get(&name) {
                let how = match is_new(by) {
                    true => "leave that one out too",
                    // It only waits for its place.
                    false => "take that one out of fleet.toml first",
                };
                let message = format!("--without {}: {by} requires it, so {how}", name.link_name());
                return Err(Error::new(ErrorCode::Usage, message));
            }
            let mut message =
                String::from("you asked to leave it out. The next 'fleet share' offers it again");
            if skill.is_copied {
                message += &format!(
                    ". Its files are in {} next to the configuration already, so look there too \
                     before you give that folder to anybody",
                    self.desired.packages[&name].source
                );
            }
            left_alone.push(LeftAlone {
                what: name.link_name().into(),
                paths: skill.from,
                reason: Error::new(ErrorCode::NotApproved, message),
            });
        }
        Ok(())
    }

    /// What these skills require and what this computer does not have in the configuration,
    /// each with a skill that is the reason for it.
    fn required<'a>(
        &'a self,
        skills: &'a [Skill],
        waiting: &'a [Waiting],
    ) -> Result<BTreeMap<&'a PackageName, &'a PackageName>, Error> {
        let mut required = BTreeMap::new();
        let waiting = waiting.iter().filter(|one| !one.is_text());
        let names = skills.iter().map(|skill| &skill.name);
        for name in names.chain(waiting.map(|one| &one.name)) {
            let packages = self.desired.closure(name)?.into_iter();
            let all = packages.map(|package| (&package.name, name));
            required.extend(all.filter(|(one, _)| !self.target().skills.contains_key(*one)));
        }
        Ok(required)
    }

    /// What has to be pinned for these skills. Fleet cannot use a configuration with a skill
    /// that has no pin, so that counts too, whoever it is for.
    fn pins(
        &self,
        skills: &[Skill],
        waiting: &[Waiting],
        changed: &[PinnedPackage],
    ) -> Result<BTreeMap<PackageName, Digest>, Error> {
        let mut pins = BTreeMap::new();
        // Instructions have no pin.
        let waiting = waiting.iter().filter(|one| !one.is_text());
        let waiting = waiting.map(|one| &one.name);
        let names = skills.iter().map(|skill| &skill.name);
        for name in names.chain(waiting) {
            let packages = self.desired.closure(name)?.into_iter();
            pins.extend(packages.map(|package| (package.name.clone(), package.tree.clone())));
        }
        let added = changed.iter().filter(|one| one.change == Change::Added);
        let added = added.filter_map(|one| self.desired.packages.get(&one.name));
        pins.extend(added.map(|package| (package.name.clone(), package.tree.clone())));
        Ok(pins)
    }

    /// What each tool gets whose instructions are new or not in their place yet.
    fn text_digests(&self, texts: &Texts, waiting: &[Waiting]) -> BTreeMap<ProductId, Digest> {
        let is_waiting = |tool: &ProductId| {
            let mut texts = waiting.iter().filter(|one| one.is_text());
            texts.any(|one| one.tool == *tool)
        };
        let all = self.target().instructions.iter();
        let all = all.filter(|(tool, _)| texts.parts(tool).is_some() || is_waiting(tool));
        all.map(|(tool, text)| (tool.clone(), Digest::of(text.text.as_bytes())))
            .collect()
    }

    /// Whether one of these changes is not pinned now, or is for another computer too.
    fn has_more(&self, changed: &[PinnedPackage], pins: &BTreeMap<PackageName, Digest>) -> bool {
        let others = self.desired.targets.iter();
        let others = others.filter(|(id, _)| **id != self.id).map(|(_, t)| t);
        let others = others.map(|target| self.desired.selected(target, target.products.keys()));
        let others: BTreeSet<_> = others.flat_map(BTreeMap::into_keys).collect();
        let is_more =
            |one: &PinnedPackage| !pins.contains_key(&one.name) || others.contains(&one.name);
        changed.iter().any(is_more)
    }

    fn goals<'a>(
        &self,
        tools: &[Tool],
        skills: &[Skill],
        waiting: &[Waiting],
        texts: impl Iterator<Item = &'a ProductId>,
    ) -> Result<BTreeSet<Goal>, Error> {
        let name = reserved(&self.desired.owner)?;
        let texts = texts.map(|tool| (self.id.clone(), tool.clone(), name.clone()));
        let waiting = waiting.iter();
        let waiting = waiting.map(|one| (self.id.clone(), one.tool.clone(), one.name.clone()));
        let here = tools.iter().map(|tool| (&self.id, &tool.name));
        let others = self.others.iter().flat_map(|id| {
            let products = self.desired.targets[id].products.keys();
            products.map(move |product| (id, product))
        });
        let everywhere = here.chain(others).flat_map(|(id, product)| {
            let names = skills.iter().map(|skill| skill.name.clone());
            names.map(|name| (id.clone(), product.clone(), name))
        });
        Ok(everywhere.chain(waiting).chain(texts).collect())
    }

    /// Refuses a new configuration that could not be used, while nobody said yes to it yet.
    fn check(
        &self,
        here: &Here,
        new: &str,
        pins: &BTreeMap<PackageName, Digest>,
        (skills, texts): (&[Skill], &Texts),
    ) -> Result<(), Error> {
        let texts = texts::to_write(&texts.new)?;
        let scope = Scope {
            config: Some(new),
            only: Some(pins),
            texts: Some(&texts),
            ..Scope::default()
        };
        let packages = skills.iter().filter(|skill| !skill.is_copied);
        let packages: Vec<_> = packages.map(|s| &self.desired.packages[&s.name]).collect();
        let Some((code, why)) = config::foresee(here.location, scope, &packages)? else {
            return Ok(());
        };
        let mut message = format!("with these skills the configuration cannot be used: {why}");
        if code == ErrorCode::MessageTooLarge {
            let mut largest: Vec<_> = skills.iter().collect();
            largest.sort_by_key(|skill| std::cmp::Reverse(skill.files.len()));
            let largest = largest.iter().take(3);
            let largest = largest.map(|s| format!("{} ({} files)", s.name, s.files.len()));
            message += "; every file of every skill is in there. The largest skills are ";
            message += &largest.collect::<Vec<_>>().join(", ");
            message += ". Move one or more of them out of the folders of the tools, and run \
                        'fleet share' again";
        }
        Err(Error::new(code, message))
    }

    /// Why `fleet sync --same` could not place this skill or these instructions for this
    /// tool, empty if it would, and `None` if it is right already.
    fn refusals(
        &self,
        now: &Now,
        tool: &Tool,
        name: &PackageName,
    ) -> Result<Option<Vec<Refusal>>, Error> {
        let may = TakeOver::Same;
        let text = self
            .desired
            .instructions(&self.id, Some(&tool.name), name)?;
        let (desired, (folder, link)) = match &text {
            Some((only, text)) => (only, split(&text.file)?),
            None => (&self.desired, (&tool.skills[..], name.link())),
        };
        let has_no_folder = tool.is_missing && text.is_none();
        if has_no_folder || now.halfway.covers(&tool.name, &link) {
            return Ok(Some(Vec::new()));
        }
        let packages = desired.closure(name)?;
        let links: Vec<_> = packages.iter().map(|p| (p.link(), Some(*p))).collect();
        let mut observed = observe(now.store, now.here.root, folder, &links, may)?;
        now.places.spare(&mut observed)?;
        let decision = decide(desired, &now.identity, &tool.name, name, &observed, may)?;
        Ok(match decision {
            Decision::Unchanged(_) => None,
            Decision::Refused(refusals) => Some(refusals),
            Decision::Change(_) => Some(Vec::new()),
        })
    }

    fn edit(&self, old: Option<String>, tools: &[Tool], skills: &[Skill], texts: &Texts) -> Edit {
        let lines = self.lines(tools, skills, texts);
        if lines.is_empty() {
            return Edit::Nothing;
        }
        let start = match &old {
            Some(old) => old.clone(),
            None => format!(
                "# Which skills go where. Made by 'fleet share', and yours to change.\n\
                 schema = 1\nowner = \"{}\"\n",
                self.desired.owner
            ),
        };
        match config::insert(&start, &lines) {
            Some(new) => Edit::Write { old, new },
            None => Edit::ByHand(config::written(&lines)),
        }
    }

    /// What the configuration does not say yet.
    fn lines(&self, tools: &[Tool], skills: &[Skill], texts: &Texts) -> Vec<Line> {
        let (id, profile) = (self.id.as_str(), &self.profile);
        let mut lines = Vec::new();
        let mut add = |table: &[&str], key, value| lines.push(Line::new(table, key, value));
        if self.is_new_target {
            let platform = Setting::Text(self.target().platform.name().into());
            add(&["targets", id], "platform", platform);
            add(&["targets", id], "transport", Setting::Text("local".into()));
        }
        if self.is_new_profile && !skills.is_empty() {
            let profiles = Setting::List(vec![profile.clone()]);
            add(&["targets", id], "profiles", profiles);
        }
        for tool in tools {
            let table = ["targets", id, "products", tool.name.as_str()];
            if tool.is_new {
                add(&table, "skills", Setting::Text(tool.skills.clone()));
            }
            let wanted = self.target().instructions.get(&tool.name);
            if let Some((parts, wanted)) = texts.parts(&tool.name).zip(wanted) {
                let table = [&table[..], &[texts::FOLDER]].concat();
                add(&table, "file", Setting::Text(wanted.file.clone()));
                add(&table, "parts", Setting::List(parts.to_vec()));
            }
        }
        if !skills.is_empty() {
            let names = skills.iter().map(|skill| skill.name.to_string());
            let names = Setting::List(names.collect());
            add(&["profiles", profile], "skills", names);
        }
        lines
    }
}

fn conflict<T>(message: &str) -> Result<T, Error> {
    Err(Error::new(ErrorCode::NameConflict, message))
}

/// Which target of the configuration this computer is, or `None` if all of them are other
/// computers.
fn this_computer(root: &Path, desired: &Desired) -> Result<Option<TargetId>, Error> {
    let local = desired.targets.iter();
    let local = local.filter(|(_, target)| target.route.is_none());
    let local: Vec<_> = local
        .map(|(id, _)| (id, is_here(root, desired, id)))
        .collect();
    let fits = local.iter().filter(|(_, found)| found.is_ok());
    let fits: Vec<_> = fits.map(|(id, _)| id.as_str()).collect();
    match (&fits[..], local.into_iter().next()) {
        ([one], _) => one.parse().map(Some),
        ([], Some((_, found))) => found.map(|()| None),
        ([], None) => Ok(None),
        (several, _) => Err(any_of(several)),
    }
}

/// For a name that differs from the others only in upper and lower case.
fn lookalike(name: &str, all: &BTreeSet<String>) -> Error {
    let others = all.iter().filter(|other| *other != name);
    let others: Vec<_> = others.map(|other| quoted(other)).collect();
    let message = format!(
        "many disks cannot tell its name from {}, because only the upper and lower case differ. \
         Give one of them another name, and run 'fleet share' again",
        others.join(" and ")
    );
    Error::new(ErrorCode::NameConflict, message)
}

/// Adds this computer to what is wanted, under the name that it has or a free one.
fn new_target(desired: &mut Desired, known: Option<&Identity>) -> Result<TargetId, Error> {
    let id = match known {
        Some(known) if desired.targets.contains_key(&known.target) => {
            let message = format!(
                "this computer is {0}, but the configuration says that {0} is another one",
                known.target
            );
            return Err(Error::new(ErrorCode::WrongTarget, message));
        }
        Some(known) => known.target.clone(),
        None => {
            let numbered = (2..).map(|n| format!("computer-{n}"));
            let names = ["computer".to_owned()].into_iter().chain(numbered);
            let names = names.filter_map(|name| name.parse().ok());
            let mut names = system_name().into_iter().chain(names);
            let free = names.find(|name| !desired.targets.contains_key(name));
            free.ok_or_else(|| Error::new(ErrorCode::Internal, "no name is free"))?
        }
    };
    let platform = Platform::ALL.into_iter().find(|p| p.name() == platform());
    let target = DesiredTarget {
        platform: platform.ok_or_else(|| {
            let message = format!(
                "Fleet cannot place skills on {}",
                crate::version::platform()
            );
            Error::new(ErrorCode::WrongTarget, message)
        })?,
        route: None,
        products: BTreeMap::new(),
        instructions: BTreeMap::new(),
        skills: BTreeMap::new(),
        extra: BTreeMap::new(),
        projects: Vec::new(),
    };
    desired.targets.insert(id.clone(), target);
    Ok(id)
}

/// Whether the folder of the configuration has exactly these files for this skill. An
/// error if it has others.
fn is_copied(location: &Location, package: &Package) -> Result<bool, Error> {
    use crate::store::dir;
    use rustix::io::Errno;

    let refuse = |why: &str| {
        let message = format!(
            "{} in the folder of the configuration is something else: {why}. Move it away if you \
             do not need it",
            package.source.as_str()
        );
        Err(Error::new(ErrorCode::NameConflict, message))
    };
    let parts = package.source.as_str().split('/');
    let found = dir::open_path(location.folder()).and_then(|dir| dir::descend(dir, parts));
    match found {
        Err(Errno::NOENT) => Ok(false),
        Err(e) => refuse(&e.to_string()),
        Ok(found) => match config::files_in(&found, package.source.as_str()) {
            Ok((files, _)) if files == package.files => Ok(true),
            Ok(_) => refuse("it has other files"),
            Err((_, reason)) => refuse(&reason),
        },
    }
}

/// A run that stopped halfway. What it left is no reason to leave a skill alone: it is
/// finished or put back first.
struct Halfway {
    run: Option<RunId>,
    plan: Option<Plan>,
}

impl Halfway {
    fn find(store: Option<&Store>, known: Option<&Identity>) -> Result<Self, Error> {
        let run = store.map(Store::unsettled_run).transpose()?.flatten();
        let plan = match (store, known, &run) {
            // If it cannot be read, finishing it says why.
            (Some(store), Some(known), Some(run)) => {
                plan::read_plan(store, run, known, Millis::MAX)
                    .ok()
                    .flatten()
            }
            _ => None,
        };
        Ok(Self { run, plan })
    }

    fn covers(&self, tool: &ProductId, link: &LinkName) -> bool {
        self.plan.as_ref().is_some_and(|plan| {
            let mut changes = plan.body.changes.iter();
            plan.body.product == *tool && changes.any(|change| change.name == *link)
        })
    }
}
