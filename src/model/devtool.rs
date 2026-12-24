//! The tools for development that belong on every computer of the owner.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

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
