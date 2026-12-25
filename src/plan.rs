//! Makes a plan for this computer: looks at what is there, lets `model` decide,
//! and stores the result. Nothing here writes outside the state folder.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, Read as _};
use std::ops::Not;
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use rustix::fs::{self, Access, AtFlags, CWD, FileType, Mode, OFlags};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

use crate::config;
use crate::contract::{Message, Version, decode, encode};
use crate::error::{Error, ErrorCode};
use crate::model::{
    Decision, Desired, DesiredTarget, Digest, Folder, Identity, InstanceId, LinkName, Millis,
    Observed, ObservedLink, OwnerId, OwnerRecord, Package, PackageName, Place, Plan, PlanBody,
    ProductId, Recorded, Refusal, RunId, TakeOver, TargetId, decide, split,
};
use crate::rollback;
use crate::store::{ADVICE, STORE_LOCK, Store, compare_theirs, unfinished};
use crate::version::platform;

pub(crate) const IDENTITY: &str = "identity.json";

/// What somebody asks a plan for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    pub target: TargetId,
    /// Only this product. A plan needs exactly one.
    pub product: Option<ProductId>,
    pub skill: PackageName,
    /// Also where there is a link that Fleet did not make. It is left out if not, as in
    /// every question from before this existed.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub take_over: bool,
    /// Also where there is exactly what would be placed, but Fleet did not make it. It is
    /// left out in the same way.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub same: bool,
    /// To take the skill away instead. It is left out in the same way.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub remove: bool,
}

impl Ask {
    pub(crate) fn may(&self) -> TakeOver {
        match (self.take_over, self.same) {
            (true, _) => TakeOver::Links,
            (false, true) => TakeOver::Same,
            _ => TakeOver::Nothing,
        }
    }
}

/// The answer to `fleet plan`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub target: TargetId,
    pub product: ProductId,
    pub skill: PackageName,
    pub outcome: Outcome,
}

impl Message for Answer {
    const SCHEMA: &'static str = "fleet.plan-answer";
    /// 1.1 added `foreign` to a change, the action `remove`, and links like `AGENTS.md`, 1.2
    /// `kept` to a change and `still_kept`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Outcome {
    /// Everything is there already. Nothing was stored. Holds what was installed
    /// under another name, version or license, but with the same files.
    Unchanged(Vec<Package>),
    /// Nothing was stored.
    Refused(Vec<Refusal>),
    /// This was stored.
    Planned(Box<Plan>),
}

/// Makes and stores a plan. `sources` is the folder of the lock file, `None` if
/// that is on another computer. Nothing is stored unless every change can be made.
pub fn propose(
    root: &Path,
    desired: &Desired,
    sources: Option<&str>,
    ask: Ask,
    clock: impl FnOnce() -> Millis,
) -> Result<Answer, Error> {
    propose_beside(root, desired, sources, ask, None, clock)
}

/// The same, but it never takes over what is at `places`. On another computer than that of
/// the configuration there are none.
pub(crate) fn propose_beside(
    root: &Path,
    desired: &Desired,
    sources: Option<&str>,
    ask: Ask,
    places: Option<&SourcePlaces>,
    clock: impl FnOnce() -> Millis,
) -> Result<Answer, Error> {
    let target = target(desired, &ask.target)?;
    let (product, folder) = asked(desired, &ask)?;
    let skill = &ask.skill;
    let store = Store::open_existing(root)?;
    let known = match &store {
        None => None,
        Some(store) => {
            settled(store)?;
            read_identity(store)?
        }
    };
    let identity = here(target, &ask.target, &desired.owner, known)?;

    let decision = if ask.remove {
        let files = [&desired.config, &desired.lock];
        rollback::remove(
            store.as_ref(),
            root,
            folder,
            &identity,
            product,
            skill,
            files,
        )?
    } else {
        let packages = desired.closure(skill)?;
        let links: Vec<_> = packages.iter().map(|p| (p.link(), Some(*p))).collect();
        let mut observed = observe(store.as_ref(), root, folder, &links, ask.may())?;
        if let Some(places) = places {
            places.spare(&mut observed)?;
        }
        decide(desired, &identity, product, skill, &observed, ask.may())?
    };
    let answer = |outcome| Answer {
        product: product.clone(),
        target: ask.target.clone(),
        skill: skill.clone(),
        outcome,
    };
    let body = match decision {
        Decision::Unchanged(installed_as) => return Ok(answer(Outcome::Unchanged(installed_as))),
        Decision::Refused(refusals) => return Ok(answer(Outcome::Refused(refusals))),
        Decision::Change(body) => body,
    };
    let (run, now) = (RunId::from_random(random()?), clock());
    let plan = |body| {
        let plan = Plan::new(run.clone(), now, sources.map(Into::into), body)?;
        Ok::<_, Error>(answer(Outcome::Planned(Box::new(plan))))
    };
    // Tried before anything is stored. The answer is larger than the plan in it,
    // and another instance does not change its size.
    encode(&plan(PlanBody::clone(&body))?).map_err(|e| {
        let message = format!("the plan is too large: {e}; install what {skill} requires first");
        Error::new(ErrorCode::MessageTooLarge, message)
    })?;
    let store = store.map_or_else(|| Store::open(root), Ok)?;
    let target = claim_identity(&store, identity)?.target();
    let answer = plan(PlanBody { target, ..*body })?;
    if let Outcome::Planned(plan) = &answer.outcome {
        keep(&store, plan)?;
    }
    Ok(answer)
}

