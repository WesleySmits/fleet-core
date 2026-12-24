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

/// Whether Git takes a link with this path. It refuses `.gitmodules`, in every spelling
/// that a disk takes for it, because the link could name any file as the list of
/// submodules. It takes `.gitignore` and `.gitattributes`.
pub fn can_be_link(path: &str) -> bool {
    !path.split('/').any(is_modules_file)
}

fn is_modules_file(name: &str) -> bool {
    let name = compared(name);
    if let Some(rest) = name.strip_prefix(".gitmodules") {
        return is_end(rest);
    }
    // Windows gives a long name a short one too: `gitmod~1`, or if that is taken the start
    // of `gi7eba` with a number, 8 characters together.
    let Some((start, end)) = name.split_once('~') else {
        return false;
    };
    let count = end.bytes().take_while(u8::is_ascii_digit).count();
    let (number, rest) = end.split_at(count);
    let is_short = match start {
        "gitmod" => matches!(number, "1" | "2" | "3" | "4"),
        _ => {
            "gi7eba".starts_with(start) && start.len() + 1 + count == 8 && !number.starts_with('0')
        }
    };
    is_short && is_end(rest)
}

/// Windows leaves out dots and spaces at the end, and after a `:` it is the same file.
fn is_end(rest: &str) -> bool {
    let rest = rest.trim_start_matches(['.', ' ']);
    rest.is_empty() || rest.starts_with(':')
}

/// A name as a Mac compares it.
fn compared(name: &str) -> String {
    let is_ignored = |c: &char| {
        matches!(*c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{206a}'..='\u{206f}' | '\u{feff}')
    };
    let name: String = name.chars().filter(|c| !is_ignored(c)).collect();
    name.to_ascii_lowercase()
}

/// All names that a disk of a Mac or of Windows takes for `.git`. These are the rules of
/// Git (`core.protectHFS` and `core.protectNTFS`), and here they always count.
fn is_git_folder(name: &str) -> bool {
    let name = compared(name);
    let rest = [".git", "git~1"]
        .iter()
        .find_map(|git| name.strip_prefix(git));
    rest.is_some_and(|rest| is_end(rest) || rest.trim_start_matches(['.', ' ']).starts_with('\\'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asked of Git itself, with `git update-index --cacheinfo 120000,…`.
    #[test]
    fn git_refuses_only_some_names_for_a_link() {
        for good in [
            "link",
            ".gitignore",
            "a/.gitattributes",
            ".mailmap",
            "gitmodules",
            ".gitmodulesx",
            "gitmod~5",
            "gitmod~10",
            "~1",
            "gi7eba~0",
            "gi7eba~",
            "gi7eba~12",
            "gi7ebb~1",
            "gi7eb~1",
            "gi~1234",
            "gi~123456",
            "gi7e~12x",
        ] {
            assert!(can_be_link(good), "{good}");
        }
        for wrong in [
            ".gitmodules",
            "a/.GitModules",
            ".gitmodules. .",
            ".gitmodules::$DATA",
            ".git\u{200c}modules",
            "GITMOD~4",
            "gitmod~1 .",
            "GI7EBA~9",
            "gi7eba~1.",
            "gi7eb~10",
            "gi~12345",
            "~1000000",
        ] {
            assert!(!can_be_link(wrong), "{wrong:?}");
        }
    }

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
