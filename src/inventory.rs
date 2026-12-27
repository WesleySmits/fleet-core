//! Compares what the configuration asks for on one computer with what is [placed
//! there](crate::placed). It decides nothing and changes nothing. `docs/inventory.md`
//! says what a program can rely on.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{Location, Pinned, PinnedPackage, Scope, preview};
use crate::contract::{Message, Room};
use crate::error::{Error, ErrorCode};
use crate::model::{
    Desired, Digest, LinkName, Millis, Package, PackageFile, PackageName, ProductId, ResourceKind,
    TargetId, reserved,
};
use crate::placed::{Folder, Holds, Item, Placed, Release};
use crate::plan;
use crate::store::Store;

/// The answer to `fleet inventory`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    pub target: TargetId,
    /// On the clock of that computer.
    pub now_ms: Millis,
    /// Why nothing can be placed there at all, because of an earlier run.
    pub unsettled: Option<Error>,
    /// What the next `fleet sync` brings in line in the lock file first. The rest of this
    /// answer is about how it is after that.
    pub unpinned: Vec<PinnedPackage>,
    pub folders: Vec<Folder>,
    pub items: Vec<Entry>,
}

impl Message for Inventory {
    const SCHEMA: &'static str = "fleet.inventory";
}

/// One skill, or the instructions, of one product.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub product: ProductId,
    pub kind: ResourceKind,
    /// The name in the folder. It can hold any character if the state is `external`.
    pub name: String,
    pub path: String,
    pub state: State,
    /// What the configuration asks for, or else what Fleet placed there.
    pub skill: Option<PackageName>,
    /// The profiles that ask for it here.
    pub profiles: Vec<String>,
    /// Skills that need it here.
    pub required_by: Vec<PackageName>,
    pub desired: Option<Wanted>,
    /// What Fleet placed there. If somebody edited it, the files are not those any more.
    pub installed: Option<Release>,
    pub reason: Option<Error>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    pub version: String,
    pub tree: Digest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    /// Exactly what the configuration asks for.
    Current,
    /// Fleet placed something else there, such as an earlier version.
    Different,
    Missing,
    /// Somebody edited what Fleet placed there.
    Edited,
    /// Something that Fleet did not make has its name.
    Foreign,
    /// Fleet cannot use the folder.
    Blocked,
    /// Fleet placed it, and the configuration does not ask for it any more.
    Unused,
    /// The configuration does not ask for it, and Fleet did not place it.
    External,
}

/// The configuration as `fleet sync` would use it, without writing the lock file.
pub fn wanted(location: &Location) -> Result<Pinned, Error> {
    let scope = Scope {
        needs_lock: true,
        ..Scope::default()
    };
    preview(location, scope)
}

/// Every package that goes to this product, each with what asks for it.
struct Asked<'a> {
    package: Cow<'a, Package>,
    profiles: Vec<String>,
    required_by: Vec<PackageName>,
}

fn asked<'a>(
    desired: &'a Desired,
    id: &TargetId,
    product: &ProductId,
    kind: ResourceKind,
) -> Result<BTreeMap<LinkName, Asked<'a>>, Error> {
    let target = plan::target(desired, id)?;
    if kind == ResourceKind::Instructions {
        let Some(text) = target.instructions.get(product) else {
            return Ok(BTreeMap::new());
        };
        let package = text.package(&desired.owner)?;
        let reason = Asked {
            package: Cow::Owned(package),
            profiles: Vec::new(),
            required_by: Vec::new(),
        };
        return Ok([(reason.package.link(), reason)].into());
    }
    if !target.products.contains_key(product) {
        return Ok(BTreeMap::new());
    }
    let selected = desired.selected(target, [product]);
    let mut all = BTreeMap::new();
    // One without a pin is a problem of the configuration, which was checked before this.
    let pinned = selected
        .keys()
        .filter_map(|skill| desired.packages.get_key_value(skill));
    for (skill, _) in pinned {
        for package in desired.closure(skill)? {
            let profiles = selected.get(&package.name).into_iter().flatten();
            all.entry(package.link()).or_insert_with(|| Asked {
                package: Cow::Borrowed(package),
                profiles: profiles.cloned().collect(),
                required_by: desired.required_by(&selected, &package.name),
            });
        }
    }
    Ok(all)
}