/// What one question is about.
pub(crate) struct Subject<'a> {
    pub desired: Cow<'a, Desired>,
    /// The folder of the lock file. `None` for instructions, which are in no lock file.
    pub sources: Option<&'a str>,
    /// Where the instructions go, if it is about these.
    pub file: Option<&'a str>,
}

/// Finds out whether a question is about instructions. If so, their text is stored
/// first: the parts can change before the plan is carried out.
pub(crate) fn subject<'a>(
    store: &Store,
    desired: &'a Desired,
    sources: &'a str,
    ask: &Ask,
) -> Result<Subject<'a>, Error> {
    let found = desired.instructions(&ask.target, ask.product.as_ref(), &ask.skill)?;
    let Some((only, instructions)) = found else {
        return Ok(Subject {
            desired: Cow::Borrowed(desired),
            sources: Some(sources),
            file: None,
        });
    };
    for file in only.packages.values().flat_map(|package| &package.files) {
        store.store_object(&file.sha256, file.size, instructions.text.as_bytes())?;
    }
    Ok(Subject {
        desired: Cow::Owned(only),
        sources: None,
        file: Some(&instructions.file),
    })
}

/// Stores a plan, so that it can be carried out.
pub fn keep(store: &Store, plan: &Plan) -> Result<(), Error> {
    store.create(&plan_path(&plan.run), &encode(plan)?)
}

/// An error if an earlier run has to be finished before there can be a plan.
pub(crate) fn settled(store: &Store) -> Result<(), Error> {
    let Some(run) = store.unsettled_run()? else {
        return Ok(());
    };
    store.read_run(&run).map_err(|broken| {
        let message = format!(
            "the journal of run {run} is damaged or cannot be read: {}",
            broken.error
        );
        Error::new(broken.error.code, message)
    })?;
    Err(unfinished(&run))
}

/// A stored plan, or `None` if there is none for this run. One that was altered
/// or that this installation did not make is an error. An expired one is not:
/// ask [`Plan::valid_until`] before carrying it out.
pub fn read_plan(
    store: &Store,
    run: &RunId,
    identity: &Identity,
    now: Millis,
) -> Result<Option<Plan>, Error> {
    let path = plan_path(run);
    let Some(bytes) = store.read(&path)? else {
        return Ok(None);
    };
    let read = decode(&bytes).map_err(|e| {
        let code = match e.code {
            ErrorCode::UnsupportedVersion => e.code,
            _ => ErrorCode::DamagedPlan,
        };
        Error::new(code, format!("the plan of run {run} cannot be used: {e}"))
    });
    let checked = read.and_then(|plan: Plan| plan.check(run, identity, now).map(|()| plan));
    checked.map(Some).map_err(|e| store.name_file(&path, e))
}

pub(crate) fn plan_path(run: &RunId) -> String {
    format!("plans/{run}.json")
}

/// Where the record of who manages a link is. `path` is absolute.
pub fn owner_path(path: &str) -> String {
    format!("owners/{}.json", Digest::of(path.as_bytes()).hex())
}

