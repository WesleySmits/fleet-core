//! The tools for development that belong on every computer of the owner.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::Millis;
use super::id::{is_name, text_type};
use crate::error::{Error, ErrorCode};

/// The most tools in one list.
pub const MAX_TOOLS: usize = 100;

/// One word that no program takes for an option, a path or the name of a tap.
fn is_word(text: &str) -> bool {
    let is_first = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    text.len() <= 100
        && text.bytes().next().is_some_and(is_first)
        && text.bytes().all(|b| is_first(b) || b"@._+-".contains(&b))
}

text_type!(
    /// How the owner calls a tool.
    ToolName, is_name, "the name of a tool of lowercase letters, digits and hyphens"
);
text_type!(
    /// A formula of Homebrew itself, so without a tap.
    Formula, is_word, "a formula of Homebrew without a tap, such as python@3.13"
);
text_type!(
    /// What people type to start a tool.
    CommandName, is_word, "a command of lowercase letters, digits, '@', '.', '_', '+' and '-'"
);

/// The name of the folder of one version, which is all that Homebrew calls a version.
fn is_version(text: &str) -> bool {
    text.len() <= 100
        && text
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

text_type!(
    /// Such as `3.13.2_1`.
    FormulaVersion, is_version, "a version of a formula, such as 3.13.2_1"
);

/// One of them. It says nothing about a version: the newest one is right.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DevTool {
    pub name: ToolName,
    pub formula: Formula,
    pub command: CommandName,
}

/// Checks a list that did not come from a configuration here.
pub fn check_tools(tools: &[DevTool]) -> Result<(), Error> {
    let names: BTreeSet<_> = tools.iter().map(|tool| &tool.name).collect();
    if names.len() != tools.len() || tools.len() > MAX_TOOLS {
        let message = format!("expected at most {MAX_TOOLS} tools with different names");
        return Err(Error::new(ErrorCode::InvalidValue, message));
    }
    Ok(())
}

/// What Homebrew does to one formula.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormulaChange {
    pub formula: Formula,
    /// `None` if it is not installed yet.
    pub from: Option<FormulaVersion>,
    pub to: FormulaVersion,
}

/// Lets Homebrew install or update one formula, with all that it needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateTask {
    pub formula: Formula,
    /// All that Homebrew changes for it, and itself too.
    pub changes: Vec<FormulaChange>,
    /// The command that has to be there afterwards.
    pub command: CommandName,
    /// What is installed, uses something that is replaced, and stays as it is. These can
    /// hold any character.
    pub stay: Vec<String>,
    /// The same, but outdated itself. So it can need exactly what is replaced.
    pub can_break: Vec<String>,
    /// When Homebrew got its list of versions.
    pub listed_at_ms: Millis,
}

impl UpdateTask {
    /// What happens to the formula itself.
    pub fn own(&self) -> Result<&FormulaChange, Error> {
        let mut own = self.changes.iter().filter(|c| c.formula == self.formula);
        own.next().ok_or_else(|| {
            let message = format!("nothing in this changes {}", self.formula);
            Error::new(ErrorCode::InvalidValue, message)
        })
    }

    pub(crate) fn check(&self) -> Result<(), Error> {
        self.own()?;
        let once: BTreeSet<_> = self.changes.iter().map(|c| &c.formula).collect();
        let is_change = |c: &FormulaChange| c.from.as_ref() != Some(&c.to);
        if once.len() == self.changes.len() && self.changes.iter().all(is_change) {
            return Ok(());
        }
        let message = "this names a formula twice, or one that stays as it is";
        Err(Error::new(ErrorCode::InvalidValue, message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_formula_cannot_be_an_option_a_path_or_a_tap() {
        for right in ["gh", "python@3.13", "7zip", "gtk+3", "a.b_c-d"] {
            assert!(right.parse::<Formula>().is_ok(), "{right}");
        }
        let long = "a".repeat(101);
        for wrong in [
            "", "-f", "--cask", "@a", ".a", "+a", "a/b", "a/b/c", "/a", "A", "aB", "a b", "a\n",
            "é", &long,
        ] {
            assert!(wrong.parse::<Formula>().is_err(), "{wrong:?}");
            assert!(wrong.parse::<CommandName>().is_err(), "{wrong:?}");
        }
    }

    /// It becomes a part of a path, and people see it before they say yes.
    #[test]
    fn a_version_is_only_the_name_of_a_folder() {
        for right in ["9.1_1", "2026-08-13", "1.0.0RC1", "3"] {
            assert!(right.parse::<FormulaVersion>().is_ok(), "{right}");
        }
        for wrong in ["", ".", "..", "../9", "1/2", "-1", "1 2", "1\u{1b}"] {
            assert!(wrong.parse::<FormulaVersion>().is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn a_list_has_every_name_once_and_an_end() {
        let tool = |name: String| DevTool {
            name: name.parse().unwrap(),
            formula: "gh".parse().unwrap(),
            command: "gh".parse().unwrap(),
        };
        let many = |count| (0..count).map(|n| tool(n.to_string())).collect::<Vec<_>>();
        assert!(check_tools(&many(MAX_TOOLS)).is_ok());
        assert!(check_tools(&many(MAX_TOOLS + 1)).is_err());
        assert!(check_tools(&[tool("a".into()), tool("a".into())]).is_err());
    }
}
