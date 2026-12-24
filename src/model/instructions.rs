//! The general instructions of a program, such as `CLAUDE.md` or `AGENTS.md`. Fleet
//! places them like a skill: a link to a release that holds this one file.

use std::collections::BTreeSet;
use std::fmt;

use super::{
    Digest, LinkName, OwnerId, Package, PackageFile, PackageName, RelativePath, ResourceKind,
    tree_digest,
};
use crate::error::{Error, ErrorCode};

/// The most that all parts of one text may hold together.
pub const MAX_INSTRUCTIONS_BYTES: usize = 256 * 1024;

/// What one program has to read. The text can be private, so nothing shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Instructions {
    /// The absolute path under which the program looks for it.
    pub file: String,
    pub text: String,
    /// The files with the text, relative to the folder of the lock file.
    pub parts: Vec<RelativePath>,
}

impl fmt::Debug for Instructions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Instructions({:?}, text hidden)", self.file)
    }
}

impl Instructions {
    /// The package with only this text. It is not in any lock file.
    pub fn package(&self, owner: &OwnerId) -> Result<Package, Error> {
        let (_, name) = split(&self.file)?;
        let files = vec![PackageFile {
            path: name.as_str().parse()?,
            sha256: Digest::of(self.text.as_bytes()),
            size: self.text.len() as u64,
            executable: false,
        }];
        Ok(Package {
            name: reserved(owner)?,
            kind: ResourceKind::Instructions,
            version: "1".into(),
            license: "not stated".into(),
            // Nothing is ever read from there.
            source: RelativePath::try_from("instructions".to_owned())?,
            requires: BTreeSet::new(),
            tree: tree_digest(&files)?,
            files,
        })
    }
}

/// The name of the instructions of this owner. No skill can have it.
pub fn reserved(owner: &OwnerId) -> Result<PackageName, Error> {
    format!("{owner}/instructions").parse()
}

/// The folder and the name of an instruction file. An error if it has another kind of
/// name, or no folder that could be a program's own.
pub fn split(file: &str) -> Result<(&str, LinkName), Error> {
    let (folder, name) = file.rsplit_once('/').unwrap_or_default();
    match name.parse::<LinkName>() {
        Ok(name) if name.is_instructions() && !folder.is_empty() => Ok((folder, name)),
        _ => {
            let message = "expected a file in a folder, with a name of upper case letters and \
                           .md, such as AGENTS.md";
            Err(Error::new(ErrorCode::InvalidValue, message))
        }
    }
}

/// One text of several parts, with an empty line between them.
pub fn join<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let parts: Vec<_> = parts.into_iter().map(str::trim_end).collect();
    parts.join("\n\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_get_one_empty_line_between_them_and_one_line_end() {
        assert_eq!(join(["a"]), "a\n");
        assert_eq!(join(["b \n\n", "\n a\r\n", "c"]), "b\n\n\n a\n\nc\n");
    }

    #[test]
    fn only_an_instruction_file_in_a_folder_can_be_placed() {
        let (folder, name) = split("/Users/example/.codex/AGENTS.md").unwrap();
        assert_eq!(
            (folder, name.as_str()),
            ("/Users/example/.codex", "AGENTS.md")
        );
        for file in ["/AGENTS.md", "AGENTS.md", "/a/agents.md", "/a/b", "/a/"] {
            assert!(split(file).is_err(), "{file}");
        }
    }

    #[test]
    fn the_text_is_never_shown() {
        let (file, text) = ("/a/AGENTS.md".to_owned(), "private words".to_owned());
        let parts = Vec::new();
        let instructions = Instructions { file, text, parts };
        let package = instructions.package(&"alice".parse().unwrap()).unwrap();
        package.check().unwrap();
        for shown in [format!("{instructions:?}"), format!("{package:?}")] {
            assert!(!shown.contains("private"), "{shown}");
        }
    }
}