/// Which target this is, or `None` if no plan was ever stored here.
pub fn read_identity(store: &Store) -> Result<Option<Identity>, Error> {
    let bytes = store.read(IDENTITY)?;
    let identity = bytes.map(|bytes| decode(&bytes)).transpose();
    identity.map_err(|e| {
        let message = format!("cannot use the stored {}: {e}{ADVICE}", store.at(IDENTITY));
        Error::new(e.code, message)
    })
}

/// Stores this identity, unless there is one. That one has to be for the same
/// target and owner: another process may have been first. A later loss of
/// power cannot take it away from a stored plan: making the plan flushes the
/// folder that both are in.
pub(crate) fn claim_identity(store: &Store, new: Identity) -> Result<Identity, Error> {
    let _lock = store.lock(STORE_LOCK)?;
    if let Some(known) = read_identity(store)? {
        known.check(&new.target, &new.owner)?;
        return Ok(known);
    }
    store.create(IDENTITY, &encode(&new)?)?;
    Ok(new)
}

pub fn target<'a>(desired: &'a Desired, id: &TargetId) -> Result<&'a DesiredTarget, Error> {
    let missing = || {
        let message = format!("the configuration has no target {id}");
        Error::new(ErrorCode::InvalidValue, message)
    };
    desired.targets.get(id).ok_or_else(missing)
}

/// The one product that a plan is for, with its skills folder. An error if the
/// configuration does not ask for this skill there, or still does when it has to go.
pub(crate) fn asked<'a>(
    desired: &'a Desired,
    ask: &Ask,
) -> Result<(&'a ProductId, &'a String), Error> {
    let target = target(desired, &ask.target)?;
    let [product] = products(target, ask)?[..] else {
        let message = format!(
            "the target {} does not have exactly one product; use --product",
            ask.target
        );
        return Err(Error::new(ErrorCode::InvalidValue, message));
    };
    let skill = &ask.skill;
    let selected = desired.selected(target, [product.0]);
    let is_wanted =
        selected.contains_key(skill) || !desired.required_by(&selected, skill).is_empty();
    if ask.remove && is_wanted {
        let message = format!(
            "the configuration still asks for {skill} for {} on {}; take it out of the profile \
             first, or the next 'fleet sync' places it again",
            product.0, ask.target
        );
        return Err(Error::new(ErrorCode::StillRequired, message));
    }
    if !ask.remove && !is_wanted {
        let message = format!(
            "no profile of {} asks for {skill} for {}",
            ask.target, product.0
        );
        return Err(Error::new(ErrorCode::InvalidValue, message));
    }
    Ok(product)
}

/// The products of the target with their skills folders, or only the one that
/// was asked for.
pub(crate) fn products<'a>(
    target: &'a DesiredTarget,
    ask: &Ask,
) -> Result<Vec<(&'a ProductId, &'a String)>, Error> {
    let Some(id) = &ask.product else {
        return Ok(target.products.iter().collect());
    };
    let product = target.products.get_key_value(id).ok_or_else(|| {
        let message = format!("the target {} has no product {id}", ask.target);
        Error::new(ErrorCode::InvalidValue, message)
    })?;
    Ok(vec![product])
}

/// Refuses if this target is another computer than this one.
pub fn is_here(root: &Path, desired: &Desired, id: &TargetId) -> Result<(), Error> {
    let known = Store::open_existing(root)?.map(|store| read_identity(&store));
    here(
        target(desired, id)?,
        id,
        &desired.owner,
        known.transpose()?.flatten(),
    )
    .map(|_| ())
}

/// The error if this computer can be several targets.
pub(crate) fn any_of(ids: &[&str]) -> Error {
    let message = format!(
        "this computer can be any of {}; run 'fleet sync --target ID' once with the one that it is",
        ids.join(", ")
    );
    Error::new(ErrorCode::WrongTarget, message)
}

/// The identity that this computer has or would get. Refuses work that is
/// meant for another one.
pub(crate) fn here(
    target: &DesiredTarget,
    id: &TargetId,
    owner: &OwnerId,
    known: Option<Identity>,
) -> Result<Identity, Error> {
    if target.route.is_some() {
        let message = format!("{id} is another computer, so this cannot be done here");
        return Err(Error::new(ErrorCode::WrongTarget, message));
    }
    if target.platform.name() != platform() {
        let (theirs, ours) = (target.platform.name(), platform());
        let message = format!("{id} is a {theirs} computer, but this one is {ours}");
        return Err(Error::new(ErrorCode::WrongTarget, message));
    }
    identity(id, owner, known)
}

