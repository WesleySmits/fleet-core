//! What is in the skills folders and instruction files that Fleet may use on this
//! computer, and what Fleet knows about each of them. It only looks: it makes no plan,
//! no identity and no state folder. `docs/inventory.md` says what it means.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use rustix::fs::Dir;
use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode};
use crate::look::{Here, Progress};
use crate::model::{
    Desired, Digest, Identity, LinkName, Millis, Observed, OwnerRecord, PackageFile, PackageName,
    Pairing, Place, ProductId, RunId, SKILL_FILE, TakeOver, TargetId, link_to, split,
};
use crate::plan::{self, observe, open_folder, read_identity, real_root, settled};
use crate::store::Store;

/// Where Fleet may place something here, and for whom.
#[derive(Clone, Debug)]
pub struct Places {
    identity: Identity,
    /// For each product its skills folder.
    products: BTreeMap<ProductId, String>,
    /// For each product that has them, the file with its instructions.
    instructions: BTreeMap<ProductId, String>,
}

impl Places {
    /// What the configuration says about this computer. An error if it is about another.
    pub fn of(root: &Path, desired: &Desired, id: &TargetId) -> Result<Self, Error> {
        let target = plan::target(desired, id)?;
        let known = Store::open_existing(root)?.map(|store| read_identity(&store));
        let identity = plan::here(target, id, &desired.owner, known.transpose()?.flatten())?;
        let files = target.instructions.iter();
        Ok(Self {
            identity,
            products: target.products.clone(),
            instructions: files
                .map(|(id, text)| (id.clone(), text.file.clone()))
                .collect(),
        })
    }

    /// What this computer agreed on with a controller, whatever that one asks.
    pub(crate) fn agreed(pairing: Pairing, identity: Identity) -> Self {
        Self {
            identity,
            products: pairing.products,
            instructions: pairing.instructions,
        }
    }

    fn all(&self) -> impl Iterator<Item = (&ProductId, &String, bool)> {
        let skills = self.products.iter().map(|(id, path)| (id, path, false));
        let texts = self.instructions.iter().map(|(id, path)| (id, path, true));
        skills.chain(texts)
    }
}

/// One name of one product.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct One {
    pub product: ProductId,
    pub name: LinkName,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placed {
    pub now_ms: Millis,
    /// Why nothing can be placed at all, because of an earlier run.
    pub unsettled: Option<Error>,
    pub folders: Vec<Folder>,
    pub items: Vec<Item>,
}

/// A skills folder, or a file with instructions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folder {
    pub product: ProductId,
    pub path: String,
    pub is_instructions: bool,
    /// Why Fleet cannot use it. Then none of what is there is in `items`.
    pub error: Option<Error>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub product: ProductId,
    /// It can hold any character.
    pub name: String,
    pub path: String,
    pub is_instructions: bool,
    pub holds: Holds,
    /// Whether it is, or leads to, something that a program can take for a skill or for
    /// instructions.
    pub is_usable: bool,
    /// What Fleet last placed there, unless that is certainly gone.
    pub release: Option<Release>,
    /// Why Fleet leaves it alone.
    pub reason: Option<Error>,
    /// The files of `release`. Only if the question was about this one.
    pub files: Option<Vec<PackageFile>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Holds {
    /// Exactly what Fleet placed there.
    Release,
    /// What Fleet placed there, but somebody edited the files.
    Edited,
    /// Something that Fleet did not make.
    Foreign,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub skill: PackageName,
    pub version: String,
    pub tree: Digest,
    /// The run that placed it.
    pub run: RunId,
}

