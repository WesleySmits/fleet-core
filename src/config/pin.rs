//! Brings `fleet.lock` in line with the source folders. It changes pieces of
//! the text and never writes the file anew, so everything else in it stays
//! byte for byte.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File as OpenFile;
use std::io::{BufRead, BufReader, Read as _};
use std::ops::Range;
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use toml::Spanned;
use toml::de::{DeTable, DeValue};

use super::reader::{flag, max_entries, number};
use super::{
    Checked, Desired, File, LOCK_FILE, Location, Problem, Reason, Report, check, check_size, look,
    parse, read, read_config, read_text, unreadable,
};
use crate::contract::Message;
use crate::error::{Error, ErrorCode};
use crate::model::{
    Digest, MAX_PACKAGE_BYTES, Package, PackageFile, PackageName, RelativePath, SKILL_FILE,
    path_clashes, tree_digest,
};
use crate::store::{dir, publish};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change {
    /// It had no pin.
    Added,
    /// Its files were not those in its folder.
    Changed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedPackage {
    pub name: PackageName,
    pub change: Change,
}

impl PinnedPackage {
    fn new(name: &PackageName, change: Change) -> Self {
        let name = name.clone();
        Self { name, change }
    }
}

/// What `fleet config pin` did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinReport {
    /// Empty if everything was right already.
    pub packages: Vec<PinnedPackage>,
    /// Both files as they are now.
    pub check: Report,
}

impl Message for PinReport {
    const SCHEMA: &'static str = "fleet.config-pin";
}

pub struct Pinned {
    /// What was written. Empty means that the lock file was not touched.
    pub packages: Vec<PinnedPackage>,
    /// The same as [`load`](super::load) gives now, or the reasons why nothing
    /// was written.
    pub checked: Checked,
}

/// Pins the files that are in the source folders now, and the skills in a
/// profile that have a folder but no pin. Writes nothing if the lock file would
/// have a problem. A problem in the configuration alone does not stop it.
pub fn pin(location: &Location) -> Result<Pinned, Error> {
    let scope = Scope {
        needs_lock: true,
        ..Scope::default()
    };
    pin_only(location, scope)
}

/// Pins only what is in this scope.
pub(crate) fn pin_only(location: &Location, scope: Scope<'_>) -> Result<Pinned, Error> {
    draft(location, scope)?.write(location)
}

/// The same, but only if `check` agrees with exactly what would be written.
pub(crate) fn pin_if(
    location: &Location,
    scope: Scope<'_>,
    check: impl FnOnce(&Pinned) -> Result<(), Error>,
) -> Result<Pinned, Error> {
    let draft = draft(location, scope)?;
    check(&draft.pinned)?;
    draft.write(location)
}

/// What the configuration asks for after a [`pin_only`]. Writes nothing.
pub(crate) fn preview(location: &Location, scope: Scope<'_>) -> Result<Pinned, Error> {
    Ok(draft(location, scope)?.pinned)
}

/// Why the configuration in this scope cannot be used once these packages are next to it,
/// as far as the two texts can say that.
pub(crate) fn foresee(
    location: &Location,
    scope: Scope<'_>,
    packages: &[&Package],
) -> Result<Option<Reason>, Error> {
    let Draft { pinned, text } = draft(location, scope)?;
    let Some((_, lock)) = text else {
        let mut problems = pinned.checked.report.problems.into_iter();
        return Ok(problems.next().map(Problem::reason));
    };
    let root = DeTable::parse(&lock).map_err(|e| Error::new(ErrorCode::Internal, e.message()))?;
    let list = root.get_ref().get_key_value("package");
    let mut edits = Edits::new(&lock);
    let add = |p: &&Package| edits.package(list, &p.name, &p.source, &p.files);
    if let Err(reason) = packages.iter().try_for_each(add) {
        return Ok(Some(reason));
    }
    let (lock, _) = edits.apply();
    if let Err((code, reason)) = check_size(lock.as_bytes()) {
        return Ok(Some((code, format!("{LOCK_FILE} {reason}"))));
    }
    let mut problems = Vec::new();
    let config = read_config(location, scope, &mut problems);
    if let Some((config, lock)) = config.zip(parse::lock(&lock, &mut problems)) {
        parse::combine(config, lock, &mut problems);
    }
    let mut problems = problems.into_iter();
    Ok(problems.next().map(Problem::reason))
}

