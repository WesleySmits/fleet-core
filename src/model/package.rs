use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::id::text_type;
use super::{Digest, LinkName, MAX_INSTRUCTIONS_BYTES, PackageName, ResourceKind};
use crate::contract::{self, Message};
use crate::error::{Error, ErrorCode};

/// The most that all files of one package may hold together.
pub const MAX_PACKAGE_BYTES: u64 = 64 * 1024 * 1024;

/// What makes a folder a skill.
pub(crate) const SKILL_FILE: &str = "SKILL.md";

/// ASCII only: other text can have two spellings that look equal, and file
/// systems disagree about which of those are the same file.
fn is_relative_path(text: &str) -> bool {
    text.len() <= 255
        && text.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

text_type!(
    /// A path below a folder that Fleet chose. It cannot leave that folder,
    /// unless a part of it is a symbolic link; whoever opens it checks that.
    RelativePath, is_relative_path,
    "a relative path of at most 255 letters, digits, '.', '_', '-' and '/', without empty, '.' or '..' parts"
);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageFile {
    pub path: RelativePath,
    pub sha256: Digest,
    pub size: u64,
    pub executable: bool,
}

/// One exact pin.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub name: PackageName,
    pub kind: ResourceKind,
    pub version: String,
    pub license: String,
    /// Relative to the folder of the lock file.
    pub source: RelativePath,
    pub requires: BTreeSet<PackageName>,
    /// In the order of the lock file, or sorted by path in a plan.
    pub files: Vec<PackageFile>,
    pub tree: Digest,
}

impl Package {
    /// Refuses what no lock file can say. A package that another computer sent was
    /// not read from one.
    pub fn check(&self) -> Result<(), Error> {
        let refuse = |code, why: &str| Err(Error::new(code, format!("{}: {why}", self.name)));
        let sizes = self.files.iter().map(|file| file.size);
        let total = sizes.fold(0, u64::saturating_add);
        if total > MAX_PACKAGE_BYTES {
            let why = format!("the files hold {total} bytes; at most {MAX_PACKAGE_BYTES} fit");
            return refuse(ErrorCode::PackageTooLarge, &why);
        }
        if ![&self.version, &self.license]
            .into_iter()
            .all(|text| is_label(text))
        {
            return refuse(
                ErrorCode::InvalidValue,
                "the version or license is not a short text",
            );
        }
        let is_skill_file = |file: &PackageFile| file.path.as_str() == SKILL_FILE;
        match self.kind {
            ResourceKind::Skill if !self.files.iter().any(is_skill_file) => {
                let why = format!("the skill has no {SKILL_FILE}");
                return refuse(ErrorCode::MissingFile, &why);
            }
            ResourceKind::Instructions if !self.is_one_text() => {
                let why = "instructions are one file like AGENTS.md and nothing else";
                return refuse(ErrorCode::InvalidValue, why);
            }
            _ => {}
        }
        if !path_clashes(self.files.iter().map(|file| &file.path)).is_empty() {
            let why = "some files cannot exist side by side on every file system";
            return refuse(ErrorCode::NameConflict, why);
        }
        if tree_digest(&self.files)? != self.tree {
            return refuse(
                ErrorCode::ContentMismatch,
                "the tree is not that of its files",
            );
        }
        Ok(())
    }

    fn is_one_text(&self) -> bool {
        matches!(&self.files[..], [file] if !file.executable
            && file.size <= MAX_INSTRUCTIONS_BYTES as u64)
            && self.link().is_instructions()
            && self.name.link_name() == "instructions"
            && self.requires.is_empty()
    }

    /// The name of the link to it: that of the skill, or of the file with instructions.
    pub fn link(&self) -> LinkName {
        let file = self.files.first();
        let file = file.filter(|_| self.kind == ResourceKind::Instructions);
        let name = file.and_then(|file| file.path.as_str().parse().ok());
        name.unwrap_or_else(|| self.name.link())
    }

    /// The order of the files in the lock file says nothing about what is
    /// installed, so a plan has them sorted.
    pub fn sorted(mut self) -> Self {
        self.files.sort_by(|a, b| a.path.cmp(&b.path));
        self
    }
}

/// A version or license: shown to people, never interpreted.
pub(crate) fn is_label(text: &str) -> bool {
    let printable = text.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
    printable && !text.trim().is_empty() && text.len() <= 128
}

/// The complete contents of a package folder.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Tree {
    files: Vec<PackageFile>,
}

impl Message for Tree {
    const SCHEMA: &'static str = "fleet.tree";
}

/// Identifies a package folder by its contents. The order of `files` does not
/// matter.
pub fn tree_digest(files: &[PackageFile]) -> Result<Digest, Error> {
    let mut files = files.to_vec();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    contract::digest(&Tree { files })
}