/// Looks at everything in these places, or only at `one`.
pub(crate) fn read(
    here: &Here<'_>,
    one: Option<&One>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Placed, Error> {
    let places = here.places.ok_or_else(|| {
        let message = "nobody said which folders this is about";
        Error::new(ErrorCode::Internal, message)
    })?;
    let now_ms = (here.clock)();
    let store = Store::open_existing(here.root)?;
    let root = real_root(here.root)?;
    let (mut folders, mut items) = (Vec::new(), Vec::new());
    let mut progress = Progress::default();
    for (product, path, is_instructions) in places.all() {
        if one.is_some_and(|one| {
            one.product != *product || one.name.is_instructions() != is_instructions
        }) {
            continue;
        }
        let found = match is_instructions {
            true => split(path).map(|(folder, name)| (folder, vec![name.to_string().into()])),
            false => names(path, &root).map(|names| (path.as_str(), names)),
        };
        let mut error = None;
        let (folder, names) = found.unwrap_or_else(|e| {
            error = Some(e);
            (path, Vec::new())
        });
        for file in names {
            // Only for people if it is not UTF-8. Fleet never placed that.
            let name = file.to_string_lossy().into_owned();
            if one.is_some_and(|one| one.name.as_str() != name) {
                continue;
            }
            progress.items += 1;
            progress.at = Some(format!("{folder}/{name}"));
            tell(progress.clone())?;
            let place = Named {
                product,
                folder,
                file: &file,
                name,
                is_instructions,
            };
            match look(
                store.as_ref(),
                here.root,
                &places.identity,
                place,
                one.is_some(),
            ) {
                Ok(item) => items.extend(item),
                Err(e) => error = Some(e),
            }
        }
        folders.push(Folder {
            product: product.clone(),
            path: path.clone(),
            is_instructions,
            error,
        });
    }
    Ok(Placed {
        now_ms,
        unsettled: store.as_ref().and_then(|store| settled(store).err()),
        folders,
        items,
    })
}

/// Every name in a skills folder. One that begins with a dot belongs to the program.
fn names(path: &str, root: &Path) -> Result<Vec<OsString>, Error> {
    let (_, dir) = open_folder(path, root)?;
    let failed = |e| Error::new(ErrorCode::Unreadable, format!("{path}: {e}"));
    let mut names = Vec::new();
    for entry in Dir::read_from(&dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name().to_bytes();
        if !name.starts_with(b".") {
            names.push(OsStr::from_bytes(name).to_owned());
        }
    }
    names.sort();
    Ok(names)
}

struct Named<'a> {
    product: &'a ProductId,
    folder: &'a str,
    /// What it is really called.
    file: &'a OsStr,
    name: String,
    is_instructions: bool,
}

/// `None` if there is nothing. An error is about the folder.
fn look(
    store: Option<&Store>,
    root: &Path,
    identity: &Identity,
    at: Named<'_>,
    with_files: bool,
) -> Result<Option<Item>, Error> {
    let path = format!("{}/{}", at.folder, at.name);
    let mut usable = Path::new(at.folder).join(at.file);
    if !at.is_instructions {
        usable.push(SKILL_FILE);
    }
    let mut item = Item {
        product: at.product.clone(),
        is_usable: usable.is_file(),
        path,
        is_instructions: at.is_instructions,
        holds: Holds::Foreign,
        release: None,
        reason: None,
        files: None,
        name: at.name,
    };
    // Fleet can never have placed anything under another kind of name.
    let Ok(name) = item.name.parse::<LinkName>() else {
        return Ok(Some(item));
    };
    let names = [(name.clone(), None)];
    let observed = observe(store, root, at.folder, &names, TakeOver::Nothing)?;
    let folder = observed.folder.as_ref().map_err(|e| e.reason.clone())?;
    item.path = folder.at(&name);
    if observed
        .links
        .get(&name)
        .is_none_or(|link| link.place == Place::Absent)
    {
        return Ok(None);
    }
    let record = record(&observed, &name);
    item.holds = match (observed.managed(&name, identity), record) {
        (Ok(Some(_)), _) => Holds::Release,
        (Err(e), Some(_)) if is_edit(&e) => {
            item.reason = Some(e);
            Holds::Edited
        }
        (Err(e), _) => {
            item.reason = Some(e);
            return Ok(Some(item));
        }
        // It went away just now.
        (Ok(None), _) => return Ok(None),
    };
    if let Some(record) = record {
        let package = &record.package;
        item.release = Some(Release {
            skill: package.name.clone(),
            version: package.version.clone(),
            tree: package.tree.clone(),
            run: record.run.clone(),
        });
        item.files = with_files.then(|| package.files.clone());
    }
    Ok(Some(item))
}

fn is_edit(e: &Error) -> bool {
    matches!(
        e.code,
        ErrorCode::ModifiedRelease | ErrorCode::MissingRelease
    )
}

/// The record of what this link leads to.
fn record<'a>(observed: &'a Observed, name: &LinkName) -> Option<&'a OwnerRecord> {
    let link = observed.links.get(name)?;
    let record = &link.recorded.as_ref().ok()?.as_ref()?.record;
    let text = link_to(&observed.releases, name, &record.package.tree);
    (link.place == Place::Link(text)).then_some(record)
}