/// The digest of the files that are in the folder of this package now.
pub(crate) fn tree(location: &Location, source: &RelativePath) -> Result<Digest, Error> {
    let files = scan(location.folder(), source);
    tree_digest(&files.map_err(|(code, reason)| Error::new(code, reason))?)
}

/// What a draft is for.
#[derive(Clone, Copy, Default)]
pub(crate) struct Scope<'a> {
    /// The text of the configuration if that is not written yet.
    pub config: Option<&'a str>,
    /// Pins only these packages, and only if their files are exactly these. `None` for all
    /// as they are.
    pub only: Option<&'a BTreeMap<PackageName, Digest>>,
    /// What will be in the parts of general instructions that are not there yet.
    pub texts: Option<&'a BTreeMap<RelativePath, String>>,
    /// Whether it is a problem if there is no lock file, also if no skill needs it.
    pub needs_lock: bool,
}

impl Scope<'_> {
    fn has(&self, name: &PackageName) -> bool {
        self.only.is_none_or(|only| only.contains_key(name))
    }

    /// The files of a package in this scope.
    fn scan(
        &self,
        folder: &Path,
        name: &PackageName,
        source: &RelativePath,
    ) -> Result<Vec<PackageFile>, Reason> {
        let files = scan(folder, source)?;
        let expected = self.only.and_then(|only| only.get(name));
        let is_right = |expected: &Digest| tree_digest(&files).is_ok_and(|tree| tree == *expected);
        if !expected.is_none_or(is_right) {
            let reason = "was changed after somebody looked at it".to_owned();
            return Err(named(source, (ErrorCode::NotApproved, reason)));
        }
        Ok(files)
    }
}

struct Draft {
    pinned: Pinned,
    /// The lock file as it is, if there is one, and as it has to be. `None` if that would
    /// have a problem.
    text: Option<(Option<String>, String)>,
}

impl Draft {
    fn stopped(location: &Location, problems: Vec<Problem>) -> Self {
        Self {
            pinned: Pinned {
                packages: Vec::new(),
                checked: Checked::new(location, problems, None),
            },
            text: None,
        }
    }

    fn write(self, location: &Location) -> Result<Pinned, Error> {
        let Self { pinned, text } = self;
        if let Some((old, new)) = text.filter(|_| !pinned.packages.is_empty()) {
            let path = location.folder().join(LOCK_FILE);
            write(location, &path, old.as_deref(), &new)?;
        }
        Ok(pinned)
    }
}

