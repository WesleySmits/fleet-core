//! What the owner wants: `fleet.toml` and the exact pins in `fleet.lock`.
//!
//! `parse` turns text into typed values or problems. This file is the edge: it
//! finds and reads the two files, and looks whether pinned files exist. `pin`
//! brings the lock file in line with the source folders.

mod extend;
mod insert;
mod outputs;
mod parse;
mod pin;
mod reader;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub use self::extend::{Draft, Drafted, Entry, extend};
pub(crate) use self::insert::{Line, Setting, insert, listed, written};
pub(crate) use self::outputs::{Output, fits, outputs};
pub use self::parse::{absolute_path, host, remote_program};
pub use self::pin::{Change, PinReport, Pinned, PinnedPackage, pin};
pub(crate) use self::pin::{Scope, files_in, foresee, pin_if, pin_only, preview, tree, write};
use self::reader::At;
use crate::contract::Message;
use crate::error::{Error, ErrorCode, printable};
use crate::model::{Desired, Digest, MAX_INSTRUCTIONS_BYTES, RelativePath, join};

/// Always next to the configuration.
pub(crate) const LOCK_FILE: &str = "fleet.lock";

/// The largest configuration or lock file that Fleet reads.
pub const MAX_FILE_BYTES: usize = 512 * 1024;

/// How many `.`, `[` and `{` one file may have. Every nested table needs one of
/// them, and in memory a table is hundreds of times larger than that.
const MAX_NESTING_MARKS: usize = 20_000;

/// How many problems a report lists. It has to fit in one message.
const MAX_PROBLEMS: usize = 200;

/// Why a configuration file was used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChosenBy {
    /// `--config` on the command line.
    Option,
    /// The variable `FLEET_CONFIG`.
    Environment,
    /// Neither was given.
    Default,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    /// Absolute.
    pub path: String,
    pub chosen_by: ChosenBy,
}

impl Location {
    /// The current folder never supplies a configuration by itself: a cloned
    /// repository could otherwise decide what is installed. For that reason a
    /// relative path is only accepted from the command line.
    pub fn choose(
        option: Option<OsString>,
        environment: Option<OsString>,
        home: Option<OsString>,
    ) -> Result<Self, Error> {
        let usage = |message: &str| Error::new(ErrorCode::Usage, message);
        let (path, chosen_by) = if let Some(path) = option {
            let path = std::path::absolute(path);
            (
                path.map_err(|e| usage(&format!("--config: {e}")))?,
                ChosenBy::Option,
            )
        } else if let Some(path) = environment {
            (path.into(), ChosenBy::Environment)
        } else {
            let home = home.ok_or_else(|| usage("HOME is not set; use --config"))?;
            let path = Path::new(&home).join(".config/fleet/fleet.toml");
            (path, ChosenBy::Default)
        };
        if !path.is_absolute() {
            return Err(usage(match chosen_by {
                ChosenBy::Environment => "FLEET_CONFIG must be an absolute path",
                _ => "HOME must be an absolute path",
            }));
        }
        // Anything else could only be shown, or put in JSON, as another path.
        let path = path.into_os_string().into_string();
        let path = path.map_err(|_| usage("the configuration path is not UTF-8"))?;
        Ok(Self { path, chosen_by })
    }