/// The known identity if it is this one, or a new one if there is none.
pub(crate) fn identity(
    id: &TargetId,
    owner: &OwnerId,
    known: Option<Identity>,
) -> Result<Identity, Error> {
    if let Some(known) = known {
        known.check(id, owner)?;
        return Ok(known);
    }
    Ok(Identity {
        target: id.clone(),
        owner: owner.clone(),
        instance: InstanceId::from_random(random()?),
    })
}

/// Looks at these names in the folder and at what Fleet knows about
/// them. Each comes with the package that would go there, if there is one. It is only
/// compared with what Fleet could `take_over` then.
pub fn observe(
    store: Option<&Store>,
    root: &Path,
    folder: &str,
    names: &[(LinkName, Option<&Package>)],
    take_over: TakeOver,
) -> Result<Observed, Error> {
    let root = real_root(root)?;
    let releases = text(root.join("releases"))?;
    let mut links = BTreeMap::new();
    let folder = match open_folder(folder, &root) {
        Err(reason) => Err(Refusal {
            path: folder.to_owned(),
            reason,
        }),
        Ok((folder, dir)) => {
            for (name, package) in names {
                let place = look(&dir, name).map_err(|e| failed(&folder.at(name), e.into()))?;
                let mut link = observe_link(store, &folder.at(name), place, *package);
                let may = match &link.place {
                    Place::Folder(_) => take_over != TakeOver::Nothing && !name.is_instructions(),
                    Place::File(_) => take_over != TakeOver::Nothing && name.is_instructions(),
                    // Without a question about it, nobody looks what a link leads to.
                    Place::Link(to) => take_over == TakeOver::Same && !to.starts_with(&releases),
                    _ => false,
                };
                let package = package.filter(|_| may);
                link.same = package.map(|p| compare(&dir, name, &link.place, p, &root));
                links.insert(name.clone(), link);
            }
            Ok(folder)
        }
    };
    Ok(Observed {
        folder,
        releases,
        links,
    })
}

/// Whether what is there is exactly this package, and could be moved to the state folder
/// if it is no link.
fn compare(
    dir: &OwnedFd,
    name: &LinkName,
    place: &Place,
    package: &Package,
    root: &Path,
) -> Result<(), Error> {
    let what = match place {
        Place::Link(to) => format!("a link that Fleet did not make leads to {to:?}"),
        Place::File(_) => "a file that Fleet did not make is in the way".into(),
        _ => "a folder that Fleet did not make is in the way".into(),
    };
    let is_link = matches!(place, Place::Link(_));
    let refuse = |code, why: &str| Err(Error::new(code, why));
    let compared = compare_theirs(dir, name, package, is_link).and_then(|(device, _)| {
        if is_link {
            return Ok(());
        }
        // The state folder does not have to exist yet.
        let mut above = root.ancestors().map(std::fs::metadata);
        let there = above.find_map(Result::ok).map(|found| found.dev());
        if there != Some(device) {
            let why = "it is on another disk than Fleet's state folder, so it cannot be kept";
            return refuse(ErrorCode::UnsafeStorage, why);
        }
        // The system refuses to move such a folder.
        let is_folder = matches!(place, Place::Folder(_));
        let writable = fs::accessat(dir, name.as_str(), Access::WRITE_OK, AtFlags::empty());
        if is_folder && writable.is_err() {
            return refuse(ErrorCode::NotPermitted, "it cannot be changed by you");
        }
        Ok(())
    });
    compared.map_err(|e| Error::new(e.code, format!("{what}, and {e}")))
}

fn observe_link(
    store: Option<&Store>,
    path: &str,
    place: Place,
    package: Option<&Package>,
) -> ObservedLink {
    let Some(store) = store else {
        return ObservedLink {
            place,
            recorded: Ok(None),
            blocked: None,
            same: None,
        };
    };
    let recorded = |record: OwnerRecord| Recorded {
        release: store.verify_release(&record.package.tree, &record.package.files),
        record,
    };
    ObservedLink {
        place,
        recorded: read_owner(store, path).map(|record| record.map(recorded)),
        blocked: package.and_then(|p| store.check_buildable(&p.tree, &p.files).err()),
        same: None,
    }
}