fn draft(location: &Location, scope: Scope<'_>) -> Result<Draft, Error> {
    let folder = location.folder();
    let path = folder.join(LOCK_FILE);
    let mut problems = Vec::new();
    let config = read_config(location, scope, &mut problems);
    let is_new = is_missing(&path);
    let old = if is_new {
        Some("schema = 1\n".to_owned())
    } else {
        read(File::Lock, &path, &mut problems)
    };
    let stopped = |problems| Ok(Draft::stopped(location, problems));

    // Of a readable file, only what new files cannot solve and what would name
    // a line of the new text later.
    let mut found = Vec::new();
    let lock = old
        .as_deref()
        .and_then(|text| parse::lock(text, &mut found));
    found.retain(|problem| lock.is_none() || problem.code == ErrorCode::DuplicatePin);
    let mut is_stopped = !found.is_empty();
    problems.append(&mut found);
    let (Some(config), Some(old), Some(lock)) = (config, old, lock) else {
        return stopped(problems);
    };

    let mut stop = |file, line, (code, message): Reason| {
        is_stopped = true;
        problems.push(Problem::new(file, Some(line), code, message));
    };
    let root = DeTable::parse(&old).map_err(|e| Error::new(ErrorCode::Internal, e.message()))?;
    let list = root.get_ref().get_key_value("package");
    let mut edits = Edits::new(&old);
    let mut packages = Vec::new();
    // `parse::lock` left out the same elements.
    let tables = elements(list).filter(|element| element.get_ref().is_table());
    for (pin, table) in lock.pins.iter().zip(tables) {
        let (Some(name), Some(source)) = (&pin.name, &pin.source) else {
            continue;
        };
        if !scope.has(name) {
            continue;
        }
        let files = scope.scan(folder, name, &source.value);
        match files.and_then(|files| edits.files(table, &files)) {
            Ok(true) => packages.push(PinnedPackage::new(name, Change::Changed)),
            Ok(false) => {}
            Err(reason) => stop(File::Lock, source.line, reason),
        }
    }
    let known: BTreeSet<_> = lock
        .pins
        .iter()
        .filter_map(|pin| pin.name.as_ref())
        .collect();
    let owner = |pin: &parse::Pin| Some((pin.source.as_ref()?.value.clone(), pin.name.clone()?));
    let mut owners: BTreeMap<_, _> = lock.pins.iter().filter_map(owner).collect();
    let mut unpinned = Vec::new();
    let listed: BTreeMap<_, _> = config.profiles.values().flatten().collect();
    for (name, line) in listed {
        if known.contains(name) || !scope.has(name) {
            continue;
        }
        let source: RelativePath = format!("skills/{}", name.link_name()).parse()?;
        // In both cases the check says that this skill has no pin. A second pin
        // for one folder is most likely a mistake in the name.
        if let Some(owner) = owners.get(&source) {
            let hint = format!("; its folder is pinned as {owner}");
            unpinned.push((format!("{name} "), hint));
            continue;
        }
        if is_missing(&folder.join(source.as_str())) {
            continue;
        }
        let files = scope.scan(folder, name, &source);
        let added = files.and_then(|files| edits.package(list, name, &source, &files));
        owners.insert(source, name.clone());
        match added {
            Ok(()) => packages.push(PinnedPackage::new(name, Change::Added)),
            Err(reason) => stop(File::Config, *line, reason),
        }
    }
    if is_stopped {
        return stopped(problems);
    }

    let (new, lines) = edits.apply();
    let (desired, is_worse) = recheck(folder, config, (&new, &lines), &unpinned, &mut problems);
    if is_worse {
        return stopped(problems);
    }
    if packages.is_empty() && is_new && scope.needs_lock {
        read(File::Lock, &path, &mut problems);
        return stopped(problems);
    }
    Ok(Draft {
        pinned: Pinned {
            packages,
            checked: Checked::new(location, problems, desired),
        },
        text: Some(((!is_new).then_some(old), new)),
    })
}

/// What the check says with the new files. Also whether that is a problem of the lock
/// file itself. `new` is its text, with for each line the number that it had before.
fn recheck(
    folder: &Path,
    config: parse::Config,
    (new, lines): (&str, &[u32]),
    unpinned: &[(String, String)],
    problems: &mut Vec<Problem>,
) -> (Option<Desired>, bool) {
    let before = problems.len();
    let desired = match check_size(new.as_bytes()) {
        Ok(()) => check(folder, Some(config), Some(new), problems),
        Err((code, reason)) => {
            let message = format!("with the new files, this file {reason}");
            problems.push(Problem::new(File::Lock, None, code, message));
            None
        }
    };
    let mut is_worse = false;
    for problem in &mut problems[before..] {
        is_worse |= problem.file == File::Lock;
        for (name, hint) in unpinned {
            if problem.code == ErrorCode::MissingPin && problem.message.starts_with(name) {
                problem.message += hint;
            }
        }
        if let (File::Lock, Some(line)) = (problem.file, &mut problem.line) {
            *line = lines.get(*line as usize - 1).copied().unwrap_or(*line);
        }
    }
    (desired, is_worse)
}

pub(super) fn is_missing(path: &Path) -> bool {
    let found = std::fs::symlink_metadata(path);
    found.is_err_and(|e| unreadable(&e).0 == ErrorCode::MissingFile)
}

/// `old` is what the file held when it was read, or nothing if it is new.
pub(crate) fn write(
    location: &Location,
    path: &Path,
    old: Option<&str>,
    new: &str,
) -> Result<(), Error> {
    let failed = |e| Error::new(ErrorCode::Internal, format!("{}: {e}", path.display()));
    let (real, like, flags) = if old.is_some() {
        // Renaming would replace a symbolic link instead of its file.
        let real = std::fs::canonicalize(path).map_err(failed)?;
        (real.clone(), real, RenameFlags::empty())
    } else {
        let config = Path::new(&location.path).to_owned();
        (path.to_owned(), config, RenameFlags::NOREPLACE)
    };
    let mode = match fs::stat(&like) {
        // The configuration itself is not there yet.
        Err(Errno::NOENT) if old.is_none() => dir::PRIVATE_FILE,
        found => Mode::from_raw_mode(found.map_err(|e| failed(e.into()))?.st_mode),
    };
    // Another run may have written the same already.
    let holds = |text| read_text(&real).is_ok_and(|now| now == text);
    let busy = || {
        let message = format!("{} was changed in the meantime; try again", path.display());
        Error::new(ErrorCode::Busy, message)
    };
    // Only a change between this check and the rename right after it is lost. A
    // new file needs no check: its rename refuses to replace anything.
    let written = publish(&real, new, mode, flags, || {
        let is_right = old.is_none_or(|old| holds(old) || holds(new));
        is_right.then_some(()).ok_or_else(busy)
    });
    match written {
        Err(e) if e.code == ErrorCode::AlreadyExists => holds(new).then_some(()).ok_or_else(busy),
        written => written,
    }
}

