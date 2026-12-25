//! The general instructions that the tools have already. Each distinct text becomes one
//! file next to the configuration. Nothing merges them, and nothing shows what they say.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Base, Here, LeftAlone, Now, SharedText, Tool, Waiting, find, together};
use crate::config::{self, unreadable};
use crate::error::{Error, ErrorCode};
use crate::model::{Digest, Instructions, ProductId, RelativePath, reserved};
use crate::products::{KNOWN, Known};

/// Next to the configuration.
pub(super) const FOLDER: &str = "instructions";

/// What is shown of a text, and the text itself.
#[derive(Clone, PartialEq, Serialize)]
pub struct NewText {
    pub shown: SharedText,
    pub text: String,
}

/// What the tools have, and what that means for the configuration.
pub(super) struct Texts {
    /// Those that a tool gets which has none in the configuration.
    pub new: Vec<NewText>,
    /// The tools that keep having none, because the others do not all have the same.
    pub without: Vec<ProductId>,
    pub common: Common,
}

/// What the texts of the tools have in common, which decides who gets which.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Common {
    /// They are the same, so a tool without one gets it too.
    All,
    /// Only what is at the end differs, and nobody sees that.
    AllButTheEnd,
    /// There is one, but another tool has something that Fleet leaves alone.
    Unknown,
    Nothing,
}

/// A tool that can get a text.
struct Taker {
    tool: ProductId,
    file: String,
    /// What it has now.
    text: Option<String>,
}

impl Taker {
    /// Whether this place is its own file, and not only what a link leads to.
    fn is_file_at(&self, place: &Path) -> bool {
        let file = Path::new(&self.file);
        !file.is_symlink() && find::is_one_place(file, place)
    }
}

/// Adds the texts of these tools to what is wanted. First it finds out who can get one at
/// all, because that decides about everything after it.
pub(super) fn choose(
    now: &Now<'_>,
    base: &mut Base,
    tools: &[Tool],
    (waiting, left_alone): (&mut Vec<Waiting>, &mut Vec<LeftAlone>),
) -> Result<Texts, Error> {
    let (takers, has_other) = takers(now, base, tools, left_alone)?;
    let mut all: Vec<NewText> = Vec::new();
    for known in base.target().instructions.values() {
        let parts = known.parts.iter().map(ToString::to_string).collect();
        if all.iter().all(|one| one.text != known.text) {
            all.push(new_text(known.text.clone(), parts));
        }
    }
    wait(now, base, tools, (waiting, left_alone))?;
    for Taker { tool, file, text } in &takers {
        let Some(text) = text else {
            continue;
        };
        let at = all.iter().position(|one| one.text == *text);
        let at = at.unwrap_or_else(|| {
            all.push(new_text(text.clone(), Vec::new()));
            all.len() - 1
        });
        let shown = &mut all[at].shown;
        shown.from.push(file.clone());
        shown.had_by.push(tool.clone());
        if let Some(to) = leads_out(file, &takers).filter(|to| !shown.links.contains(to)) {
            shown.links.push(to);
        }
    }
    let common = Common::of(&all, has_other);
    let mut without = Vec::new();
    for Taker { tool, file, .. } in takers.iter().filter(|taker| taker.text.is_none()) {
        match &mut all[..] {
            [NewText { shown, .. }] if common == Common::All => {
                shown.to.push(file.clone());
                shown.new_for.push(tool.clone());
            }
            [] => {}
            _ => without.push(tool.clone()),
        }
    }
    for at in 0..all.len() {
        if all[at].shown.parts.is_empty() {
            let (part, is_copied) = part(now.here, &all, at, (common, &takers));
            all[at].shown.parts = vec![part];
            all[at].shown.is_copied = is_copied;
        }
        let NewText { shown, text } = &all[at];
        let parts = shown.parts.iter().map(|part| part.parse());
        let parts = parts.collect::<Result<Vec<_>, _>>()?;
        for Taker { tool, file, .. } in takers.iter().filter(|taker| shown.is_for(&taker.tool)) {
            let instructions = Instructions {
                file: file.clone(),
                text: text.clone(),
                parts: parts.clone(),
            };
            let wanted = &mut base.target_mut().instructions;
            wanted.insert(tool.clone(), instructions);
        }
    }
    all.retain(|one| !one.shown.had_by.is_empty() || !one.shown.new_for.is_empty());
    Ok(Texts {
        new: all,
        without,
        common,
    })
}