/// Who manages the link at this absolute path, as far as Fleet knows.
pub fn read_owner(store: &Store, path: &str) -> Result<Option<OwnerRecord>, Error> {
    let bytes = store.read(&owner_path(path))?;
    let record = bytes.map(|bytes| decode(&bytes)).transpose();
    record.map_err(|e| {
        let message = format!("the record of who manages this cannot be used: {e}");
        Error::new(e.code, message)
    })
}

/// Opens the folder with the links itself. Folders above it may be links; its real path
/// goes into the plan. `root` is the real path of the state folder.
pub(crate) fn open_folder(path: &str, root: &Path) -> Result<(Folder, OwnedFd), Error> {
    let refuse = |code, reason: &str| Err(Error::new(code, format!("the folder {reason}")));
    let unusable = |e: io::Error| {
        let (code, reason) = config::unreadable(&e);
        Error::new(code, format!("the folder {reason}"))
    };
    let found = std::fs::symlink_metadata(path).map_err(unusable)?;
    if found.is_symlink() {
        let reason = "is a symbolic link; use the path of the folder that it leads to";
        return refuse(ErrorCode::UnsafePath, reason);
    }
    if !found.is_dir() {
        return refuse(ErrorCode::InvalidValue, "is not a folder");
    }
    let real = std::fs::canonicalize(path).map_err(unusable)?;
    if lies_in(&real, root).map_err(unusable)? || lies_in(root, &real).map_err(unusable)? {
        return refuse(
            ErrorCode::UnsafePath,
            "lies in or above Fleet's own state folder",
        );
    }
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = fs::openat(CWD, &real, flags, Mode::empty()).map_err(|e| unusable(e.into()))?;
    let dir = File::from(dir);
    let found = dir.metadata().map_err(unusable)?;
    if found.uid() != rustix::process::geteuid().as_raw() {
        return refuse(ErrorCode::NotPermitted, "belongs to another user");
    }
    if fs::accessat(
        &dir,
        ".",
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::empty(),
    )
    .is_err()
    {
        return refuse(ErrorCode::NotPermitted, "cannot be changed by you");
    }
    let folder = Folder {
        path: text(real)?,
        device: found.dev(),
        inode: found.ino(),
    };
    Ok((folder, dir.into()))
}