/// Every file of a skill, sorted by path. Messages name paths relative to the
/// lock file.
fn scan(folder: &Path, source: &RelativePath) -> Result<Vec<PackageFile>, Reason> {
    look(folder, source, true)?;
    let root = dir::open_path(folder)
        .and_then(|folder| dir::descend(folder, source.as_str().split('/')))
        .map_err(|e| named(source, unreadable(&e.into())))?;
    Ok(files_in(&root, source.as_str())?.0)
}

/// The same for the open folder of a skill that can be anywhere. Messages call it
/// `source`. It follows no link in there. Also gives the path of a folder without files,
/// which no package can have.
pub(crate) fn files_in(root: &OwnedFd, source: &str) -> Result<ScannedFiles, Reason> {
    let mut scan = Scan {
        source,
        left: MAX_PACKAGE_BYTES,
        files: Vec::new(),
        empty: None,
    };
    scan.folder(root, "")?;
    let mut files = scan.files;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    if !files.iter().any(|file| file.path.as_str() == SKILL_FILE) {
        let reason = format!("has no {SKILL_FILE}");
        return Err(named(source, (ErrorCode::MissingFile, reason)));
    }
    if let Some((index, first)) = path_clashes(files.iter().map(|file| &file.path)).first() {
        let (path, first) = (&files[*index].path, &files[*first].path);
        let reason = format!("has {path} and {first}, which some file systems cannot tell apart");
        return Err(named(source, (ErrorCode::NameConflict, reason)));
    }
    Ok((files, scan.empty))
}

type ScannedFiles = (Vec<PackageFile>, Option<String>);

fn named(path: impl std::fmt::Display, (code, reason): Reason) -> Reason {
    (code, format!("{path} {reason}"))
}

struct Scan<'a> {
    source: &'a str,
    /// How many bytes the other files may have.
    left: u64,
    files: Vec<PackageFile>,
    /// One of the folders without a file in them.
    empty: Option<String>,
}

impl Scan<'_> {
    /// `prefix` is empty or ends with a slash.
    fn folder(&mut self, dir: &OwnedFd, prefix: &str) -> Result<(), Reason> {
        let here = format!("{}/{prefix}", self.source);
        let here = here.trim_end_matches('/');
        let names = dir::names(dir);
        let mut names = names.map_err(|e| named(here, unreadable(&e.into())))?;
        names.sort();
        for name in names {
            let path = format!("{prefix}{}", name.to_string_lossy());
            let shown = format!("{}/{path}", self.source);
            let refuse = |code, reason: &str| Err(named(&shown, (code, reason.to_owned())));
            let failed = |e: Errno| named(&shown, unreadable(&e.into()));
            let stat = fs::statat(dir, &*name, AtFlags::SYMLINK_NOFOLLOW).map_err(failed)?;
            let kind = FileType::from_raw_mode(stat.st_mode);
            let is_file = match kind {
                FileType::Symlink => return refuse(ErrorCode::UnsafePath, "is a symbolic link"),
                // In a linked checkout it is a file, with a private path in it.
                _ if name.to_bytes() == b".git" => {
                    let reason = "belongs to Git and not to a skill";
                    return refuse(ErrorCode::InvalidValue, reason);
                }
                FileType::Directory => false,
                FileType::RegularFile if name.to_bytes() == b".DS_Store" => continue,
                FileType::RegularFile => true,
                _ => return refuse(ErrorCode::InvalidValue, "is not a regular file"),
            };
            // This also bounds how deep it goes.
            let Ok(relative) = path.parse::<RelativePath>() else {
                let reason = "cannot be pinned: a path has at most 255 letters, digits, '.', '_', \
                              '-' and '/'";
                return refuse(ErrorCode::UnsafePath, reason);
            };
            if is_file {
                let file = dir::open(dir, &*name, OFlags::NONBLOCK).map_err(failed)?;
                let file = self.file(relative, file).map_err(|r| named(&shown, r))?;
                self.files.push(file);
            } else {
                let folder = dir::open(dir, &*name, OFlags::DIRECTORY).map_err(failed)?;
                let before = self.files.len();
                self.folder(&folder, &format!("{path}/"))?;
                if self.files.len() == before {
                    self.empty.get_or_insert(path);
                }
            }
        }
        Ok(())
    }

    fn file(&mut self, path: RelativePath, file: OwnedFd) -> Result<PackageFile, Reason> {
        let max = max_entries("files");
        if self.files.len() == max {
            let reason = format!("is one file too many: a skill has at most {max}");
            return Err((ErrorCode::InvalidValue, reason));
        }
        let mode = fs::fstat(&file).map_err(|e| unreadable(&e.into()))?.st_mode;
        // The extra byte shows that there is more than fits.
        let mut input = BufReader::new(OpenFile::from(file).take(self.left + 1));
        let (mut hash, mut size) = (Sha256::new(), 0);
        loop {
            let part = input.fill_buf().map_err(|e| unreadable(&e))?;
            let length = part.len();
            if length == 0 {
                break;
            }
            hash.update(part);
            size += length as u64;
            input.consume(length);
        }
        let Some(left) = self.left.checked_sub(size) else {
            let reason = format!("does not fit: a skill has at most {MAX_PACKAGE_BYTES} bytes");
            return Err((ErrorCode::PackageTooLarge, reason));
        };
        self.left = left;
        Ok(PackageFile {
            path,
            sha256: Digest::finish(hash),
            size,
            executable: Mode::from_raw_mode(mode).contains(Mode::XUSR),
        })
    }
}

