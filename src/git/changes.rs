//! What a checkout has that its last commit has not: each path, with the versions that
//! Git knows of it.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Seek as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::str::from_utf8;

use super::{Git, MAX_OUTPUT, STRICT, StatusLines, commit, is_whole, success};
use crate::error::{Error, ErrorCode};
use crate::model::not_understood;

/// One version of a file that Git keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// In the words of Git: `100644`, `100755` for a program, or `120000` for a link.
    pub mode: String,
    pub object: String,
}

/// What Git says about one path. It says nothing about one that is as in the commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub committed: Option<Version>,
    pub staged: Option<Version>,
    /// The index does not say the same about it as the commit.
    pub is_staged: bool,
    /// The folder does not have what the index says.
    pub is_changed: bool,
    pub is_conflicted: bool,
    /// It is not in the folder. A path over a link leads to something else.
    pub is_gone: bool,
    /// Git does not follow what is there.
    pub is_new: bool,
}

impl Change {
    /// Git only knows that it will come (`git add -N`): no version has its contents.
    pub fn is_announced(&self) -> bool {
        self.is_staged && self.committed.is_none() && self.staged.is_none()
    }
}

/// All changes in one checkout, below its folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub branch: Option<String>,
    pub head: Option<String>,
    pub paths: BTreeMap<PathBuf, Change>,
    /// Files and folders that a rule says to leave alone.
    pub ignored: Vec<PathBuf>,
}

/// A file with nothing in it, in both ways that Git counts.
const EMPTY: [&str; 2] = [
    "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391",
    "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813",
];

/// How many names fit in one question.
const NAMES: usize = 200;

impl Change {
    /// Git says of a file that is announced and gone that the commit has it, and that it
    /// is empty there.
    fn can_be_announced(&self) -> bool {
        let committed = self.committed.as_ref();
        self.is_gone
            && !self.is_staged
            && committed.is_some_and(|one| EMPTY.contains(&&*one.object))
    }
}

impl Git {
    /// Like [`Git::status_with_ignored`], with the paths themselves. A new folder is
    /// there once.
    pub fn changes(&self, folder: &Path) -> Result<Changes, Error> {
        let (mut state, mut changes) = (StatusLines::default(), Lines::default());
        self.status_of(folder, &STRICT, "--ignored=matching", &mut |line| {
            state.add(line)?;
            changes.add(line)
        })?;
        let (state, ignored) = state.end()?;
        let mut paths = changes.found;
        self.correct_announced(folder, state.head.as_deref(), &mut paths)?;
        Ok(Changes {
            branch: state.branch,
            head: state.head,
            paths,
            ignored,
        })
    }

    /// Asks the commit itself about each file that can be announced and gone.
    fn correct_announced(
        &self,
        folder: &Path,
        head: Option<&str>,
        paths: &mut BTreeMap<PathBuf, Change>,
    ) -> Result<(), Error> {
        let unsure = paths.iter().filter(|(_, one)| one.can_be_announced());
        let unsure: Vec<_> = unsure.map(|(path, _)| path.clone()).collect();
        for some in unsure.chunks(NAMES) {
            let mut known = BTreeSet::new();
            if let Some(head) = head {
                let args = ["ls-tree", "-z", "--name-only", "--full-tree", head, "--"];
                let names: Vec<_> = some.iter().map(|path| path.as_os_str()).collect();
                let output = success(self.ask_about(folder, &args, &names, MAX_OUTPUT)?)?;
                let lines = output.split(|b| *b == 0);
                known.extend(lines.map(|name| PathBuf::from(OsStr::from_bytes(name))));
            }
            for path in some.iter().filter(|path| !known.contains(*path)) {
                if let Some(one) = paths.get_mut(path) {
                    (one.committed, one.staged, one.is_staged) = (None, None, true);
                }
            }
        }
        Ok(())
    }

    /// Gives `tell` the path of each file that Git keeps, sorted.
    pub fn kept(
        &self,
        folder: &Path,
        tell: &mut dyn FnMut(&Path) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let tool = self.tool(folder, &["ls-files", "-z"]);
        let tool = tool.env("GIT_WORK_TREE", folder);
        is_whole(self.run_lines(&tool, &mut |line| tell(Path::new(OsStr::from_bytes(line))))?)
    }

    /// One version of a file as Git keeps it, without any filter. For something small.
    pub fn contents(&self, folder: &Path, object: &str) -> Result<Vec<u8>, Error> {
        success(self.ask(folder, &["cat-file", "blob", object])?)
    }

    /// The same for one of any size.
    pub fn write(&self, folder: &Path, object: &str, to: File) -> Result<(), Error> {
        let tool = self.tool(folder, &["cat-file", "blob", object]);
        success(self.run(&tool.output(to))?).map(drop)
    }

    /// Makes the index say the same about these paths as the commit does. `None` is for
    /// one that the commit does not have. `head` is that commit. `lines` is an empty file
    /// to write them in. All of them change in one step, or none does. This starts no
    /// hook, and Git does not look at the files.
    pub fn unstage(
        &self,
        folder: &Path,
        head: Option<&str>,
        paths: &[(&str, Option<&Version>)],
        mut lines: File,
    ) -> Result<(), Error> {
        let nothing = "0".repeat(head.map_or(40, str::len));
        let mut text = Vec::new();
        for (path, version) in paths {
            // A mode of 0 takes it out, and then Git does not look at the object.
            let (mode, object) = version.map_or(("0", &*nothing), |v| (&v.mode, &v.object));
            write!(text, "{mode} {object}\t{path}\0").map_err(written)?;
        }
        lines.write_all(&text).map_err(written)?;
        lines.rewind().map_err(written)?;
        let args = [&STRICT[..], &["update-index", "-z", "--index-info"]].concat();
        let tool = self.without_hooks(folder, &args)?;
        success(self.run(&tool.input(lines))?).map(drop)
    }
}

