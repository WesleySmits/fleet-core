//! The programs with an AI agent that Fleet knows, and where each of them reads its skills
//! and its general instructions. All paths are relative to the home folder, and the same
//! on every system.

use std::path::Path;

use crate::model::{DesiredTarget, ProductId};

/// One line of the table.
pub struct Known {
    /// How Fleet calls it in a new configuration.
    pub name: &'static str,
    /// Somebody has this product if this folder exists.
    pub folder: &'static str,
    pub skills: &'static str,
    pub instructions: &'static str,
}

pub const KNOWN: [Known; 3] = [
    Known {
        name: "claude",
        folder: ".claude",
        skills: ".claude/skills",
        instructions: ".claude/CLAUDE.md",
    },
    Known {
        name: "codex",
        folder: ".codex",
        skills: ".agents/skills",
        instructions: ".codex/AGENTS.md",
    },
    Known {
        name: "antigravity",
        folder: ".gemini",
        skills: ".gemini/config/skills",
        instructions: ".gemini/GEMINI.md",
    },
];

/// A product that another computer can have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Product {
    pub name: ProductId,
    pub folder: String,
    pub skills: String,
    /// `None` if nobody knows where it reads them.
    pub instructions: Option<String>,
}

/// What to look for on another computer: every product that this one has below its home
/// folder, at the same place, and the rest of the table. The configuration of this one
/// decides about names and places.
pub fn to_look_for(here: Option<&DesiredTarget>, home: &Path) -> Vec<Product> {
    let real = home.canonicalize().ok();
    let below = |path: &str| {
        let homes = [Some(home), real.as_deref()];
        let mut found = homes.into_iter().flatten();
        let rest = found.find_map(|home| Path::new(path).strip_prefix(home).ok())?;
        rest.to_str()
            .filter(|rest| !rest.is_empty())
            .map(str::to_owned)
    };
    let mut all = Vec::new();
    let own = here
        .into_iter()
        .flat_map(|here| here.products.iter().map(move |p| (here, p)));
    for (here, (name, skills)) in own {
        let Some(skills) = below(skills) else {
            continue;
        };
        let has = |known: &&Known| here.products.keys().any(|name| name.as_str() == known.name);
        let mut table = KNOWN.iter();
        let known = table
            .find(|known| known.name == name.as_str() || known.skills == skills && !has(known));
        let given = here.instructions.get(name).map(|given| below(&given.file));
        let instructions = match given {
            Some(given) => given,
            None => known.map(|known| known.instructions.to_owned()),
        };
        let above = skills.rsplit_once('/').map(|(above, _)| above.to_owned());
        all.push(Product {
            name: name.clone(),
            folder: match known {
                Some(known) => known.folder.to_owned(),
                None => above.unwrap_or_else(|| skills.clone()),
            },
            // A file directly in the home folder cannot be placed.
            instructions: instructions.filter(|file| file.contains('/')),
            skills,
        });
    }
    let own = all.len();
    for known in &KNOWN {
        let is_taken = |product: &Product| {
            product.name.as_str() == known.name || product.skills == known.skills
        };
        let Ok(name) = known.name.parse() else {
            continue;
        };
        if !all[..own].iter().any(is_taken) {
            all.push(Product {
                name,
                folder: known.folder.into(),
                skills: known.skills.into(),
                instructions: Some(known.instructions.into()),
            });
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Instructions, Platform};

    fn local(products: &[(&str, &str)], instructions: &[(&str, &str)]) -> DesiredTarget {
        let products = products.iter();
        let instructions = instructions.iter().map(|(name, file)| {
            let text = Instructions {
                file: file.to_string(),
                text: String::new(),
                parts: Vec::new(),
            };
            (name.parse().unwrap(), text)
        });
        DesiredTarget {
            platform: Platform::MacosArm64,
            route: None,
            products: products
                .map(|(name, skills)| (name.parse().unwrap(), skills.to_string()))
                .collect(),
            instructions: instructions.collect(),
            skills: Default::default(),
            extra: Default::default(),
            projects: Vec::new(),
        }
    }

    fn lines(here: Option<&DesiredTarget>) -> Vec<String> {
        let all = to_look_for(here, Path::new("/Users/example"));
        let line = |p: Product| {
            let file = p.instructions.as_deref().unwrap_or("-");
            format!("{} {} {} {file}", p.name, p.folder, p.skills)
        };
        all.into_iter().map(line).collect()
    }

    const CLAUDE: &str = "claude .claude .claude/skills .claude/CLAUDE.md";
    const CODEX: &str = "codex .codex .agents/skills .codex/AGENTS.md";
    const ANTIGRAVITY: &str = "antigravity .gemini .gemini/config/skills .gemini/GEMINI.md";

    #[test]
    fn every_known_product_is_looked_for() {
        assert_eq!(lines(None), [CLAUDE, CODEX, ANTIGRAVITY]);
        assert_eq!(lines(Some(&local(&[], &[]))), [CLAUDE, CODEX, ANTIGRAVITY]);
    }

    /// Whatever the configuration of this computer says wins from the table.
    #[test]
    fn the_configuration_decides_about_names_and_places() {
        let here = local(
            &[
                ("agents", "/Users/example/.agents/skills"),
                ("claude", "/Users/example/own/claude"),
                ("elsewhere", "/opt/tool/skills"),
                ("tool", "/Users/example/.config/tool/skills"),
            ],
            &[
                ("claude", "/Users/example/own/CLAUDE.md"),
                ("tool", "/opt/tool/AGENTS.md"),
            ],
        );
        assert_eq!(
            lines(Some(&here)),
            [
                "agents .codex .agents/skills .codex/AGENTS.md",
                "claude .claude own/claude own/CLAUDE.md",
                "tool .config/tool .config/tool/skills -",
                ANTIGRAVITY,
            ]
        );
        // Two products never get the same instruction file.
        let here = local(
            &[
                ("agents", "/Users/example/.agents/skills"),
                ("codex", "/Users/example/.codex/skills"),
            ],
            &[],
        );
        let found = lines(Some(&here));
        assert_eq!(
            found[..2],
            [
                "agents .agents .agents/skills -",
                "codex .codex .codex/skills .codex/AGENTS.md",
            ]
        );
    }
}
