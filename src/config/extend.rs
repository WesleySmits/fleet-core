//! Adds a target, or products to one, to `fleet.toml`. Every byte that is there already
//! stays as it is.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::insert::{Line, Setting, insert, written};
use super::pin::write;
use super::{Checked, Location, Scope, load_as, parse, read_text};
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
    /// Whether this computer has instructions, also for a product that is not there.
    pub has_text: bool,
    /// The new target, or the new products, get the profiles that this one has. If there
    /// is none, a new target gets the only profile, or none if there are only instructions.
    pub like: Option<&'a TargetId>,
}

/// A configuration that was checked as a whole, and is not on disk yet.
pub struct Draft {
    location: Location,
    old: String,
    new: String,
    /// What is new in the file.
    pub lines: String,
    pub desired: Desired,
}

pub enum Drafted {
    Fits(Box<Draft>),
    /// It cannot be added as text. Somebody has to put these lines in it.
    ByHand {
        lines: String,
        reason: String,
    },
    /// Nothing says which of these profiles the new target gets. The lines have all of them.
    NoChoice {
        lines: String,
        profiles: Vec<String>,
    },
}

/// Changes nothing. An error if the configuration cannot be read.
pub fn extend(location: &Location, entry: &Entry<'_>) -> Result<Drafted, Error> {
    let old = read_text(Path::new(&location.path))
        .map_err(|(_, (code, reason))| Error::new(code, format!("{} {reason}", location.path)))?;
    let config = parse::config(&old, &mut Vec::new());
    let like = config.as_ref().zip(entry.like);
    let like = like.map(|(config, id)| config.profiles_of(id));
    let like = like.filter(|(all, own)| !(all.is_empty() && own.values().all(Vec::is_empty)));
    let is_known = like.is_some() || entry.is_new.is_none();
    let known = config.iter().flat_map(|config| config.profiles.keys());
    let known: Vec<_> = known.map(String::as_str).collect();
    // Without any profile, only the general instructions can be meant.
    let is_only_text = known.is_empty() && entry.has_text;
    let is_clear = is_known || config.is_none() || known.len() == 1 || is_only_text;
    let new_lines = lines(entry, like.unwrap_or((known.clone(), BTreeMap::new())));
    let lines = written(&new_lines).trim_start().to_owned();
    if !is_clear {
        let profiles = known.into_iter().map(str::to_owned).collect();
        return Ok(Drafted::NoChoice { lines, profiles });
    }
    let by_hand = |lines, reason: &str| {
        let reason = reason.to_owned();
        Ok(Drafted::ByHand { lines, reason })
    };
    let Some(new) = insert(&old, &new_lines) else {
        return by_hand(lines, "it is written in a way that does not allow that");
    };
    let checked = read_as(location, &new);
    let Some(desired) = checked.desired else {
        let problem = checked.report.problems.first();
        let reason = problem.map_or("it has a problem", |problem| &problem.message);
        return by_hand(lines, reason);
    };
    Ok(Drafted::Fits(Box::new(Draft {
        location: location.clone(),
        old,
        new,
        lines,
        desired,
    })))
}

/// What the check says if this is the text of the configuration file.
fn read_as(location: &Location, text: &str) -> Checked {
    let scope = Scope {
        config: Some(text),
        ..Scope::default()
    };
    load_as(location, scope)
}

impl Draft {
    /// The same configuration with the lock file and the instructions as they are now.
    pub fn read_again(&self) -> Option<Desired> {
        read_as(&self.location, &self.new).desired
    }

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

/// The profiles of a target, and those of each product that has its own.
type Profiles<'a> = (Vec<&'a str>, BTreeMap<&'a ProductId, Vec<&'a str>>);

fn lines(entry: &Entry<'_>, (profiles, extra): Profiles<'_>) -> Vec<Line> {
    let id = entry.target.as_str();
    let text = |text: &str| Setting::Text(text.to_owned());
    let list = |list: &[&str]| Setting::List(list.iter().map(|&name| name.to_owned()).collect());
    let mut lines = Vec::new();
    let mut add = |table: &[&str], key, value| lines.push(Line::new(table, key, value));
    if let Some((platform, route)) = entry.is_new {
        let table = ["targets", id];
        add(&table, "platform", text(platform.name()));
        add(&table, "transport", text("ssh"));
        add(&table, "ssh", text(&route.host));
        add(&table, "fleet", text(&route.fleet));
        if let Some(path) = &route.ssh_config {
            add(&table, "ssh_config", text(path));
        }
        add(&table, "profiles", list(&profiles));
    }
    let names = entry
        .products
        .keys()
        .chain(entry.instructions.keys().copied());
    for name in names.collect::<BTreeSet<_>>() {
        let table = ["targets", id, "products", name.as_str()];
        if let Some(folder) = entry.products.get(name) {
            add(&table, "skills", text(folder));
            if let Some(own) = extra.get(name) {
                add(&table, "profiles", list(own));
            }
        }
        if let Some((file, parts)) = entry.instructions.get(name) {
            let table = [&table[..], &["instructions"]].concat();
            let parts: Vec<_> = parts.iter().map(RelativePath::as_str).collect();
            add(&table, "file", text(file));
            add(&table, "parts", list(&parts));
        }
    }
    lines
}
