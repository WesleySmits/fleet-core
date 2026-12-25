//! Adds a target, or products to one, at the end of `fleet.toml`. Every byte that is there
//! already stays as it is.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use super::pin::{Edits, write};
use super::{File, LOCK_FILE, Location, check, check_size, config_in, parse, read, read_text};
use crate::error::{Error, ErrorCode};
use crate::model::{Desired, Platform, ProductId, RelativePath, Route, TargetId};

/// What has to come in the configuration.
pub struct Entry<'a> {
    pub target: &'a TargetId,
    /// `None` if the target is in it already.
    pub is_new: Option<(Platform, &'a Route)>,
    /// The new products with their skills folders.
    pub products: &'a BTreeMap<ProductId, String>,
    /// The products that get general instructions: the file for them, and their parts.
    pub instructions: BTreeMap<&'a ProductId, (&'a str, &'a [RelativePath])>,
    /// The new target, or the new products, get the profiles that this one has.
    pub like: Option<&'a TargetId>,
}

/// A configuration that was checked as a whole, and is not on disk yet.
pub struct Draft {
    location: Location,
    old: String,
    new: String,
    pub desired: Desired,
}

pub enum Drafted {
    Fits(Box<Draft>),
    /// It cannot be added as text. Somebody has to put these lines in it.
    ByHand {
        lines: String,
        reason: String,
    },
}

/// Changes nothing. An error if the configuration cannot be read.
pub fn extend(location: &Location, entry: &Entry<'_>) -> Result<Drafted, Error> {
    let old = read_text(Path::new(&location.path))
        .map_err(|(_, (code, reason))| Error::new(code, format!("{} {reason}", location.path)))?;
    let mut problems = Vec::new();
    let config = parse::config(&old, &mut problems);
    let lines = lines(entry, config.as_ref());

    let mut edits = Edits::new(&old);
    edits
        .list
        .push((old.len()..old.len(), format!("\n{lines}")));
    let (new, _) = edits.apply();
    let folder = location.folder();
    let desired = match check_size(new.as_bytes()) {
        Ok(()) => {
            let config = config_in(location, &new, &mut problems);
            let lock = read(File::Lock, &folder.join(LOCK_FILE), &mut problems);
            check(folder, config, lock.as_deref(), &mut problems)
        }
        Err(_) => None,
    };
    // And it says what was meant.
    let is_right = |desired: &Desired| {
        desired.targets.get(entry.target).is_some_and(|target| {
            let has = |(name, folder)| target.products.get(name) == Some(folder);
            let reads = |(name, (file, parts)): (&&ProductId, &(&str, &[RelativePath]))| {
                let text = target.instructions.get(*name);
                text.is_some_and(|text| text.file == *file && text.parts == *parts)
            };
            let is_new = entry.is_new.map(|(_, route)| route);
            entry.products.iter().all(has)
                && entry.instructions.iter().all(reads)
                && is_new.is_none_or(|it| target.route.as_ref() == Some(it))
        })
    };
    Ok(match desired.filter(is_right) {
        Some(desired) => Drafted::Fits(Box::new(Draft {
            location: location.clone(),
            old,
            new,
            desired,
        })),
        None => Drafted::ByHand {
            lines,
            reason: match problems.into_iter().next() {
                Some(problem) => problem.message,
                None => "it would not say the same after that".into(),
            },
        },
    })
}

impl Draft {
    /// An error if somebody changed the file since it was read.
    pub fn is_current(&self) -> Result<(), Error> {
        let path = &self.location.path;
        match read_text(Path::new(path)).is_ok_and(|now| now == self.old) {
            true => Ok(()),
            false => {
                let message = format!("{path} was changed in the meantime");
                Err(Error::new(ErrorCode::Busy, message))
            }
        }
    }

    /// Replaces the file in one step, unless somebody changed it since it was read.
    pub fn save(&self) -> Result<(), Error> {
        let path = Path::new(&self.location.path);
        write(&self.location, path, Some(&self.old), &self.new)
    }
}

fn lines(entry: &Entry<'_>, config: Option<&parse::Config>) -> String {
    let like = config.zip(entry.like);
    let (profiles, extra) = like
        .map(|(config, id)| config.profiles_of(id))
        .unwrap_or_default();
    let mut text = String::new();
    let id = entry.target;
    if let Some((platform, route)) = entry.is_new {
        let _ = write!(
            text,
            "[targets.{id}]\nplatform = \"{}\"\ntransport = \"ssh\"\nssh = {}\nfleet = {}\n",
            platform.name(),
            quote(&route.host),
            quote(&route.fleet)
        );
        if let Some(path) = &route.ssh_config {
            let _ = writeln!(text, "ssh_config = {}", quote(path));
        }
        let _ = writeln!(text, "profiles = [{}]", list(&profiles));
    }
    let names = entry
        .products
        .keys()
        .chain(entry.instructions.keys().copied());
    for name in names.collect::<BTreeSet<_>>() {
        if let Some(folder) = entry.products.get(name) {
            let folder = quote(folder);
            let _ = writeln!(text, "\n[targets.{id}.products.{name}]\nskills = {folder}");
            if let Some(own) = extra.get(name) {
                let _ = writeln!(text, "profiles = [{}]", list(own));
            }
        }
        if let Some((file, parts)) = entry.instructions.get(name) {
            let parts: Vec<_> = parts.iter().map(RelativePath::as_str).collect();
            let (file, parts) = (quote(file), list(&parts));
            let _ = writeln!(
                text,
                "\n[targets.{id}.products.{name}.instructions]\nfile = {file}\nparts = [{parts}]"
            );
        }
    }
    text.trim_start().to_owned()
}

fn list(names: &[&str]) -> String {
    let names: Vec<_> = names.iter().map(|name| quote(name)).collect();
    names.join(", ")
}

/// A string of JSON means the same in TOML.
fn quote(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}