/// Finds files that cannot exist side by side on every file system: the same
/// path, paths that differ only in upper and lower case, and a file where
/// another path needs a folder. Gives the index of each such path and of the
/// earlier one it clashes with.
pub fn path_clashes<'a>(paths: impl Iterator<Item = &'a RelativePath>) -> Vec<(usize, usize)> {
    let mut seen: BTreeMap<String, (&str, bool, usize)> = BTreeMap::new();
    let mut clashes = Vec::new();
    for (index, path) in paths.enumerate() {
        let path = path.as_str();
        let ends = path.match_indices('/').map(|(end, _)| end);
        for end in ends.chain([path.len()]) {
            let (part, is_file) = (&path[..end], end == path.len());
            let first = *seen
                .entry(part.to_ascii_lowercase())
                .or_insert((part, is_file, index));
            let same_folder = first.0 == part && !first.1 && !is_file;
            if first.2 != index && !same_folder {
                clashes.push((index, first.2));
                break;
            }
        }
    }
    clashes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> PackageFile {
        PackageFile {
            path: path.parse().unwrap(),
            sha256: Digest::of(b""),
            size: 0,
            executable: false,
        }
    }

    #[test]
    fn a_relative_path_cannot_leave_its_folder_or_have_a_lookalike() {
        for good in ["SKILL.md", "a/b-c/d_e.txt", ".hidden", "a..b", "..."] {
            assert!(good.parse::<RelativePath>().is_ok(), "{good}");
        }
        for bad in [
            "",
            ".",
            "..",
            "../a",
            "a/../b",
            "a/..",
            "./a",
            "/a",
            "a/",
            "a//b",
            "~",
            "~/a",
            "a\\b",
            "..\\a",
            "a b",
            "a\n",
            "a\0",
            "caf\u{e9}",
            "cafe\u{301}",
            "C:a",
            "a\u{ff0f}b",
        ] {
            assert!(bad.parse::<RelativePath>().is_err(), "{bad:?}");
        }
        assert!("a".repeat(255).parse::<RelativePath>().is_ok());
        assert!("a".repeat(256).parse::<RelativePath>().is_err());
    }

    #[test]
    fn paths_that_one_file_system_would_merge_are_found() {
        let clashes = |paths: &[&str]| {
            let paths: Vec<RelativePath> = paths.iter().map(|p| p.parse().unwrap()).collect();
            path_clashes(paths.iter())
        };
        assert_eq!(clashes(&["a/x", "a/y", "b", "a-b"]), []);
        for pair in [
            ["a", "a"],
            ["Readme.md", "README.md"],
            ["a/B", "A/b"],
            ["a", "a/b"],
            ["a/b", "a"],
            ["A", "a/b"],
            ["a/x", "A/y"],
        ] {
            assert_eq!(clashes(&["z", pair[0], pair[1]]), [(2, 1)], "{pair:?}");
        }
    }

    /// Releases are stored under this digest. If it changes, every installed
    /// release gets another identity.
    #[test]
    fn the_tree_digest_covers_every_part_of_a_file_but_not_their_order() {
        let tree = |files: &[PackageFile]| tree_digest(files).unwrap();
        let document = format!(
            r#"{{"data":{{"files":[{{"executable":false,"path":"a","sha256":"{}","size":0}}]}},"major":1,"schema":"fleet.tree"}}"#,
            Digest::of(b"")
        );
        assert_eq!(tree(&[file("a")]), Digest::of(document.as_bytes()));
        assert_eq!(tree(&[file("a"), file("b")]), tree(&[file("b"), file("a")]));
        let changes: [fn(&mut PackageFile); 4] = [
            |f| f.path = "b".parse().unwrap(),
            |f| f.sha256 = Digest::of(b"x"),
            |f| f.size = 1,
            |f| f.executable = true,
        ];
        for change in changes {
            let mut changed = file("a");
            change(&mut changed);
            assert_ne!(tree(&[changed]), tree(&[file("a")]));
        }
    }

    #[test]
    fn instructions_are_one_text_with_their_own_name() {
        type Edit = fn(&mut Package);
        let check = |change: Edit| {
            let mut package = Package {
                name: "alice/instructions".parse().unwrap(),
                kind: ResourceKind::Instructions,
                version: "1".into(),
                license: "not stated".into(),
                source: "instructions".parse().unwrap(),
                requires: BTreeSet::new(),
                files: vec![file("AGENTS.md")],
                tree: Digest::of(b""),
            };
            change(&mut package);
            package.tree = tree_digest(&package.files).unwrap();
            package.check().map_err(|e| e.code)
        };
        let most = |package: &mut Package| package.files[0].size = MAX_INSTRUCTIONS_BYTES as u64;
        assert_eq!(check(most), Ok(()));
        let wrong: [(&str, Edit); 7] = [
            ("too large", |p| {
                p.files[0].size = MAX_INSTRUCTIONS_BYTES as u64 + 1;
            }),
            ("requires a skill", |p| {
                p.requires.insert("example/other".parse().unwrap());
            }),
            ("the name of a skill", |p| {
                p.name = "alice/other".parse().unwrap();
            }),
            ("a program", |p| p.files[0].executable = true),
            ("another kind of file", |p| p.files[0] = file("agents.md")),
            ("two files", |p| p.files.push(file("CLAUDE.md"))),
            ("no file", |p| p.files.clear()),
        ];
        for (what, change) in wrong {
            assert_eq!(check(change), Err(ErrorCode::InvalidValue), "{what}");
        }
    }
}
