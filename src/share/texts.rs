//! The general instructions that the tools have already. Each distinct text becomes one
//! file next to the configuration. Nothing merges them, and nothing shows what they say.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::{Base, Here, LeftAlone, SharedText, Tool, find, folder_of, together};
use crate::config::{self, unreadable};
use crate::error::{Error, ErrorCode};
use crate::model::{Digest, Instructions, LinkName, ProductId, Refusal, RelativePath};
use crate::plan::real_root;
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
#[derive(Default)]
pub(super) struct Texts {
    /// Those that a tool gets which has none in the configuration.
    pub new: Vec<NewText>,
    /// The tools that keep having none, because the others do not all have the same.
    pub without: Vec<ProductId>,
    pub is_one: bool,
    pub left_alone: Vec<LeftAlone>,
}

/// What is in the place where a tool reads its instructions.
enum Own {
    Nothing,
    /// A link to a release. The configuration knows about it or the owner took it out.
    Placed,
    Text(String),
    /// Whoever has an empty file has no other text than the rest.
    Refused {
        path: PathBuf,
        reason: Error,
        is_empty: bool,
    },
}

/// Adds the texts of these tools to what is wanted.
pub(super) fn choose(here: &Here<'_>, base: &mut Base, tools: &[Tool]) -> Result<Texts, Error> {
    let releases = real_root(here.root)?.join("releases");
    let mut found = Texts::default();
    let mut all: Vec<NewText> = Vec::new();
    for known in base.target().instructions.values() {
        let parts = known.parts.iter().map(ToString::to_string).collect();
        if all.iter().all(|one| one.text != known.text) {
            all.push(new_text(known.text.clone(), parts));
        }
    }
    let (mut chosen, mut has_other, mut links) = (Vec::new(), false, Vec::new());
    for (tool, known) in products(here, base, tools)? {
        let folder = known.at(known.folder, &here.home()?, here.env)?;
        // Fleet places nothing in a folder that is a link itself.
        let folder = match folder.is_symlink() {
            true => std::fs::canonicalize(&folder).unwrap_or(folder),
            false => folder,
        };
        let name = known.instructions.rsplit('/').next().unwrap_or_default();
        let place = folder.join(name);
        let file = place.to_string_lossy().into_owned();
        match own(known, &folder, &place, &releases) {
            Own::Placed => {}
            Own::Nothing => found.without.push(tool.clone()),
            Own::Text(text) => {
                let at = all.iter().position(|one| one.text == text);
                let at = at.unwrap_or_else(|| {
                    all.push(new_text(text, Vec::new()));
                    all.len() - 1
                });
                all[at].shown.from.push(file.clone());
                all[at].shown.had_by.push(tool.clone());
                if place.is_symlink() {
                    let to = std::fs::canonicalize(&place).ok();
                    links.extend(to.map(|to| (at, to)));
                }
            }
            Own::Refused {
                path,
                reason,
                is_empty,
            } => {
                has_other |= !is_empty;
                let what = path.file_name().unwrap_or_default().to_string_lossy();
                found.left_alone.push(LeftAlone {
                    what: what.into_owned(),
                    paths: vec![path.to_string_lossy().into_owned()],
                    reason,
                });
            }
        }
        chosen.push((tool, file));
    }
    // A link to the file of another tool leads to what is replaced itself.
    for (at, to) in links {
        let is_own = |(_, file): &(ProductId, String)| {
            std::fs::canonicalize(file).is_ok_and(|real| real == to)
                && !Path::new(file).is_symlink()
        };
        let to = to.to_string_lossy().into_owned();
        let known = &mut all[at].shown.links;
        if !chosen.iter().any(is_own) && !known.contains(&to) {
            known.push(to);
        }
    }
    found.is_one = all.len() == 1 && !has_other;
    if found.is_one {
        all[0].shown.new_for = std::mem::take(&mut found.without);
    } else if all.is_empty() {
        found.without.clear();
    }
    for at in 0..all.len() {
        if all[at].shown.parts.is_empty() {
            let (part, is_copied) = part(here, &all, at, found.is_one);
            all[at].shown.parts = vec![part];
            all[at].shown.is_copied = is_copied;
        }
        let NewText { shown, text } = &all[at];
        let parts = shown.parts.iter().map(|part| part.parse());
        let parts = parts.collect::<Result<Vec<_>, _>>()?;
        for (tool, file) in chosen.iter().filter(|(tool, _)| shown.is_for(tool)) {
            let instructions = Instructions {
                file: file.clone(),
                text: text.clone(),
                parts: parts.clone(),
            };
            let wanted = &mut base.target_mut().instructions;
            wanted.insert(tool.clone(), instructions);
        }
    }
    all.retain(|one| one.shown.is_used());
    found.new = all;
    Ok(found)
}

impl Texts {
    /// Whether the configuration has a text for this tool that is not there yet. A tool that
    /// cannot get its text is left alone. `refused` is the answer for `link`, as in
    /// [`Base::refusals`].
    pub fn is_waiting(
        &mut self,
        base: &mut Base,
        tool: &ProductId,
        link: &LinkName,
        refused: Option<&[Refusal]>,
    ) -> bool {
        let is_new = self.parts(tool).is_some();
        let Some((path, reason)) = refused.and_then(together) else {
            return refused.is_some() && !is_new;
        };
        if is_new {
            self.forget(base, tool);
        }
        self.left_alone.push(LeftAlone {
            what: link.as_str().into(),
            paths: vec![path],
            reason,
        });
        false
    }

