//! What is in a folder that a commit does not have, whatever Git remembers of it. Git
//! looks at a file only if its size or its times are not as they were before. So it says
//! nothing if a filter left something out at that time, also if that filter is gone.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use super::{Git, STRICT, is_whole, success};
use crate::error::{Error, ErrorCode};
use crate::model::not_understood;
use crate::tool::{Told, Tool};

/// The most bytes of the names of files that are not the same.
const MAX_NAMES: usize = 4 * 1024 * 1024;
/// What Git LFS puts in the repository in the place of a file is shorter.
const MAX_TEXT: usize = 1024;

/// A file that is not as in the commit.
#[derive(Debug, PartialEq, Eq)]
pub struct Different {
    /// Below the folder.
    pub path: PathBuf,
    /// What the commit has, if both are a file with the same rights.
    pub object: Option<String>,
}

/// The file that stands for another one, which Git LFS keeps.
#[derive(Debug, PartialEq, Eq)]
pub struct Pointer {
    pub sha256: String,
    pub size: u64,
}

impl Git {
    /// Reads every file of this commit in the folder, with every filter off. Line
    /// endings and `$Id$` can be as Git makes them. A file that is not there is left out.
    /// `index` is a path in a private folder where nothing is yet. Git keeps what it
    /// knows there, and not in the repository.
    pub fn compare(
        &self,
        folder: &Path,
        commit: &str,
        index: &Path,
    ) -> Result<Vec<Different>, Error> {
        let own = |tool: Tool| tool.env("GIT_INDEX_FILE", index);
        // A part of it would get another place, in the repository.
        let whole = ["-c", "core.splitIndex=false", "-c", "index.sparse=false"];
        let read = [&whole[..], &["read-tree", commit]].concat();
        let tool = self.without_hooks(folder, &read)?;
        success(self.run(&own(tool.env("GIT_WORK_TREE", folder)))?)?;

        let status = [
            "status",
            "--porcelain=v2",
            "-z",
            "--no-renames",
            "--untracked-files=no",
            "--ignored=no",
            "--ignore-submodules=all",
        ];
        let args = [&whole[..], &STRICT, &status].concat();
        let tool = own(self.without_filters(folder, &args)?);
        let (mut found, mut length) = (Vec::new(), 0);
        let told = self.run_lines(&tool, &mut |line| {
            if let Some(one) = different(line)? {
                length += one.path.as_os_str().len();
                found.push(one);
            }
            match length > MAX_NAMES {
                true => Err(Error::new(
                    ErrorCode::MessageTooLarge,
                    "too many files are not as in the commit",
                )),
                false => Ok(()),
            }
        })?;
        saw_everything(told)?;
        Ok(found)
    }

    /// Which of these files Git LFS keeps, by the index of [`Git::compare`].
    pub fn in_lfs(
        &self,
        folder: &Path,
        index: &Path,
        all: &[Different],
    ) -> Result<BTreeSet<PathBuf>, Error> {
        let asked: BTreeSet<_> = all.iter().map(|one| &*one.path).collect();
        let mut found = BTreeSet::new();
        let args = ["ls-files", "-z", "--", ":(top,attr:filter=lfs)"];
        let tool = self.tool(folder, &args).env("GIT_WORK_TREE", folder);
        let told = self.run_lines(&tool.env("GIT_INDEX_FILE", index), &mut |line| {
            let path = Path::new(OsStr::from_bytes(line));
            if asked.contains(path) {
                found.insert(path.into());
            }
            Ok(())
        })?;
        saw_everything(told)?;
        Ok(found)
    }

    /// `None` if this is not what Git LFS writes.
    pub fn lfs_pointer(&self, folder: &Path, object: &str) -> Result<Option<Pointer>, Error> {
        match self.ask_about(folder, &["cat-file", "blob", object], &[], MAX_TEXT) {
            Err(e) if e.code == ErrorCode::MessageTooLarge => Ok(None),
            told => Ok(pointer(&success(told?)?)),
        }
    }
}

/// Git leaves out what it cannot open, and still ends with 0.
pub(super) fn saw_everything(told: Told) -> Result<(), Error> {
    if told.code == Some(0) && !told.errors.trim().is_empty() {
        let said = crate::error::quoted(told.errors.trim());
        let message = format!("Git did not see everything: {said}");
        return Err(Error::new(ErrorCode::Unreadable, message));
    }
    is_whole(told)
}

/// Reads a line like `1 .M N... 100644 100644 100644 <commit> <index> <path>`.
fn different(line: &[u8]) -> Result<Option<Different>, Error> {
    let wrong = || not_understood("what differs from a commit");
    let [b'1', b' ', staged, changed, b' ', rest @ ..] = line else {
        return Err(wrong());
    };
    if *staged != b'.' {
        let message = "it got another commit while Fleet compared it";
        return Err(Error::new(ErrorCode::OutdatedPlan, message));
    }
    let parts: Vec<_> = rest.splitn(7, |b| *b == b' ').collect();
    let [_, _, indexed, there, _, object, path] = parts[..] else {
        return Err(wrong());
    };
    let is_same_kind = *changed == b'M' && indexed == there && indexed.starts_with(b"100");
    Ok((*changed != b'D').then(|| Different {
        path: OsStr::from_bytes(path).into(),
        object: is_same_kind.then(|| String::from_utf8_lossy(object).into_owned()),
    }))
}

/// Exactly the lines that Git LFS writes, and nothing between or after them.
fn pointer(text: &[u8]) -> Option<Pointer> {
    let text = std::str::from_utf8(text).ok()?;
    let rest = text.strip_prefix("version https://git-lfs.github.com/spec/v1\noid sha256:")?;
    let (sha256, size) = rest.strip_suffix('\n')?.split_once("\nsize ")?;
    let is_hash = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    let is_number = !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit());
    (sha256.len() == 64 && sha256.bytes().all(is_hash) && is_number).then_some(())?;
    Some(Pointer {
        sha256: sha256.into(),
        size: size.parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_that_is_there_and_differs_counts() {
        let read = |state: &str, modes: &str| {
            let line = format!("1 {state} N... 100644 {modes} aa bb a b");
            different(line.as_bytes()).unwrap()
        };
        let one = |object: Option<&str>| {
            Some(Different {
                path: "a b".into(),
                object: object.map(str::to_owned),
            })
        };
        assert_eq!(read(".M", "100644 100644"), one(Some("bb")));
        assert_eq!(read(".M", "100644 100755"), one(None));
        assert_eq!(read(".T", "100644 120000"), one(None));
        assert_eq!(read(".D", "100644 000000"), None);
        for wrong in ["", "? a", "1 .M a", "1 M. N... 100644 100644 100644 a b c"] {
            assert!(different(wrong.as_bytes()).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_pointer_has_exactly_these_lines() {
        let hash = "0a".repeat(32);
        let good =
            format!("version https://git-lfs.github.com/spec/v1\noid sha256:{hash}\nsize 12\n");
        let expected = Pointer {
            sha256: hash.clone(),
            size: 12,
        };
        assert_eq!(pointer(good.as_bytes()), Some(expected));
        for wrong in [
            good.trim_end().to_owned(),
            format!("{good}\n"),
            format!("{good}password\n"),
            good.replace("12", "+12"),
            good.replace("12", ""),
            good.replace("12", "99999999999999999999999"),
            good.replace("0a", "0A"),
            good.replace(&hash, "0a"),
            good.replace("size", "ext-0-a sha256:1\nsize"),
            good.replace("v1", "v2"),
        ] {
            assert_eq!(pointer(wrong.as_bytes()), None, "{wrong}");
        }
    }
}