/// Judges what was seen on this computer. `pinned` is from [`wanted`].
pub fn compare(
    desired: &Desired,
    unpinned: &[PinnedPackage],
    id: &TargetId,
    placed: Placed,
) -> Result<Inventory, Error> {
    let target = plan::target(desired, id)?;
    let skills = target.products.iter();
    let skills = skills.map(|(product, path)| (product, path, ResourceKind::Skill));
    let texts = target.instructions.iter();
    let texts = texts.map(|(product, text)| (product, &text.file, ResourceKind::Instructions));
    let (mut folders, mut items) = (Vec::new(), Vec::new());
    for (product, path, kind) in skills.chain(texts) {
        let is_instructions = kind == ResourceKind::Instructions;
        let mut seen = placed.folders.iter();
        let seen = seen.find(|f| f.product == *product && f.is_instructions == is_instructions);
        let folder = seen.filter(|f| f.path == *path).cloned();
        let folder = folder.unwrap_or_else(|| Folder {
            product: product.clone(),
            path: path.clone(),
            is_instructions,
            error: Some(not_agreed(id, product)),
        });
        let mut wanted = asked(desired, id, product, kind)?;
        if folder.error.is_none() {
            let there = placed.items.iter();
            let there = there.filter(|i| i.product == *product);
            for item in there.filter(|i| i.is_instructions == is_instructions) {
                let name = item.name.parse::<LinkName>().ok();
                let reason = name.and_then(|name| wanted.remove(&name));
                items.extend(entry(kind, item, reason));
            }
        }
        // What is left is not there, or nobody could look.
        for (name, reason) in wanted {
            let place = match is_instructions {
                true => path.clone(),
                false => format!("{path}/{name}"),
            };
            let state = match folder.error {
                None => State::Missing,
                Some(_) => State::Blocked,
            };
            items.push(Entry {
                product: product.clone(),
                kind,
                name: name.to_string(),
                path: place,
                state,
                skill: Some(reason.package.name.clone()),
                desired: Some(Wanted::of(&reason.package)),
                profiles: reason.profiles,
                required_by: reason.required_by,
                installed: None,
                reason: folder.error.clone(),
            });
        }
        folders.push(folder);
    }
    items.sort_by(|a, b| {
        let key = |e: &Entry| (e.skill.clone(), e.name.clone(), e.product.clone());
        key(a).cmp(&key(b))
    });
    Ok(Inventory {
        target: id.clone(),
        now_ms: placed.now_ms,
        unsettled: placed.unsettled,
        unpinned: unpinned.to_vec(),
        folders,
        items,
    })
}

fn not_agreed(id: &TargetId, product: &ProductId) -> Error {
    let message = format!(
        "the pairing with {id} does not have this place for {product}; to allow it, run 'fleet \
         add {id}'"
    );
    Error::new(ErrorCode::NotPermitted, message)
}

impl Wanted {
    fn of(package: &Package) -> Self {
        Self {
            version: package.version.clone(),
            tree: package.tree.clone(),
        }
    }
}

/// `None` for what is of nobody that this is about, such as a loose file.
fn entry(kind: ResourceKind, item: &Item, reason: Option<Asked<'_>>) -> Option<Entry> {
    let release = item.release.as_ref();
    // A sync changes nothing either if only the publisher is another one.
    let is_right = |reason: &Asked<'_>| release.is_some_and(|r| r.tree == reason.package.tree);
    let state = match (item.holds, &reason) {
        (Holds::Release, Some(reason)) if is_right(reason) => State::Current,
        (Holds::Release, Some(_)) => State::Different,
        (Holds::Release, None) => State::Unused,
        (Holds::Edited, _) => State::Edited,
        (Holds::Foreign, Some(_)) => State::Foreign,
        (Holds::Foreign, None) if item.is_usable => State::External,
        (Holds::Foreign, None) => return None,
    };
    let wanted = reason.as_ref().map(|reason| &*reason.package);
    let skill = wanted.map(|package| &package.name);
    Some(Entry {
        product: item.product.clone(),
        kind,
        name: item.name.clone(),
        path: item.path.clone(),
        state,
        skill: skill.or(release.map(|release| &release.skill)).cloned(),
        desired: wanted.map(Wanted::of),
        installed: item.release.clone(),
        // That it is not of Fleet is no problem as long as nothing has to go there.
        reason: item.reason.clone().filter(|_| state != State::External),
        profiles: reason
            .as_ref()
            .map_or_else(Vec::new, |r| r.profiles.clone()),
        required_by: reason.map_or_else(Vec::new, |r| r.required_by),
    })
}

/// The answer to `fleet inventory diff`: what the next sync changes in the files of one
/// skill or instructions. It holds what the files say, so it is only for the owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Comparison {
    pub target: TargetId,
    pub product: ProductId,
    pub skill: PackageName,
    pub state: State,
    /// Only the files that differ, by path.
    pub files: Vec<FileChange>,
    /// How many more there are that do not fit in one message.
    pub omitted: u32,
}

