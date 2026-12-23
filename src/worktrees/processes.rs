//! Which programs work in a folder: it is their current folder, or they have
//! something in it open. Their names are kept, and never what they were started with.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::error::{Error, ErrorCode};
use crate::model::Problems;
use crate::model::worktree::Processes;

/// The most names of programs for one folder.
const MOST_NAMES: usize = 5;

/// What was seen of the programs on this computer.
#[derive(Default)]
pub struct Seen {
    /// How many programs could be read.
    pub count: u32,
    pub inside: BTreeMap<PathBuf, Processes>,
    pub problems: Problems,
}

/// Adds up one program after the other.
struct Folders<'a> {
    folders: &'a BTreeSet<PathBuf>,
    seen: Seen,
}

impl Folders<'_> {
    fn add<'p>(&mut self, name: &str, paths: impl Iterator<Item = &'p Path>) {
        self.seen.count += 1;
        let around = |path: &Path| {
            // One of these can be in another one.
            let all = path.ancestors().filter_map(|path| self.folders.get(path));
            all.cloned().collect::<Vec<_>>()
        };
        let inside: BTreeSet<_> = paths.flat_map(around).collect();
        for folder in inside {
            let found = self.seen.inside.entry(folder).or_default();
            found.count += 1;
            let is_new = !found.names.iter().any(|known| known == name);
            if is_new && found.names.len() < MOST_NAMES {
                found.names.push(name.into());
            }
        }
    }
}

/// Looks once for all these canonical folders. An error means that nothing is known.
pub fn read(folders: &BTreeSet<PathBuf>, stop: &AtomicBool) -> Result<Seen, Error> {
    let seen = Seen::default();
    let mut all = Folders { folders, seen };
    system::read(&mut all, stop)?;
    match all.seen.count {
        // At least this program itself runs.
        0 => Err(Error::new(
            ErrorCode::Unreadable,
            "no program at all could be seen",
        )),
        _ => Ok(all.seen),
    }
}

fn others(message: String) -> Error {
    Error::new(ErrorCode::NotPermitted, message)
}

#[cfg(target_os = "macos")]
mod system {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::*;
    use crate::tool::Tool;

    const LSOF: &str = "/usr/sbin/lsof";
    const LIMIT: Duration = Duration::from_secs(20);
    const MOST: usize = 16 * 1024 * 1024;

    pub fn read(all: &mut Folders<'_>, stop: &AtomicBool) -> Result<(), Error> {
        // No names of computers or ports, no warnings, and for each open file only its
        // name.
        let tool = Tool::new(LSOF).args(["-n", "-P", "-w", "-F", "pcn"]);
        let told = tool.limit(LIMIT).most(MOST).run_while(&mut || match stop
            .load(Ordering::Relaxed)
        {
            true => Err(Error::new(ErrorCode::Internal, "nobody waits for it")),
            false => Ok(()),
        })?;
        parse(&told.success()?, all);
        if !rustix::process::geteuid().is_root() {
            let message = "macOS does not tell what the programs of other users have open";
            all.seen.problems.add(others(message.into()));
        }
        Ok(())
    }

    /// Each line begins with a letter that says what it is. A program begins with `p`.
    pub fn parse(output: &[u8], all: &mut Folders<'_>) {
        let mut name = None::<String>;
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut end = |name: Option<String>, paths: &mut Vec<PathBuf>| {
            if let Some(name) = name {
                all.add(&name, paths.iter().map(PathBuf::as_path));
            }
            paths.clear();
        };
        for line in output.split(|b| *b == b'\n') {
            match line {
                [b'p', ..] => end(name.replace(String::new()), &mut paths),
                [b'c', text @ ..] => {
                    let text = plain(text);
                    name = Some(text.to_string_lossy().into_owned());
                }
                [b'n', path @ ..] if path.starts_with(b"/") => paths.push(plain(path).into()),
                _ => {}
            }
        }
        end(name, &mut paths);
    }

