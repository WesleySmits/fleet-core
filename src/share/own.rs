//! The skill that teaches an agent to use Fleet. It is in the program, and `fleet share`
//! puts it among the skills of the owner. From then on it is theirs, so it only gets a
//! newer text as long as nobody edited it.

use super::write::SKILLS;
use super::{Base, Here, LeftAlone, Skill, Tool};
use crate::error::Error;
use crate::model::{Digest, Package, PackageFile, SKILL_FILE, tree_digest};
use crate::plan::real_root;

pub(super) const NAME: &str = "fleet";
pub(super) const TEXT: &str = include_str!("../../skills/fleet/SKILL.md");

/// The SHA-256 of every text that was in a release, the newest last. That is how Fleet
/// knows an older text of its own from one that somebody edited. Replace the last one if
/// it was never in a release, and add one otherwise.
const RELEASED: &[&str] = &[
    // The tests need an older one.
    #[cfg(feature = "crash-test")]
    "cdc8ede0168f4460694255bff21a2e9beed52b00e183893fec90169c175a7d42",
    "294d88b8d4289cc92f9b3b17855c35317c90f58576845ca4cbfca070de12dfdf",
    "de7f8b79e65f1f7682310cecd51694ef400409dcb4a4de46fec63c0ac8087807",
    "d706d12e5f774258c072ffef06497ed92aa155d0d9d8685d4e59b4493cba60df",
    "8fb3e7e9c5d8f4d4348fe4f5fce2b140d19cf08f4a742a5ed10a84897f59c892",
    "897f9b147f4f642b29211a6aa026eca2f17c257f6615379a95f1ff3a52b4b725",
];

/// The one file of the skill, with this text.
pub(super) fn files(text: &str) -> Result<Vec<PackageFile>, Error> {
    Ok(vec![PackageFile {
        path: SKILL_FILE.parse()?,
        sha256: Digest::of(text.as_bytes()),
        size: text.len() as u64,
        executable: false,
    }])
}

/// Adds it to what is wanted if it is not there, and to `skills`. If the owner has an older
/// text that nobody edited, the newer one is wanted, and this gives the older one.
pub(super) fn choose(
    here: &Here<'_>,
    base: &mut Base,
    tools: &[Tool],
    skills: &mut Vec<Skill>,
    left_alone: &[LeftAlone],
) -> Result<Option<String>, Error> {
    // Somebody can have another skill with that name.
    let is_new = |skill: &Skill| skill.name.link_name() == NAME;
    let is_left = |left: &LeftAlone| left.what.eq_ignore_ascii_case(NAME);
    if tools.is_empty() || skills.iter().any(is_new) || left_alone.iter().any(is_left) {
        return Ok(None);
    }
    let everywhere = tools.iter().map(|tool| &tool.name);
    let selected = base.desired.selected(base.target(), everywhere);
    let is_selected = selected.keys().any(|name| name.link_name() == NAME);
    let mut packages = base.desired.packages.values_mut();
    let mut package = packages.find(|package| package.name.link_name() == NAME);
    if is_selected && let Some(package) = &mut package {
        let older = older(here, package);
        if older.is_some() {
            package.files = files(TEXT)?;
            package.tree = tree_digest(&package.files)?;
        }
        return Ok(older);
    }
    // The owner took it out of the profile, or an earlier run stopped before it was in there.
    // Then it was never placed.
    let releases = real_root(here.root)?.join("releases");
    if !package.is_some_and(|package| releases.join(package.tree.hex()).exists()) {
        let name = format!("{}/{NAME}", base.desired.owner).parse()?;
        // An error means that something else has its place, which can stay there.
        if let Ok(skill) = base.add(here, name, &[], files(TEXT)?, tools) {
            skills.insert(0, skill);
        }
    }
    Ok(None)
}

/// The text that is there, if it is one of an older release.
fn older(here: &Here<'_>, package: &Package) -> Option<String> {
    let folder = format!("{SKILLS}/{NAME}");
    let is_plain = package.files.len() == 1 && package.source.as_str() == folder;
    let file = here.location.folder().join(folder).join(SKILL_FILE);
    let text = std::fs::read_to_string(file).ok().filter(|_| is_plain)?;
    let older = &RELEASED[..RELEASED.len() - 1];
    older
        .contains(&Digest::of(text.as_bytes()).hex())
        .then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_text_is_the_last_in_the_list() {
        let newest = Digest::of(TEXT.as_bytes());
        assert_eq!(RELEASED.last(), Some(&newest.hex()));
    }
}