/// The tools without a text in the configuration that can get one, and whether another one
/// has something that no text can be compared with.
fn takers(
    now: &Now<'_>,
    base: &mut Base,
    tools: &[Tool],
    left_alone: &mut Vec<LeftAlone>,
) -> Result<(Vec<Taker>, bool), Error> {
    let (mut takers, mut has_other) = (Vec::new(), false);
    for (tool, known) in products(now.here, base, tools)? {
        let place = place(now.here, known)?;
        // The configuration knows about a link to a release, or the owner took it out.
        if std::fs::read_link(&place).is_ok_and(|to| to.starts_with(&now.releases)) {
            continue;
        }
        let file = place.to_string_lossy().into_owned();
        let (left, is_other) = match own(now.here, tool, known, &place)? {
            Err(left) => {
                let is_there = Path::new(&left.paths[0]).symlink_metadata().is_ok();
                // Whoever has an empty file has no other text than the rest.
                let is_empty = left.reason.code == ErrorCode::InvalidValue;
                (left, is_there && !is_empty)
            }
            Ok(text) => {
                // Which text it is does not count if there is none yet.
                let wanted = Instructions {
                    file: file.clone(),
                    text: text.clone().unwrap_or_default(),
                    parts: Vec::new(),
                };
                let all = &mut base.target_mut().instructions;
                all.insert(tool.name.clone(), wanted);
                let refused = refused(now, base, tool, &file);
                base.target_mut().instructions.remove(&tool.name);
                let Some(left) = refused?.flatten() else {
                    let tool = tool.name.clone();
                    takers.push(Taker { tool, file, text });
                    continue;
                };
                (left, text.is_some())
            }
        };
        has_other |= is_other;
        left_alone.push(left);
    }
    Ok((takers, has_other))
}

/// Finds the texts of the configuration that are not in their place yet.
fn wait(
    now: &Now<'_>,
    base: &Base,
    tools: &[Tool],
    (waiting, left_alone): (&mut Vec<Waiting>, &mut Vec<LeftAlone>),
) -> Result<(), Error> {
    for tool in tools {
        let Some(wanted) = base.target().instructions.get(&tool.name) else {
            continue;
        };
        match refused(now, base, tool, &wanted.file)? {
            Some(Some(left)) => left_alone.push(left),
            Some(None) => {
                let (name, at) = (reserved(&base.desired.owner)?, wanted.file.clone());
                waiting.push(Waiting::new(name, tool, at, &now.releases));
            }
            None => {}
        }
    }
    Ok(())
}