/// Whether the path is this folder or below it. Compares the folders themselves:
/// on macOS one folder can have several paths without any symbolic link.
fn lies_in(path: &Path, folder: &Path) -> io::Result<bool> {
    let id = |path: &Path| match std::fs::metadata(path) {
        Ok(found) => Ok(Some((found.dev(), found.ino()))),
        // The state folder and those above it may not exist yet.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let Some(folder) = id(folder)? else {
        return Ok(false);
    };
    for above in path.ancestors() {
        if id(above)? == Some(folder) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What has this name in the folder. It does not follow a link.
fn look(dir: &OwnedFd, name: &LinkName) -> Result<Place, Errno> {
    let stat = match fs::statat(dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
        Err(Errno::NOENT) => return Ok(Place::Absent),
        stat => stat?,
    };
    Ok(match FileType::from_raw_mode(stat.st_mode) {
        FileType::RegularFile => Place::File(stat.st_ino),
        FileType::Directory => Place::Folder(stat.st_ino),
        FileType::Symlink => {
            // A link of ours is UTF-8, so a replaced character never matches.
            let to = fs::readlinkat(dir, name.as_str(), Vec::new())?;
            Place::Link(to.to_string_lossy().into_owned())
        }
        _ => Place::Other,
    })
}

pub(crate) fn real_root(root: &Path) -> Result<PathBuf, Error> {
    real_path(root).map_err(|e| failed("the state folder", e))
}

/// The skills folders and instruction files of several products. One of them can have
/// more than one path, which only the disk knows, so it is kept by device and number.
#[derive(Default)]
pub(crate) struct Places(BTreeMap<(u64, u64, Option<LinkName>), ProductId>);

impl Places {
    /// The real path of this skills folder or instruction file. An error if another
    /// product has it, or if a plan could not be about it. `root` is the real path of
    /// the state folder.
    pub fn add(
        &mut self,
        product: &ProductId,
        path: &str,
        is_file: bool,
        root: &Path,
    ) -> Result<String, Error> {
        let named = |e: Error| Error::new(e.code, format!("{product}: {e}: {path}"));
        let (folder, file) = match is_file {
            true => split(path).map(|(folder, name)| (folder, Some(name))),
            false => Ok((path, None)),
        }
        .map_err(named)?;
        let (folder, _) = open_folder(folder, root).map_err(named)?;
        let real = file.as_ref().map(|name| folder.at(name));
        let place = (folder.device, folder.inode, file);
        match self.0.insert(place, product.clone()) {
            None => Ok(real.unwrap_or(folder.path)),
            Some(other) => {
                let message = format!("this is the same place as that of {other}");
                Err(named(Error::new(ErrorCode::NameConflict, message)))
            }
        }
    }
}

/// Where the sources of the configuration are: the folders of the skills and the parts of
/// the instructions. By device and inode, because one place can have several paths.
pub(crate) struct SourcePlaces {
    sources: BTreeSet<(u64, u64)>,
    /// Every folder with a source somewhere in it.
    above: BTreeSet<(u64, u64)>,
}

impl SourcePlaces {
    /// `folder` is that of the lock file.
    pub fn find(desired: &Desired, folder: &Path) -> Result<Self, Error> {
        let skills = desired.packages.values().map(|package| &package.source);
        let texts = desired
            .targets
            .values()
            .flat_map(|t| t.instructions.values());
        let (mut sources, mut above) = (BTreeSet::new(), BTreeSet::new());
        for source in skills.chain(texts.flat_map(|text| &text.parts)) {
            // `fleet share` asks before it writes a source. Then the folder counts where it
            // will be.
            let path = folder.join(source.as_str());
            let found = path.ancestors().find_map(|place| {
                match std::fs::canonicalize(place).and_then(|place| ids(&place)) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    ids => Some((place == path, ids)),
                }
            });
            let (is_there, ids) = found.unwrap_or((false, Ok(Vec::new())));
            let ids = ids.map_err(|e| failed(source.as_str(), e))?;
            let (own, folders) = ids.split_at(usize::from(is_there));
            sources.extend(own);
            above.extend(folders);
        }
        Ok(Self { sources, above })
    }

    /// Makes sure that nothing is taken over that is a source, has one in it or is in one:
    /// the next sync would find a link of Fleet there instead. A link that leads to a
    /// source is no problem, because only the link goes.
    pub fn spare(&self, observed: &mut Observed) -> Result<(), Error> {
        let Ok(folder) = &observed.folder else {
            return Ok(());
        };
        for (name, link) in &mut observed.links {
            let is_item = matches!(link.place, Place::File(_) | Place::Folder(_));
            if !is_item || link.same != Some(Ok(())) {
                continue;
            }
            let path = folder.at(name);
            let ids = ids(Path::new(&path)).map_err(|e| failed(&path, e))?;
            if self.above.contains(&ids[0]) || ids.iter().any(|id| self.sources.contains(id)) {
                let message = "it is a source of your configuration, or has one in it or is in \
                               one, so it has to stay; keep your sources in another folder than \
                               the one where they are placed";
                link.same = Some(Err(Error::new(ErrorCode::NotManaged, message)));
            }
        }
        Ok(())
    }
}

/// The device and inode of this path without symbolic links, and of each folder above it.
fn ids(path: &Path) -> io::Result<Vec<(u64, u64)>> {
    let found = path.ancestors().map(std::fs::metadata);
    found.map(|f| f.map(|f| (f.dev(), f.ino()))).collect()
}

/// The path without symbolic links, also of a folder that does not exist yet:
/// links to releases must have the same text before and after it is made.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    match (std::fs::canonicalize(path), path.parent(), path.file_name()) {
        (Err(e), Some(parent), Some(name)) if e.kind() == io::ErrorKind::NotFound => {
            Ok(real_path(parent)?.join(name))
        }
        (result, ..) => result,
    }
}

/// Anything else could only be put in a plan as another path.
fn text(path: PathBuf) -> Result<String, Error> {
    let text = path.into_os_string().into_string();
    text.map_err(|path| Error::new(ErrorCode::InvalidValue, format!("{path:?} is not UTF-8")))
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|e| failed("random numbers", e))?;
    Ok(bytes)
}

fn failed(what: &str, e: io::Error) -> Error {
    Error::new(ErrorCode::Internal, format!("{what}: {e}"))
}