    /// This tool cannot get what [`choose`] gave it.
    fn forget(&mut self, base: &mut Base, tool: &ProductId) {
        base.target_mut().instructions.remove(tool);
        for NewText { shown, .. } in &mut self.new {
            if let Some(at) = shown.had_by.iter().position(|had| had == tool) {
                shown.had_by.remove(at);
                shown.from.remove(at);
            }
            shown.new_for.retain(|new| new != tool);
        }
        self.new.retain(|one| one.shown.is_used());
    }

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

    fn is_used(&self) -> bool {
        !self.had_by.is_empty() || !self.new_for.is_empty()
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
fn products(
    here: &Here<'_>,
    base: &Base,
    tools: &[Tool],
) -> Result<Vec<(ProductId, &'static Known)>, Error> {
    let is_known = |tool: &&Tool| KNOWN.iter().any(|known| known.name == tool.name.as_str());
    let mut all = Vec::new();
    for (known, folder) in find::looked(here)? {
        let skills = known.at(known.skills, &here.home()?, here.env)?;
        let named = tools.iter().find(|tool| tool.name.as_str() == known.name);
        let tool = named.or_else(|| {
            let mut others = tools.iter().filter(|tool| !is_known(tool));
            others.find(|tool| find::is_one_place(Path::new(&tool.skills), &skills))
        });
        let has_some = |tool: &&Tool| base.target().instructions.contains_key(&tool.name);
        if let Some(tool) = tool.filter(|tool| folder.is_dir() && !has_some(tool)) {
            all.push((tool.name.clone(), known));
        }
    }
    Ok(all)
}

fn own(known: &Known, folder: &Path, file: &Path, releases: &Path) -> Own {
    let refused = |path: &Path, code, why: String| Own::Refused {
        path: path.to_owned(),
        is_empty: code == ErrorCode::InvalidValue,
        reason: Error::new(code, why),
    };
    if let Some(name) = known.read_first {
        let first = folder.join(name);
        if std::fs::metadata(&first).is_ok_and(|found| found.len() > 0) {
            let why = format!(
                "it goes before the file that Fleet would place for {}",
                known.name
            );
            return refused(&first, ErrorCode::NameConflict, why);
        }
    }
    if std::fs::read_link(file).is_ok_and(|to| to.starts_with(releases)) {
        return Own::Placed;
    }
    if let Err(e) = find::may_change(folder) {
        let why = format!("Fleet cannot place anything next to it: {e}");
        return refused(file, ErrorCode::NotPermitted, why);
    }
    match std::fs::symlink_metadata(file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Own::Nothing,
        _ => {}
    }
    match config::text_in(file) {
        Err((code, why)) => refused(file, code, format!("it {why}")),
        Ok(text) if text.starts_with('\u{feff}') => {
            let why = "it begins with an invisible byte order mark; save it without one";
            refused(file, ErrorCode::InvalidSyntax, why.into())
        }
        Ok(text) if imports(&text, folder) => {
            let why = "it imports a file with '@' and a relative path, which would not work from \
                       another folder. Use the full path or one that begins with '~/'";
            refused(file, ErrorCode::UnsafePath, why.into())
        }
        Ok(text) => Own::Text(text),
    }
}

/// Whether the text of a file in this folder takes in another one by a relative path. Not
/// every word with an `@` does that.
fn imports(text: &str, folder: &Path) -> bool {
    text.split_whitespace().any(|word| {
        let path = word.trim_start_matches(['(', '`', '"', '\'', '*', '-']);
        let Some(path) = path.strip_prefix('@') else {
            return false;
        };
        let path = path.trim_end_matches([')', '`', '"', '\'', '*', '.', ',', ';', ':']);
        let is_relative = !path.is_empty() && !path.starts_with(['/', '~']);
        let is_file = Path::new(path).extension().is_some_and(|end| end == "md");
        is_relative && (is_file || folder.join(path).exists())
    })
}

/// The file for this text, and whether it is there already. One with another text stays.
fn part(here: &Here<'_>, all: &[NewText], at: usize, is_one: bool) -> (String, bool) {
    let had_by: Vec<_> = all[at].shown.had_by.iter().map(ProductId::as_str).collect();
    let name = match is_one {
        true => "general".to_owned(),
        false => had_by.join("-"),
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
        let place = folder_of(here).join(&part);
        match std::fs::symlink_metadata(&place) {
            Err(e) if unreadable(&e).0 == ErrorCode::MissingFile => return (part, false),
            Ok(found)
                if found.is_file()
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
        std::fs::create_dir(folder.path().join("rules")).unwrap();
        for text in ["@RULES.md", "See @docs/a.md.", "- `@x.md`", "a\n@./rules\n"] {
            assert!(imports(text, folder.path()), "{text}");
        }
        for text in [
            "",
            "@",
            "Ask @alice or alice@example.com.",
            "Read @~/rules.md and @/etc/rules.md",
            "Use `@types/node`.",
        ] {
            assert!(!imports(text, folder.path()), "{text}");
        }
    }
}