    /// In the plain language that a tool gets, everything that is not ASCII is written
    /// as `\xc3`, and a few characters as `\n`.
    fn plain(text: &[u8]) -> OsString {
        let mut bytes = Vec::with_capacity(text.len());
        let mut rest = text;
        while let [first, after @ ..] = rest {
            let known = match rest {
                [b'\\', b'x', high, low, ..] => {
                    let digits = [*high, *low];
                    let digits = std::str::from_utf8(&digits).ok();
                    digits.and_then(|digits| Some((u8::from_str_radix(digits, 16).ok()?, 4)))
                }
                [b'\\', letter, ..] => {
                    let known = [
                        (b'\\', b'\\'),
                        (b'n', b'\n'),
                        (b't', b'\t'),
                        (b'r', b'\r'),
                        (b'b', 8),
                        (b'f', 12),
                    ];
                    let known = known.iter().find(|(sign, _)| sign == letter);
                    known.map(|(_, byte)| (*byte, 2))
                }
                _ => None,
            };
            match known {
                Some((byte, length)) => {
                    bytes.push(byte);
                    rest = &rest[length..];
                }
                None => {
                    bytes.push(*first);
                    rest = after;
                }
            }
        }
        OsString::from_vec(bytes)
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::fs;
    use std::io::ErrorKind;
    use std::sync::atomic::Ordering;

    use super::*;

    pub fn read(all: &mut Folders<'_>, stop: &AtomicBool) -> Result<(), Error> {
        let wrong = |e| Error::new(ErrorCode::Unreadable, format!("cannot read /proc: {e}"));
        let mut hidden = 0;
        for entry in fs::read_dir("/proc").map_err(wrong)? {
            if stop.load(Ordering::Relaxed) {
                return Err(Error::new(ErrorCode::Internal, "nobody waits for it"));
            }
            let entry = entry.map_err(wrong)?;
            let is_number = |name: &str| name.bytes().all(|b| b.is_ascii_digit());
            if !entry.file_name().to_str().is_some_and(is_number) {
                continue;
            }
            match program(&entry.path()) {
                Ok((name, paths)) => all.add(&name, paths.iter().map(PathBuf::as_path)),
                Err(e) if e.kind() == ErrorKind::PermissionDenied => hidden += 1,
                // It ended in the meantime.
                Err(_) => {}
            }
        }
        if hidden > 0 {
            let message = format!("{hidden} programs of other users do not show what they use");
            all.seen.problems.add(others(message));
        }
        Ok(())
    }

    fn program(folder: &Path) -> std::io::Result<(String, Vec<PathBuf>)> {
        let mut paths = vec![fs::read_link(folder.join("cwd"))?];
        // A program can be gone from the disk, and one of the system has none.
        paths.extend(fs::read_link(folder.join("exe")).ok());
        for open in fs::read_dir(folder.join("fd"))? {
            // Closed in the meantime.
            paths.extend(open.and_then(|open| fs::read_link(open.path())).ok());
        }
        let name = fs::read(folder.join("comm"))?;
        let name = String::from_utf8_lossy(name.trim_ascii_end()).into_owned();
        Ok((name, paths))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_belongs_to_each_folder_that_it_works_in() {
        let folders = ["/a/one", "/a/one/in", "/a/two"].map(PathBuf::from).into();
        let mut all = Folders {
            folders: &folders,
            seen: Seen::default(),
        };
        let mut add = |name, paths: &[&str]| all.add(name, paths.iter().map(Path::new));
        add("sh", &["/a/one", "/a/one/x", "/"]);
        add("sh", &["/a/one/in/deep/er"]);
        add("vim", &["/a/ones", "/a", "/b/a/two"]);
        assert_eq!(all.seen.count, 3);
        let inside = |path: &str| all.seen.inside.get(Path::new(path)).cloned();
        let one = inside("/a/one").unwrap();
        assert_eq!((one.count, one.names), (2, vec!["sh".to_owned()]));
        assert_eq!(inside("/a/one/in").unwrap().count, 1);
        assert_eq!(inside("/a/two"), None);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_answer_of_lsof_is_read_with_odd_names() {
        let folders = ["/a/é x", "/a/b\nc\\"].map(PathBuf::from).into();
        let mut all = Folders {
            folders: &folders,
            seen: Seen::default(),
        };
        let text = b"p1\ncsh\nfcwd\nn/a/\\xc3\\xa9 x\nftxt\nn/bin/sh\nf3\nn->0x12\n\
            p23\ncodd\\x20one\nfcwd\nn/a/b\\nc\\\\/d\np4\ncidle\nfcwd\nn/\n";
        system::parse(text, &mut all);
        assert_eq!(all.seen.count, 3);
        let names: Vec<_> = all.seen.inside.values().map(|one| &one.names[..]).collect();
        assert_eq!(names, [["odd one"], ["sh"]]);
    }
}