/// Why this tool cannot get its text in this file, if there is a reason. `None` if it has
/// it already.
fn refused(
    now: &Now<'_>,
    base: &Base,
    tool: &Tool,
    file: &str,
) -> Result<Option<Option<LeftAlone>>, Error> {
    let refusals = base.refusals(now, tool, &reserved(&base.desired.owner)?)?;
    let left = |(path, reason)| LeftAlone {
        what: file_name(Path::new(file)),
        paths: vec![path],
        reason,
    };
    Ok(refusals.map(|all| together(&all).map(left)))
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// Where this file is, if it is a link to something that does not get a text of Fleet
/// itself.
fn leads_out(file: &str, takers: &[Taker]) -> Option<String> {
    if !Path::new(file).is_symlink() {
        return None;
    }
    let to = std::fs::canonicalize(file).ok()?;
    let is_replaced = takers.iter().any(|taker| taker.is_file_at(&to));
    (!is_replaced).then(|| to.to_string_lossy().into_owned())
}

impl Common {
    fn of(all: &[NewText], has_other: bool) -> Self {
        let mut ends = all.iter().map(|one| one.text.trim_end());
        let first = ends.next();
        match all {
            [] | [_] if !has_other => Self::All,
            [] | [_] => Self::Unknown,
            _ if !has_other && ends.all(|text| Some(text) == first) => Self::AllButTheEnd,
            _ => Self::Nothing,
        }
    }
}

impl Texts {
    /// The parts that this tool gets, if it has none in the configuration yet.
    pub fn parts(&self, tool: &ProductId) -> Option<&[String]> {
        let mut shown = self.new.iter().map(|one| &one.shown);
        shown
            .find(|shown| shown.is_for(tool))
            .map(|shown| &shown.parts[..])
    }
}

impl SharedText {
    fn is_for(&self, tool: &ProductId) -> bool {
        self.had_by.contains(tool) || self.new_for.contains(tool)
    }
}

fn new_text(text: String, parts: Vec<String>) -> NewText {
    let shown = SharedText {
        // Those of the configuration are there.
        is_copied: !parts.is_empty(),
        parts,
        from: Vec::new(),
        links: Vec::new(),
        had_by: Vec::new(),
        new_for: Vec::new(),
        to: Vec::new(),
        has_import: has_import(&text),
        sha256: Digest::of(text.as_bytes()),
        size: text.len() as u64,
    };
    NewText { shown, text }
}

/// The files that these texts need next to the configuration.
pub(super) fn to_write(texts: &[NewText]) -> Result<BTreeMap<RelativePath, String>, Error> {
    let new = texts.iter().filter(|text| !text.shown.is_copied);
    let files = new.flat_map(|text| text.shown.parts.iter().map(|part| (part, &text.text)));
    files
        .map(|(part, text)| Ok((part.parse()?, text.clone())))
        .collect()
}

/// The tools that have no instructions in the configuration, each as Fleet knows it. One
/// with another name there is known by its skills folder.
fn products<'a>(
    here: &Here<'_>,
    base: &Base,
    tools: &'a [Tool],
) -> Result<Vec<(&'a Tool, &'static Known)>, Error> {
    let is_known = |tool: &&Tool| KNOWN.iter().any(|known| known.name == tool.name.as_str());
    let mut all = Vec::new();
    for (known, folder) in find::looked(here)? {
        let named = tools.iter().find(|tool| tool.name.as_str() == known.name);
        let skills = known.at(known.skills, &here.home()?, here.env)?;
        let tool = named.or_else(|| {
            let mut others = tools.iter().filter(|tool| !is_known(tool));
            others.find(|tool| find::is_one_place(Path::new(&tool.skills), &skills))
        });
        let has_some = |tool: &&Tool| base.target().instructions.contains_key(&tool.name);
        if let Some(tool) = tool.filter(|tool| folder.is_dir() && !has_some(tool)) {
            all.push((tool, known));
        }
    }
    Ok(all)
}

/// Where this product reads its instructions.
fn place(here: &Here<'_>, known: &Known) -> Result<PathBuf, Error> {
    let folder = known.at(known.folder, &here.home()?, here.env)?;
    // Fleet places nothing in a folder that is a link itself.
    let folder = match folder.is_symlink() {
        true => std::fs::canonicalize(&folder).unwrap_or(folder),
        false => folder,
    };
    let name = known.instructions.rsplit('/').next().unwrap_or_default();
    Ok(folder.join(name))
}

/// The text that a tool has in this file, if there is one, or why Fleet leaves it alone.
fn own(
    here: &Here<'_>,
    tool: &Tool,
    known: &Known,
    file: &Path,
) -> Result<Result<Option<String>, LeftAlone>, Error> {
    let left = |path: &Path, code, why: String| {
        Ok(Err(LeftAlone {
            what: file_name(path),
            paths: vec![path.to_string_lossy().into_owned()],
            reason: Error::new(code, why),
        }))
    };
    let folder = file.parent().unwrap_or(file);
    if let Some(name) = known.read_first {
        let first = folder.join(name);
        if std::fs::metadata(&first).is_ok_and(|found| found.len() > 0) {
            let why = format!(
                "it goes before the file that Fleet would place for {}",
                known.name
            );
            return left(&first, ErrorCode::NameConflict, why);
        }
    }
    let skills = known.at(known.skills, &here.home()?, here.env)?;
    if !find::is_one_place(Path::new(&tool.skills), &skills) {
        let why = format!(
            "the configuration has another skills folder for {}, so this may not be the file that \
             goes with it. Add it to the configuration yourself if it is",
            tool.name
        );
        return left(file, ErrorCode::NameConflict, why);
    }
    if let Err(e) = find::may_change(folder) {
        let why = format!("Fleet cannot place anything next to it: {e}");
        return left(file, ErrorCode::NotPermitted, why);
    }
    match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Ok(None)),
        _ => {}
    }
    // An import can be next to the link or next to the file that it leads to.
    let real = std::fs::canonicalize(file).ok();
    let real = real.as_deref().and_then(Path::parent).unwrap_or(folder);
    match config::text_in(file) {
        Err((code, why)) => left(file, code, format!("it {why}")),
        Ok(text) if text.starts_with('\u{feff}') => {
            let why = "it begins with an invisible byte order mark; save it without one";
            left(file, ErrorCode::InvalidSyntax, why.into())
        }
        Ok(text) if would_break(&text, &[folder, real]) => {
            let why = "it imports a file with '@' and a relative path, which would not work from \
                       another folder. Use the full path or one that begins with '~/'";
            left(file, ErrorCode::UnsafePath, why.into())
        }
        Ok(text) => Ok(Ok(Some(text))),
    }
}

