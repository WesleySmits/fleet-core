//! Files in a checkout that no commit has. `docs/worktrees.md` explains the values.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

/// One file, or a folder that is new as a whole. Never what is in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unsaved {
    /// Below the checkout.
    pub path: String,
    pub kind: UnsavedKind,
    pub is_folder: bool,
    pub staged: Staged,
    /// Of what is there now. `None` if there is nothing.
    pub disk_bytes: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnsavedKind {
    /// The commit has another version of it.
    Changed,
    /// The commit has it, and the checkout has not.
    Deleted,
    /// The commit does not have it.
    New,
    /// The same, and a rule tells Git to leave it alone. Only what no program can make
    /// again.
    Ignored,
    /// Git waits for somebody to choose between versions.
    Conflicted,
}

/// What the index says about it, which is what the next commit gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Staged {
    /// The same as the commit.
    No,
    /// What is in the checkout.
    Yes,
    /// A version that is neither in the commit nor in the checkout.
    Other,
}

/// Whether this can be the path of a file in a checkout: only names, and none that Git
/// refuses to give a file, because on some disk it is the folder of Git itself. A commit
/// or an index can have such a path all the same. Git only refuses to check it out.
pub fn is_inside(path: &str) -> bool {
    let parts: Vec<_> = Path::new(path).components().collect();
    let is_name = |part: &Component<'_>| match part {
        Component::Normal(name) => name.to_str().is_some_and(|name| !is_git_folder(name)),
        _ => false,
    };
    // Also not one that is written in another way than Fleet writes it.
    let plain: PathBuf = parts.iter().collect();
    !parts.is_empty()
        && parts.iter().all(is_name)
        && plain.as_os_str() == path
        && !path.contains('\0')
}

/// All names that a disk of a Mac or of Windows takes for `.git`. These are the rules of
/// Git (`core.protectHFS` and `core.protectNTFS`), and here they always count.
fn is_git_folder(name: &str) -> bool {
    // A Mac leaves these out when it compares two names.
    let is_ignored = |c: &char| {
        matches!(*c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{206a}'..='\u{206f}' | '\u{feff}')
    };
    let name: String = name.chars().filter(|c| !is_ignored(c)).collect();
    let name = name.to_ascii_lowercase();
    let rest = [".git", "git~1"]
        .iter()
        .find_map(|git| name.strip_prefix(git));
    // Windows leaves out dots and spaces at the end, and after a `:` it is still the
    // same folder.
    rest.is_some_and(|rest| {
        let rest = rest.trim_start_matches(['.', ' ']);
        rest.is_empty() || rest.starts_with([':', '\\'])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_has_only_names_that_git_gives_a_file() {
        for good in [
            "a",
            ".gitignore",
            "a/.gitmodules",
            ".github/x",
            "git",
            "git~10",
            "...",
            "a b/ü",
            ".git x",
            "a\\b",
            "..a",
            "a..",
        ] {
            assert!(is_inside(good), "{good}");
        }
        for wrong in [
            "",
            "/",
            "/a",
            "..",
            "../a",
            "a/../b",
            "a/..",
            ".",
            "./a",
            "a/./b",
            "a//b",
            "a/",
            "a\0",
            ".git",
            ".git/config",
            "a/.git",
            "a/.git/config",
            "a/b/.GiT/x",
            "a/.git. ./x",
            "a/.git ",
            "a/.git::$INDEX_ALLOCATION/x",
            "a/.git\\x",
            "GIT~1/config",
            "a/git~1",
            "a/git~1. ",
            "a/.g\u{200c}it/config",
            "\u{feff}.git",
            "a/.git\u{206f}",
            "a/.G\u{202e}IT",
        ] {
            assert!(!is_inside(wrong), "{wrong:?}");
        }
    }
}