    /// Where the lock file is. Package sources are relative to it.
    pub(crate) fn folder(&self) -> &Path {
        let path = Path::new(&self.path);
        path.parent().unwrap_or(path)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum File {
    Config,
    Lock,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Problem {
    pub file: File,
    /// Counted from 1. Missing if the problem is the file itself.
    pub line: Option<u32>,
    pub code: ErrorCode,
    pub message: String,
}

impl Problem {
    fn new(file: File, line: Option<u32>, code: ErrorCode, message: impl AsRef<str>) -> Self {
        Self {
            file,
            line,
            code,
            message: printable(message.as_ref()),
        }
    }

    fn reason(self) -> Reason {
        (self.code, self.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    /// The absolute path of the configuration file.
    pub config: String,
    pub chosen_by: ChosenBy,
    /// The absolute path of the lock file, always next to the configuration.
    pub lock: String,
    /// Sorted by file and line. A very long list is cut off.
    pub problems: Vec<Problem>,
    /// Also counts the problems that were cut off.
    pub problem_count: u64,
}

impl Message for Report {
    const SCHEMA: &'static str = "fleet.config-check";
}

pub struct Checked {
    pub report: Report,
    /// The folder of the lock file. Package sources are relative to it.
    pub folder: PathBuf,
    /// Present exactly when there are no problems.
    pub desired: Option<Desired>,
}

impl Checked {
    fn new(location: &Location, mut problems: Vec<Problem>, desired: Option<Desired>) -> Self {
        let folder = location.folder();
        problems.sort_by_key(|problem| (problem.file, problem.line));
        let problem_count = problems.len() as u64;
        problems.truncate(MAX_PROBLEMS);
        Self {
            report: Report {
                config: location.path.clone(),
                chosen_by: location.chosen_by,
                lock: folder.join(LOCK_FILE).display().to_string(),
                problems,
                problem_count,
            },
            folder: folder.to_owned(),
            desired,
        }
    }
}

/// Reads and checks both files. Anything wrong is a problem in the report, so
/// that one unreadable file does not hide the other problems.
pub fn load(location: &Location) -> Checked {
    load_as(location, Scope::default())
}

/// The same, with the text of the configuration in this scope.
fn load_as(location: &Location, scope: Scope<'_>) -> Checked {
    let folder = location.folder();
    let mut problems = Vec::new();
    let config = read_config(location, scope, &mut problems);
    let lock = read(File::Lock, &folder.join(LOCK_FILE), &mut problems);
    let desired = check(folder, config, lock.as_deref(), &mut problems);
    Checked::new(location, problems, desired)
}

/// The text of the configuration, with what a [`pin`] would do now. `None` if there is no
/// configuration yet.
pub(crate) fn current(location: &Location) -> Result<Option<(String, Pinned)>, Error> {
    let path = Path::new(&location.path);
    if pin::is_missing(path) {
        return Ok(None);
    }
    let pinned = preview(location, Scope::default())?;
    // An unreadable one is a problem in the report already.
    let text = read_text(path).unwrap_or_default();
    let is_other = |desired: &Desired| desired.config != Digest::of(text.as_bytes());
    if pinned.checked.desired.as_ref().is_some_and(is_other) {
        let message = format!("{} was changed in the meantime; try again", location.path);
        return Err(Error::new(ErrorCode::Busy, message));
    }
    Ok(Some((text, pinned)))
}

fn read_config(
    location: &Location,
    scope: Scope<'_>,
    problems: &mut Vec<Problem>,
) -> Option<parse::Config> {
    let text = match scope.config {
        None => read(File::Config, Path::new(&location.path), problems)?,
        Some(new) => {
            let is_right = check_size(new.as_bytes()).map_err(|reason| (None, reason));
            readable(File::Config, is_right.map(|()| new.to_owned()), problems)?
        }
    };
    let mut config = parse::config(&text, problems)?;
    read_instructions(location.folder(), &mut config, scope, problems);
    Some(config)
}

/// Reads the parts of all general instructions and puts them together. No message says
/// what is in them.
fn read_instructions(
    folder: &Path,
    config: &mut parse::Config,
    scope: Scope<'_>,
    problems: &mut Vec<Problem>,
) {
    let new = scope.texts.into_iter().flatten();
    let new = new.map(|(part, text)| (part.clone(), Ok(text.clone())));
    let mut known: BTreeMap<_, _> = new.collect();
    for part in config.instructions().flat_map(|draft| &draft.parts) {
        let read = || read_part(folder, &part.value);
        known.entry(part.value.clone()).or_insert_with(read);
    }
    for draft in config.instructions() {
        let (mut texts, mut size) = (Vec::new(), 0);
        for part in &draft.parts {
            let mut refuse = |(code, message): Reason| {
                problems.push(Problem::new(File::Config, Some(part.line), code, message));
            };
            match &known[&part.value] {
                Ok(text) => {
                    size += joined_size(text);
                    texts.push(text.as_str());
                }
                Err(reason) => refuse(reason.clone()),
            }
            if size > MAX_INSTRUCTIONS_BYTES {
                refuse(too_long(&part.value));
                break;
            }
        }
        // One text alone is placed exactly as it is.
        draft.text = Some(match &texts[..] {
            [one] => (*one).to_owned(),
            _ => join(texts),
        });
    }
}

/// One part. Some editors put a mark at the start, which would end up in the middle.
fn read_part(folder: &Path, part: &RelativePath) -> Result<String, Reason> {
    look(folder, part, false)?;
    match text_in(&folder.join(part.as_str())) {
        Ok(text) => Ok(text
            .strip_prefix('\u{feff}')
            .map(str::to_owned)
            .unwrap_or(text)),
        Err((ErrorCode::MessageTooLarge, _)) => Err(too_long(part)),
        Err((code, reason)) => Err((code, format!("{part} {reason}"))),
    }
}

/// A file with instructions as it is, if a configuration can have it as a part. The reason
/// goes behind its name, and does not say what is in it.
pub(crate) fn text_in(path: &Path) -> Result<String, Reason> {
    let bytes = read_bytes(path, MAX_INSTRUCTIONS_BYTES)?;
    let is_long = bytes.len() > MAX_INSTRUCTIONS_BYTES;
    let text = match String::from_utf8(bytes) {
        Err(_) if !is_long => return Err((ErrorCode::InvalidSyntax, "is not UTF-8".to_owned())),
        text => text.unwrap_or_default(),
    };
    if is_long || joined_size(&text) > MAX_INSTRUCTIONS_BYTES {
        let reason = format!("is larger than {MAX_INSTRUCTIONS_BYTES} bytes");
        return Err((ErrorCode::MessageTooLarge, reason));
    }
    let said = text.strip_prefix('\u{feff}').unwrap_or(&text);
    if said.trim_end().is_empty() {
        return Err((ErrorCode::InvalidValue, "is empty".to_owned()));
    }
    Ok(text)
}

/// How much a part adds to a text, with the empty line after it.
fn joined_size(text: &str) -> usize {
    text.trim_end().len() + 2
}

fn too_long(part: &RelativePath) -> Reason {
    let most = MAX_INSTRUCTIONS_BYTES;
    let message = format!("with {part} the instructions are larger than {most} bytes");
    (ErrorCode::MessageTooLarge, message)
}

/// Everything about the text of a lock file, on its own and with the rest.
fn check(
    folder: &Path,
    config: Option<parse::Config>,
    lock: Option<&str>,
    problems: &mut Vec<Problem>,
) -> Option<Desired> {
    let lock = parse::lock(lock?, problems)?;
    look_for_sources(folder, &lock, problems);
    parse::combine(config?, lock, problems)
}

fn read(file: File, path: &Path, problems: &mut Vec<Problem>) -> Option<String> {
    readable(file, read_text(path), problems)
}

fn readable(
    file: File,
    result: Result<String, (Option<u32>, Reason)>,
    problems: &mut Vec<Problem>,
) -> Option<String> {
    result
        .map_err(|(line, (code, reason))| {
            let message = format!("this file {reason}");
            problems.push(Problem::new(file, line, code, message));
        })
        .ok()
}

/// What is wrong, to be put after the name of the file or folder.
pub(crate) type Reason = (ErrorCode, String);

/// The contents, or one byte more than `most` of a file that is larger.
fn read_bytes(path: &Path, most: usize) -> Result<Vec<u8>, Reason> {
    // Looked at first, because opening a pipe would wait for a writer.
    let found = std::fs::metadata(path).map_err(|e| unreadable(&e))?;
    if !found.is_file() {
        let reason = "is not a regular file".to_owned();
        return Err((ErrorCode::InvalidValue, reason));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(most as u64 + 1).read_to_end(&mut bytes))
        .map_err(|e| unreadable(&e))?;
    Ok(bytes)
}

fn read_text(path: &Path) -> Result<String, (Option<u32>, Reason)> {
    let bytes = read_bytes(path, MAX_FILE_BYTES).map_err(|reason| (None, reason))?;
    check_size(&bytes).map_err(|reason| (None, reason))?;
    String::from_utf8(bytes).map_err(|e| {
        let before = &e.as_bytes()[..e.utf8_error().valid_up_to()];
        let line = 1 + before.iter().filter(|&&b| b == b'\n').count() as u32;
        let reason = (ErrorCode::InvalidSyntax, "is not UTF-8".to_owned());
        (Some(line), reason)
    })
}

/// Refuses text that would cost too much to parse.
fn check_size(bytes: &[u8]) -> Result<(), Reason> {
    let refuse = |reason| Err((ErrorCode::MessageTooLarge, reason));
    if bytes.len() > MAX_FILE_BYTES {
        return refuse(format!("is larger than {MAX_FILE_BYTES} bytes"));
    }
    let marks = bytes.iter().filter(|b| b".[{".contains(b)).count();
    if marks > MAX_NESTING_MARKS {
        return refuse("has too many tables".to_owned());
    }
    Ok(())
}

/// Finds pinned files that are gone and links that lead elsewhere. It looks at
/// names and types only; contents are compared when they are installed.
fn look_for_sources(folder: &Path, lock: &parse::Lock, problems: &mut Vec<Problem>) {
    let mut found = |folder: &Path, path: &At<RelativePath>, want_folder| {
        let result = look(folder, &path.value, want_folder);
        if let Err((code, message)) = &result {
            problems.push(Problem::new(File::Lock, Some(path.line), *code, message));
        }
        result.is_ok()
    };
    for pin in &lock.pins {
        let Some(source) = &pin.source else { continue };
        if found(folder, source, true) {
            let source = folder.join(source.value.as_str());
            for path in &pin.paths {
                found(&source, path, false);
            }
        }
    }
}

/// Checks every part of the path, because a link halfway leads elsewhere too.
fn look(folder: &Path, path: &RelativePath, want_folder: bool) -> Result<(), Reason> {
    let mut place = folder.to_owned();
    let mut parts = path.as_str().split('/').peekable();
    while let Some(part) = parts.next() {
        place.push(part);
        let is_folder = want_folder || parts.peek().is_some();
        let (code, reason) = match std::fs::symlink_metadata(&place) {
            Err(e) => unreadable(&e),
            Ok(found) if found.is_symlink() => {
                (ErrorCode::UnsafePath, "is a symbolic link".to_owned())
            }
            Ok(found) if is_folder && !found.is_dir() => {
                (ErrorCode::InvalidValue, "is not a folder".to_owned())
            }
            Ok(found) if !is_folder && !found.is_file() => {
                (ErrorCode::InvalidValue, "is not a regular file".to_owned())
            }
            Ok(_) => continue,
        };
        let shown = place.strip_prefix(folder).unwrap_or(&place).display();
        return Err((code, format!("{shown} {reason}")));
    }
    // A disk that ignores case finds a name that other computers would not.
    let (code, reason) = match std::fs::canonicalize(&place) {
        Ok(real) if real.ends_with(path.as_str()) => return Ok(()),
        Ok(_) => (
            ErrorCode::MissingFile,
            "differs from the name on disk in upper and lower case".to_owned(),
        ),
        Err(e) => unreadable(&e),
    };
    Err((code, format!("{path} {reason}")))
}

pub(crate) fn unreadable(error: &io::Error) -> Reason {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            (ErrorCode::MissingFile, "does not exist".to_owned())
        }
        _ => (ErrorCode::Unreadable, format!("cannot be read: {error}")),
    }
}