/// The paths behind an `@` in a text. Not every word with an `@` is an import.
fn after_at(text: &str) -> impl Iterator<Item = String> {
    // A backslash keeps a path with a space together.
    let text = text.replace("\\ ", "\0");
    let words = text.split_whitespace().filter_map(|word| {
        let path = word.trim_start_matches(['(', '`', '"', '\'', '*', '-']);
        let path = path.strip_prefix('@')?;
        let path = path.trim_end_matches([')', '`', '"', '\'', '*', '.', ',', ';', ':']);
        (!path.is_empty()).then(|| path.replace('\0', " "))
    });
    words.collect::<Vec<_>>().into_iter()
}

fn is_text(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|end| end == "md")
}

/// Whether a text takes in a file by a path from one of these folders, where it is now.
fn would_break(text: &str, folders: &[&Path]) -> bool {
    let mut paths = after_at(text).filter(|path| !path.starts_with(['/', '~']));
    paths.any(|path| is_text(&path) || folders.iter().any(|folder| folder.join(&path).exists()))
}

/// Whether a text takes in a file by a path that is good everywhere.
fn has_import(text: &str) -> bool {
    let mut paths = after_at(text).filter(|path| path.starts_with(['/', '~']));
    paths.any(|path| is_text(&path) || Path::new(&path).is_file())
}

/// The file for this text, and whether it is there already. One with another text stays.
fn part(
    here: &Here<'_>,
    all: &[NewText],
    at: usize,
    (common, takers): (Common, &[Taker]),
) -> (String, bool) {
    let had_by: Vec<_> = all[at].shown.had_by.iter().map(ProductId::as_str).collect();
    let name = match common {
        Common::All => "general".to_owned(),
        _ => had_by.join("-"),
    };
    let mut number = 1;
    loop {
        let part = match number {
            1 => format!("{FOLDER}/{name}.md"),
            _ => format!("{FOLDER}/{name}-{number}.md"),
        };
        number += 1;
        if all.iter().any(|other| other.shown.parts.contains(&part)) {
            continue;
        }
        let place = here.location.folder().join(&part);
        // A file that makes place for a link cannot be the one that it leads to.
        match std::fs::symlink_metadata(&place) {
            Err(e) if unreadable(&e).0 == ErrorCode::MissingFile => return (part, false),
            Ok(found)
                if found.is_file()
                    && !takers.iter().any(|taker| taker.is_file_at(&place))
                    && std::fs::read(&place).is_ok_and(|text| text == all[at].text.as_bytes()) =>
            {
                return (part, true);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_relative_path_is_an_import_that_would_break() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("my rules")).unwrap();
        let folders = [Path::new("/"), folder.path()];
        for text in [
            "@RULES.md",
            "See @docs/a.md.",
            "- `@x.md`",
            "a\n@./my\\ rules\n",
            "@my\\ own\\ rules.md",
        ] {
            assert!(would_break(text, &folders), "{text}");
        }
        for text in [
            "",
            "@",
            "Ask @alice or alice@example.com.",
            "Read @~/rules.md and @/etc/rules.md",
            "Use `@types/node`.",
        ] {
            assert!(!would_break(text, &folders), "{text}");
            assert_eq!(has_import(text), text.contains("/etc/"), "{text}");
        }
    }
}