pub(super) type Value<'i> = Spanned<DeValue<'i>>;
/// A list with its key, if it is there.
type List<'a, 'i> = Option<(&'a Spanned<toml::de::DeString<'i>>, &'a Value<'i>)>;

fn elements<'a, 'i>(list: List<'a, 'i>) -> impl Iterator<Item = &'a Value<'i>> {
    let list = list.and_then(|(_, value)| value.get_ref().as_array());
    list.into_iter().flat_map(|list| list.iter())
}

/// Where the last value in it ends. A table itself only spans its header.
pub(super) fn end_of(value: &Value<'_>) -> usize {
    let inner = match value.get_ref() {
        DeValue::Array(list) => list.iter().map(end_of).max(),
        DeValue::Table(table) => table.values().map(end_of).max(),
        _ => None,
    };
    value.span().end.max(inner.unwrap_or(0))
}

/// Pieces of a text to be replaced.
pub(super) struct Edits<'t> {
    pub text: &'t str,
    pub list: Vec<(Range<usize>, String)>,
}

impl<'t> Edits<'t> {
    pub fn new(text: &'t str) -> Self {
        let list = Vec::new();
        Self { text, list }
    }

    /// Whether anything had to change.
    fn files(&mut self, package: &Value<'_>, files: &[PackageFile]) -> Result<bool, Reason> {
        let before = self.list.len();
        let mut missing: BTreeMap<_, _> = files.iter().map(|f| (f.path.as_str(), f)).collect();
        let list = package.get_ref().as_table();
        let list = list.and_then(|table| table.get_key_value("files"));
        for entry in elements(list) {
            let Some(table) = entry.get_ref().as_table() else {
                continue;
            };
            let path = table.get("path").and_then(|path| path.get_ref().as_str());
            match path.and_then(|path| missing.remove(path)) {
                Some(file) => self.values(table, file),
                None => {
                    self.need_blocks(entry)?;
                    self.remove(entry);
                }
            }
        }
        if !missing.is_empty() {
            self.need_blocks(package)?;
            let blocks = missing.into_values().map(file_block).collect();
            self.append(list, self.line_end(end_of(package)), blocks)?;
        }
        Ok(self.list.len() > before)
    }

    fn values(&mut self, table: &DeTable<'_>, file: &PackageFile) {
        let hex = file.sha256.hex();
        let mut set = |name, is_right: &dyn Fn(&DeValue<'_>) -> bool, text: String| {
            // The check reports a missing field.
            if let Some(value) = table.get(name).filter(|value| !is_right(value.get_ref())) {
                self.list.push((value.span(), text));
            }
        };
        set("sha256", &|v| v.as_str() == Some(hex), format!("{hex:?}"));
        let (size, executable) = (file.size, file.executable);
        set("size", &|v| number(v) == Ok(size), size.to_string());
        let is_right = |v: &DeValue<'_>| flag(v) == Ok(executable);
        set("executable", &is_right, executable.to_string());
    }