impl Message for Comparison {
    const SCHEMA: &'static str = "fleet.inventory-diff";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileChange {
    pub path: String,
    /// What Fleet placed there. `None` if there is no such file.
    pub before: Option<Side>,
    /// What comes there.
    pub after: Option<Side>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Side {
    pub sha256: Digest,
    pub size: u64,
    pub executable: bool,
    pub contents: Contents,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Contents {
    Text(String),
    /// Not UTF-8, or it holds a zero byte.
    Binary,
    TooLarge,
    /// This computer does not have them, only the one that this is about.
    Elsewhere,
}

/// The most text of one file in a [`Comparison`], and of all of them together, so that it
/// leaves room in one message for the rest.
const MOST_IN_FILE: u64 = 48 * 1024;
const MOST_TEXT: u64 = 144 * 1024;

/// What is to be compared, looked up in what one computer was seen to have.
pub struct Subject<'a> {
    pub target: &'a TargetId,
    pub product: &'a ProductId,
    pub skill: &'a PackageName,
}

/// The name in the folder, and whether the configuration knows it.
pub fn find(desired: &Desired, subject: &Subject<'_>) -> Result<LinkName, Error> {
    let Subject {
        target,
        product,
        skill,
    } = subject;
    let kind = match reserved(&desired.owner)? == **skill {
        true => ResourceKind::Instructions,
        false => ResourceKind::Skill,
    };
    let mut asked = asked(desired, target, product, kind)?.into_iter();
    let found = asked.find(|(_, reason)| reason.package.name == **skill);
    found.map(|(name, _)| name).ok_or_else(|| {
        let message =
            format!("the configuration does not ask for {skill} for {product} on {target}");
        Error::new(ErrorCode::InvalidValue, message)
    })
}

/// Compares the files. `sources` is the folder of the lock file, and `placed` is only
/// about this subject.
pub fn difference(
    root: &Path,
    sources: &Path,
    desired: &Desired,
    subject: &Subject<'_>,
    placed: Placed,
) -> Result<Comparison, Error> {
    let name = find(desired, subject)?;
    let files = placed.items.iter().find(|item| item.name == name.as_str());
    let before = files
        .and_then(|item| item.files.clone())
        .unwrap_or_default();
    let inventory = compare(desired, &[], subject.target, placed)?;
    let mut entries = inventory.items.into_iter();
    let entry = entries.find(|e| e.product == *subject.product && e.name == name.as_str());
    let state = entry.map_or(State::Missing, |entry| entry.state);
    let kind = match name.is_instructions() {
        true => ResourceKind::Instructions,
        false => ResourceKind::Skill,
    };
    let mut asked = asked(desired, subject.target, subject.product, kind)?;
    let missing = || Error::new(ErrorCode::Internal, "what was found is gone");
    let package = asked.remove(&name).ok_or_else(missing)?.package;
    let target = plan::target(desired, subject.target)?;
    let text = target.instructions.get(subject.product);
    let text = text.filter(|_| name.is_instructions()).map(|t| &t.text);

    let store = Store::open_existing(root)?;
    let mut left = MOST_TEXT;
    let mut show = |file: &PackageFile, read: &dyn Fn() -> Option<Vec<u8>>| {
        let contents = if file.size > MOST_IN_FILE.min(left) {
            Contents::TooLarge
        } else {
            left -= file.size;
            judge(file, read())
        };
        Side {
            sha256: file.sha256.clone(),
            size: file.size,
            executable: file.executable,
            contents,
        }
    };
    let by_path = |files: &[PackageFile]| -> BTreeMap<String, PackageFile> {
        let files = files.iter();
        files.map(|f| (f.path.to_string(), f.clone())).collect()
    };
    let (before, after) = (by_path(&before), by_path(&package.files));
    let paths: BTreeSet<_> = before.keys().chain(after.keys()).collect();
    let mut changes = Vec::new();
    for path in paths {
        let (old, new) = (before.get(path), after.get(path));
        let is_same = |(a, b): (&PackageFile, &PackageFile)| {
            a.sha256 == b.sha256 && a.executable == b.executable
        };
        if old.zip(new).is_some_and(is_same) {
            continue;
        }
        let stored = |file: &PackageFile| {
            let mut bytes = Vec::new();
            store.as_ref()?.read_object(&file.sha256, &mut bytes).ok()?;
            Some(bytes)
        };
        let source = |file: &PackageFile| match text {
            Some(text) => Some(text.as_bytes().to_vec()),
            None => {
                let path = sources
                    .join(package.source.as_str())
                    .join(file.path.as_str());
                let mut bytes = Vec::new();
                let source = std::fs::File::open(path).ok()?;
                source.take(MOST_IN_FILE + 1).read_to_end(&mut bytes).ok()?;
                Some(bytes)
            }
        };
        changes.push(FileChange {
            path: path.clone(),
            before: old.map(|file| show(file, &|| stored(file))),
            after: new.map(|file| show(file, &|| source(file))),
        });
    }
    let omitted = Room::default().fit(&mut changes)?;
    Ok(Comparison {
        target: subject.target.clone(),
        product: subject.product.clone(),
        skill: subject.skill.clone(),
        state,
        files: changes,
        omitted,
    })
}

/// Only what is certainly the file that was promised is shown as it.
fn judge(file: &PackageFile, bytes: Option<Vec<u8>>) -> Contents {
    let Some(bytes) = bytes.filter(|bytes| Digest::of(bytes) == file.sha256) else {
        return Contents::Elsewhere;
    };
    match String::from_utf8(bytes) {
        Ok(text) if !text.contains('\0') => Contents::Text(text),
        _ => Contents::Binary,
    }
}