fn written(e: io::Error) -> Error {
    Error::new(
        ErrorCode::Internal,
        format!("cannot tell Git what to do: {e}"),
    )
}

/// Reads what `git status --porcelain=v2 -z` says about each path.
#[derive(Default)]
struct Lines {
    found: BTreeMap<PathBuf, Change>,
    /// How long the names are together.
    length: usize,
}

impl Lines {
    fn add(&mut self, line: &[u8]) -> Result<(), Error> {
        self.length += line.len();
        if self.length > MAX_OUTPUT {
            let message = "there are too many changes to look at each of them";
            return Err(Error::new(ErrorCode::MessageTooLarge, message));
        }
        self.read(line)
            .ok_or_else(|| not_understood("the state of a checkout"))
    }

    fn at(&mut self, name: &[u8]) -> &mut Change {
        // Git ends the name of a folder with a slash.
        let path = Path::new(OsStr::from_bytes(name)).components().collect();
        self.found.entry(path).or_default()
    }

    /// `None` if Fleet does not understand it.
    fn read(&mut self, line: &[u8]) -> Option<()> {
        match line {
            [b'1', b' ', staged, changed, b' ', rest @ ..] => {
                let mut parts = rest.splitn(7, |b| *b == b' ');
                let mut next = || parts.next();
                let _submodule = next()?;
                let (committed, indexed, there) = (next()?, next()?, next()?);
                let (old, new) = (next()?, next()?);
                let name = next()?;
                let (committed, indexed) = (version(committed, old)?, version(indexed, new)?);
                // A file that is only announced (`git add -N`) is in neither of them.
                let is_announced = committed.is_none() && indexed.is_none();
                let one = self.at(name);
                (one.committed, one.staged) = (committed, indexed);
                one.is_staged = *staged != b'.' || is_announced;
                one.is_changed = *changed != b'.';
                one.is_gone = there == b"000000";
            }
            [b'u', b' ', rest @ ..] => {
                let name = rest.splitn(10, |b| *b == b' ').nth(9)?;
                self.at(name).is_conflicted = true;
            }
            [b'?', b' ', name @ ..] => {
                // This comes after what Git follows.
                let one = self.at(name);
                (one.is_new, one.is_gone) = (true, false);
            }
            // Fleet asks for no renames. The rest is read elsewhere.
            [b'2', b' ', ..] => return None,
            _ => {}
        }
        Some(())
    }
}

/// `None` inside if there is no such version.
fn version(mode: &[u8], object: &[u8]) -> Option<Option<Version>> {
    let mode = from_utf8(mode).ok()?;
    let is_mode = mode.len() == 6 && mode.bytes().all(|b| b.is_ascii_digit());
    let is_there = mode != "000000";
    let object = commit(object);
    match (is_mode, is_there, object) {
        (true, true, Some(object)) => Some(Some(Version {
            mode: mode.into(),
            object,
        })),
        (true, false, _) => Some(None),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Option<BTreeMap<PathBuf, Change>> {
        let mut lines = Lines::default();
        text.lines()
            .try_for_each(|line| lines.read(line.as_bytes()))?;
        Some(lines.found)
    }

    #[test]
    fn each_path_has_the_versions_that_git_keeps() {
        let none = "0".repeat(40);
        let text = format!(
            "# branch.head main\n1 .M N... 100644 100644 100755 1a 1a a b\n\
             1 MD N... 100644 120000 000000 1a 2b c\n1 .A N... 000000 000000 100644 {none} {none} d\n\
             1 D. N... 100755 000000 000000 1a {none} e\n? e/\n? f g/\n\
             u UU N... 100644 100644 100644 100644 1a 2b 3c h i\n! j\n"
        );
        let found = read(&text).unwrap();
        let at = |path: &str| &found[Path::new(path)];
        let version = |mode: &str, object: &str| {
            Some(Version {
                mode: mode.into(),
                object: object.into(),
            })
        };
        assert_eq!(found.len(), 6);
        let changed = at("a b");
        assert_eq!(changed.committed, version("100644", "1a"));
        assert!(changed.is_changed && !changed.is_staged);
        assert_eq!(at("c").staged, version("120000", "2b"));
        assert!(at("c").is_changed && at("c").is_staged);
        assert!(at("d").is_staged && at("d").committed.is_none());
        // Git does not follow it any more, and it is still there.
        assert!(at("c").is_gone && !at("e").is_gone);
        assert!(at("e").is_staged && at("e").is_new && at("e").staged.is_none());
        assert!(at("f g").is_new && at("h i").is_conflicted);
    }

    #[test]
    fn what_is_not_understood_is_no_answer() {
        for wrong in [
            "1 .M N... 100644",
            "1 .M N... x 100644 100644 1a 1a a",
            "u x",
        ] {
            assert_eq!(read(wrong), None, "{wrong}");
        }
        assert_eq!(read("2 R. N... 1 1 1 1a 1a R100 new\nold"), None);
    }
}