    fn package(
        &mut self,
        list: List<'_, '_>,
        name: &PackageName,
        source: &RelativePath,
        files: &[PackageFile],
    ) -> Result<(), Reason> {
        let files: String = files.iter().map(file_block).collect();
        let block = format!(
            "\n[[package]]\nname = \"{name}\"\nkind = \"skill\"\nversion = \"1\"\n\
             license = \"unknown\"\nsource = \"{source}\"\n{files}"
        );
        self.append(list, self.text.len(), block)
    }

    /// Adds `[[…]]` blocks to a list, which may be missing or empty.
    fn append(&mut self, list: List<'_, '_>, at: usize, blocks: String) -> Result<(), Reason> {
        elements(list).try_for_each(|element| self.need_blocks(element))?;
        if let Some((key, value)) = list.filter(|list| elements(Some(*list)).next().is_none()) {
            // `files = []` cannot stay. A comment behind it can.
            let (start, end) = (key.span().start, value.span().end);
            if self.text[start..end].contains('#') {
                return Err(no_blocks());
            }
            let line_end = self.line_end(end);
            let is_all = self.text[end..line_end].trim().is_empty();
            let range = start..if is_all { line_end } else { end };
            if !self.list.iter().any(|(other, _)| *other == range) {
                self.list.push((range, String::new()));
            }
        }
        self.list.push((at..at, blocks));
        Ok(())
    }

    /// Only a list of blocks can get another one or lose one.
    fn need_blocks(&self, element: &Value<'_>) -> Result<(), Reason> {
        if self.text[element.span().start..].starts_with("[[") {
            return Ok(());
        }
        Err(no_blocks())
    }

    /// Takes out a whole block and one empty line before it. A comment above it
    /// stays, because it can be about more than this block.
    fn remove(&mut self, block: &Value<'_>) {
        let before = &self.text[..block.span().start];
        let before = &before[..before.rfind('\n').map_or(0, |at| at + 1)];
        let shorter = before.strip_suffix('\n').unwrap_or(before);
        let shorter = shorter.strip_suffix('\r').unwrap_or(shorter);
        let start = if shorter.ends_with('\n') {
            shorter.len()
        } else {
            before.len()
        };
        let range = start..self.line_end(end_of(block));
        self.list.push((range, String::new()));
    }

    pub fn line_end(&self, at: usize) -> usize {
        let rest = self.text[at..].find('\n');
        rest.map_or(self.text.len(), |length| at + length + 1)
    }

    /// The new text, and for each of its lines the old line it comes from.
    pub fn apply(mut self) -> (String, Vec<u32>) {
        self.list.sort_by_key(|(range, _)| (range.start, range.end));
        let end = self.text.len();
        let is_windows = self.text.contains("\r\n");
        self.list.push((end..end, String::new()));
        let (mut new, mut lines) = (String::new(), vec![1]);
        let (mut at, mut line) = (0, 1);
        for (range, mut piece) in self.list {
            for _ in self.text[at..range.start].matches('\n') {
                line += 1;
                lines.push(line);
            }
            new += &self.text[at..range.start];
            if piece.starts_with('\n') && !new.ends_with('\n') {
                piece.insert(0, '\n');
            }
            if is_windows {
                piece = piece.replace('\n', "\r\n");
            }
            lines.extend(piece.matches('\n').map(|_| line));
            new += &piece;
            line += self.text[range.clone()].matches('\n').count() as u32;
            if let Some(last) = lines.last_mut() {
                *last = line;
            }
            at = range.end;
        }
        (new, lines)
    }
}

fn no_blocks() -> Reason {
    let reason = "cannot be pinned: write [[package]] and [[package.files]] instead of a list \
                  between brackets";
    (ErrorCode::InvalidValue, reason.to_owned())
}

fn file_block(file: &PackageFile) -> String {
    let (path, hex, size, executable) = (&file.path, file.sha256.hex(), file.size, file.executable);
    format!(
        "\n[[package.files]]\npath = \"{path}\"\nsha256 = \"{hex}\"\nsize = {size}\n\
         executable = {executable}\n"
    )
}
