//! The programs with an AI agent that Fleet knows, and where each of them reads its skills
//! and its general instructions. All paths are relative to the home folder, and the same
//! on every system.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::error::{Error, ErrorCode};
use crate::model::{DesiredTarget, ProductId};

/// One line of the table.
pub struct Known {
    /// How Fleet calls it in a new configuration.
    pub name: &'static str,
    /// Somebody has this product if this folder exists.
    pub folder: &'static str,
    /// The variable that moves this folder on the computer where it is set, with
    /// everything that is in it.
    pub moved_by: Option<&'static str>,
    pub skills: &'static str,
    pub instructions: &'static str,
    /// Another file in that folder, which it reads instead if there is one.
    pub read_first: Option<&'static str>,
}

impl Known {
    /// Where one of these paths is on this computer. `env` looks up an environment
    /// variable. An empty one counts as none, as these programs see it.
    pub fn at(
        &self,
        path: &str,
        home: &Path,
        env: impl Fn(&str) -> Option<OsString>,
    ) -> Result<PathBuf, Error> {
        let moved = self.moved_by.and_then(|name| Some((name, env(name)?)));
        let moved = moved.filter(|(_, folder)| !folder.is_empty());
        let Some(((name, folder), below)) =
            moved.zip(Path::new(path).strip_prefix(self.folder).ok())
        else {
            return Ok(home.join(path));
        };
        let folder = PathBuf::from(folder);
        if !folder.is_absolute() {
            let message = format!("{name} must be an absolute path");
            return Err(Error::new(ErrorCode::Usage, message));
        }
        // Without the slash that an empty path would add.
        Ok(folder.components().chain(below.components()).collect())
    }

    /// Whether `place` is where one of these paths can be with the variable. It counts for
    /// one computer only, and the program reads no other place.
    fn is_moved(&self, path: &str, place: &str) -> bool {
        let below = Path::new(path).strip_prefix(self.folder);
        self.moved_by.is_some() && below.is_ok_and(|below| Path::new(place).ends_with(below))
    }
}

pub const KNOWN: [Known; 3] = [
    Known {
        name: "claude",
        folder: ".claude",
        moved_by: Some("CLAUDE_CONFIG_DIR"),
        skills: ".claude/skills",
        instructions: ".claude/CLAUDE.md",
        read_first: None,
    },
    Known {
        name: "codex",
        folder: ".codex",
        moved_by: Some("CODEX_HOME"),
        skills: ".agents/skills",
        instructions: ".codex/AGENTS.md",
        read_first: Some("AGENTS.override.md"),
    },
    Known {
        name: "antigravity",
        folder: ".gemini",
        moved_by: None,
        skills: ".gemini/config/skills",
        instructions: ".gemini/GEMINI.md",
        read_first: None,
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
/// decides about names and places. But a folder that a variable moved here is at its usual
/// place there.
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
        let shared = below(skills);
        let has = |known: &&Known| here.products.keys().any(|name| name.as_str() == known.name);
        let mut table = KNOWN.iter();
        let known = table.find(|known| {
            known.name == name.as_str() || shared.as_deref() == Some(known.skills) && !has(known)
        });
        let there = |path: fn(&Known) -> &'static str, place: &str| {
            let usual = known.filter(|known| known.is_moved(path(known), place));
            usual
                .map(|known| path(known).to_owned())
                .or_else(|| below(place))
        };
        let Some(skills) = there(|known| known.skills, skills) else {
            continue;
        };
        let instructions = match here.instructions.get(name) {
            Some(given) => there(|known| known.instructions, &given.file),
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

    #[test]
    fn a_variable_moves_all_that_is_in_the_folder() {
        let places = |value: &str| {
            let all = KNOWN.iter().flat_map(|known| {
                let env = |name: &str| (Some(name) == known.moved_by).then(|| value.into());
                [known.folder, known.skills, known.instructions]
                    .map(|path| known.at(path, Path::new("/home/example"), env))
            });
            let all = all.map(|path| Ok::<_, Error>(path?.to_str().unwrap().to_owned()));
            all.collect::<Result<Vec<_>, _>>()
        };
        let usual = KNOWN.map(|k| [k.folder, k.skills, k.instructions]);
        let usual = usual.concat();
        let usual: Vec<_> = usual.iter().map(|p| format!("/home/example/{p}")).collect();
        assert_eq!(places("").unwrap(), usual);
        let moved = places("/opt/own/").unwrap();
        assert_eq!(
            moved[..6],
            [
                "/opt/own",
                "/opt/own/skills",
                "/opt/own/CLAUDE.md",
                "/opt/own",
                "/home/example/.agents/skills",
                "/opt/own/AGENTS.md",
            ]
        );
        assert_eq!(moved[6..], usual[6..]);
        assert_eq!(places("own").unwrap_err().code, ErrorCode::Usage);
    }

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
                ("claude", "/Users/example/own/TEXT.md"),
                ("tool", "/opt/tool/AGENTS.md"),
            ],
        );
        assert_eq!(
            lines(Some(&here)),
            [
                "agents .codex .agents/skills .codex/AGENTS.md",
                "claude .claude own/claude own/TEXT.md",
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

    /// `CLAUDE_CONFIG_DIR` and `CODEX_HOME` are about this computer.
    #[test]
    fn a_folder_that_was_moved_here_is_at_its_usual_place_there() {
        for moved in ["/Users/example/.config/own", "/opt/own"] {
            let path = |file: &str| format!("{moved}/{file}");
            let here = local(
                &[
                    ("claude", &path("skills")),
                    ("codex", "/Users/example/.agents/skills"),
                    ("tool", "/Users/example/.config/tool/skills"),
                ],
                &[
                    ("claude", &path("CLAUDE.md")),
                    ("codex", &path("AGENTS.md")),
                ],
            );
            let tool = "tool .config/tool .config/tool/skills -";
            assert_eq!(lines(Some(&here)), [CLAUDE, CODEX, tool, ANTIGRAVITY]);
        }
    }
}
