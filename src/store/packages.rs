//! File contents by digest, and the package folders that are built from them.
//! What is already stored is checked before it is used and never trusted
//! because of its name.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Take, Write};
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{self, AtFlags, CWD, FileType, Mode, OFlags, RenameFlags};
use rustix::io::{Errno, retry_on_intr};
use sha2::{Digest as _, Sha256};

use super::{Lock, Store, dir, failed, io_failed, is_file, not_durable};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::model::{
    Digest, LinkName, MAX_PACKAGE_BYTES, Package, PackageFile, RelativePath, RunId, path_clashes,
    tree_digest,
};

const READ_ONLY: Mode = Mode::from_bits_retain(0o444);
const EXECUTABLE: Mode = Mode::from_bits_retain(0o555);
const FOLDER: Mode = Mode::from_bits_retain(0o555);
/// How a release looks between publishing it and making its folder read-only.
const UNFINISHED: Mode = Mode::RWXU;

/// The most differences that one comparison reports.
const MAX_DIFFERENCES: usize = 20;

/// One thing in a release that is not as Fleet built it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    /// Relative to the release, `.` for the release itself. It can hold any
    /// character: another program may have chosen the name.
    pub path: String,
    pub kind: DifferenceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DifferenceKind {
    Missing,
    Extra,
    /// For example a symbolic link instead of a file.
    Type,
    Permissions,
    Contents,
}

impl fmt::Display for Difference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            DifferenceKind::Missing => "is missing",
            DifferenceKind::Extra => "does not belong there",
            DifferenceKind::Type => "is a link or another type of file",
            DifferenceKind::Permissions => "has other permissions",
            DifferenceKind::Contents => "has other contents",
        };
        write!(f, "{} {what}", self.path)
    }
}

impl Store {
    /// Stores contents under their digest. `input` is read to its end, but not
    /// further than one byte past `size`, and stored only if both match. A
    /// damaged object is replaced by these verified contents.
    pub fn store_object(&self, digest: &Digest, size: u64, input: impl Read) -> Result<(), Error> {
        if size > MAX_PACKAGE_BYTES {
            return Err(too_large());
        }
        let what = format!("the object {digest}");
        let mut input = Checked::new(input, digest, size, ErrorCode::ContentMismatch);
        let (folder, name) = digest.hex().split_at(2);
        let dir = self
            .make_dirs(&["objects", folder])
            .map_err(|e| failed(&what, e))?;
        let durable = match self.check_object(digest) {
            Ok(()) => io::copy(&mut input, &mut io::sink())
                // The process that stored it may have died before this.
                .map(|_| dir::sync(&dir).is_ok()),
            Err(e) if is_absent(&e) => {
                let flags = RenameFlags::empty();
                dir::publish(&dir, name, input, dir::PRIVATE_FILE, flags, || Ok(()))
            }
            Err(e) => return Err(e),
        };
        if durable.map_err(|e| io_failed(&what, e))? {
            return Ok(());
        }
        Err(not_durable(&what))
    }

    /// Copies an object to `out` and gives its size.
    ///
    /// The contents are verified while they are copied, so `out` receives bytes
    /// that may be damaged. They mean nothing until this returns `Ok`: write to
    /// something that nobody uses yet and discard it after an error.
    pub fn read_object(&self, digest: &Digest, out: &mut impl Write) -> Result<u64, Error> {
        io::copy(&mut self.open_object(digest)?, out)
            .map_err(|e| io_failed(&format!("the object {digest}"), e))
    }

    /// Which of these objects have to be stored, because they are missing or
    /// damaged. Reads all of them completely.
    pub fn missing_objects(&self, digests: &[Digest]) -> Result<Vec<Digest>, Error> {
        let mut missing = Vec::new();
        for digest in digests {
            match self.check_object(digest) {
                Ok(()) => {}
                Err(e) if is_absent(&e) => missing.push(digest.clone()),
                Err(e) => return Err(e),
            }
        }
        Ok(missing)
    }

    /// Which contents have to be stored before this package can be built. None if
    /// it is there already, also if somebody edited it: building it says that.
    pub(crate) fn missing_for(&self, package: &Package) -> Result<Vec<Digest>, Error> {
        match self.verify_release(&package.tree, &package.files) {
            Err(e) if e.code == ErrorCode::MissingRelease => {
                let objects = package.files.iter().map(|file| file.sha256.clone());
                self.missing_objects(&objects.collect::<Vec<_>>())
            }
            _ => Ok(Vec::new()),
        }
    }

    /// Stores every pinned file of a package that lies below the folder of the
    /// lock file. A symbolic link at or below the source is refused. So is a
    /// file that changes while it is read, unless what was read is exactly what
    /// was pinned.
    pub fn import_package(&self, lock_folder: &Path, package: &Package) -> Result<(), Error> {
        check(&package.tree, &package.files)?;
        let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
        let source = retry_on_intr(|| fs::openat(CWD, lock_folder, flags, Mode::empty()))
            .and_then(|folder| dir::descend(folder, package.source.as_str().split('/')))
            .map_err(|e| source_failed(&package.source, e))?;
        for file in &package.files {
            let input = open_source(&source, &file.path)?;
            self.store_object(&file.sha256, file.size, input)
                .map_err(|e| Error::new(e.code, format!("{}: {e}", file.path)))?;
        }
        Ok(())
    }

    /// Makes sure that `releases/<tree>` holds exactly these files, building it
    /// from objects if it is not there. An existing release is never changed:
    /// if it is not intact this fails with `ModifiedRelease`.
    ///
    /// This needs [`STORE_LOCK`](super::STORE_LOCK): two builders in one staging
    /// folder could publish half a release. After an error, work in progress
    /// stays there. See [`Store::remove_staging`].
    pub fn build_release(
        &self,
        lock: &Lock,
        run: &RunId,
        tree: &Digest,
        files: &[PackageFile],
    ) -> Result<(), Error> {
        self.require(lock)?;
        check(tree, files)?;
        let failed = |e| failed(&format!("the release {tree}"), e);
        let name = tree.hex();
        let releases = self.make_dirs(&["releases"]).map_err(failed)?;
        match fs::statat(&releases, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => {}
            Err(Errno::NOENT) => {
                let staging = self.make_dirs(&["staging", run.as_str()]).map_err(failed)?;
                self.stage(&staging, tree, files)?;
                dir::settle(&releases).map_err(failed)?;
                crash::point("before publishing a release");
                fs::renameat_with(&staging, name, &releases, name, RenameFlags::NOREPLACE)
                    .map_err(failed)?;
                crash::point("after publishing a release");
            }
            Err(e) => return Err(failed(e)),
        }
        self.finish(&releases, name).map_err(failed)?;
        self.verify_release(tree, files)
    }

    /// The steps after publishing. They are repeated for a release that was
    /// already there, because its builder may have been killed before them.
    fn finish(&self, releases: &OwnedFd, name: &str) -> Result<(), Errno> {
        let release = dir::open(releases, name, OFlags::DIRECTORY)?;
        // The system refuses to move a folder that is read-only, so this can
        // only happen here. Any other mode was not left by Fleet and is reported.
        if permissions(&fs::fstat(&release)?) == UNFINISHED {
            crash::point("before making a release read-only");
            fs::fchmod(&release, FOLDER)?;
            crash::point("after making a release read-only");
        }
        dir::sync(&release)?;
        dir::sync(releases)?;
        crash::point("after flushing a release");
        Ok(())
    }

    /// Builds a complete, flushed release in the staging folder. The files are
    /// copies: with a hard link, an edit in the release would change the object.
    fn stage(&self, staging: &OwnedFd, tree: &Digest, files: &[PackageFile]) -> Result<(), Error> {
        let failed = |e| failed(&format!("the release {tree} in staging"), e);
        // A killed attempt of this run may have left a part.
        dir::remove_all(staging, tree.hex()).map_err(failed)?;
        let root = dir::make_dir(staging, tree.hex()).map_err(failed)?;
        for file in files {
            let (folders, name) = split(&file.path);
            let mut dir = dir::descend(&root, []).map_err(failed)?;
            for folder in folders {
                dir = dir::make_dir(&dir, folder).map_err(failed)?;
            }
            let object = self.open_object(&file.sha256)?;
            let out = dir::make_private(&dir, name).map_err(failed)?;
            fs::fchmod(&out, file_mode(file)).map_err(failed)?;
            dir::fill(&out, object).map_err(|e| io_failed(file.path.as_str(), e))?;
            if fs::fstat(&out).map_err(failed)?.st_size as u64 != file.size {
                let message = format!(
                    "{} is pinned with another size than its contents",
                    file.path
                );
                return Err(Error::new(ErrorCode::ContentMismatch, message));
            }
        }
        for folder in folders(files) {
            dir::descend(&root, folder.split('/'))
                .and_then(|dir| {
                    fs::fchmod(&dir, FOLDER)?;
                    dir::sync(&dir)
                })
                .map_err(failed)?;
        }
        dir::sync(&root).map_err(failed)?;
        crash::point("after staging a release");
        Ok(())
    }

    /// Fails with `ModifiedRelease` and names what changed, unless
    /// [`Store::compare_release`] finds no difference.
    pub fn verify_release(&self, tree: &Digest, files: &[PackageFile]) -> Result<(), Error> {
        intact(tree, &self.compare_release(tree, files)?)
    }

    /// Whether `name` in this folder leads to the release that all functions here
    /// use, and not to another one or to where the state folder was before. For
    /// instructions that is the file in the release.
    pub fn is_reached(
        &self,
        tree: &Digest,
        folder: &OwnedFd,
        name: &LinkName,
    ) -> Result<bool, Error> {
        let failed = |e| failed(&format!("the release {tree}"), e);
        let Some(release) = self.find(&["releases", tree.hex()]).map_err(failed)? else {
            return Ok(false);
        };
        let file = name.is_instructions().then_some(name.as_str());
        let release = match file {
            None => fs::fstat(&release),
            Some(file) => match fs::statat(&release, file, AtFlags::SYMLINK_NOFOLLOW) {
                Err(Errno::NOENT) => return Ok(false),
                stat => stat,
            },
        };
        let release = release.map_err(failed)?;
        match fs::statat(folder, name.as_str(), AtFlags::empty()) {
            Ok(there) => Ok((there.st_dev, there.st_ino) == (release.st_dev, release.st_ino)),
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Ok(false),
            Err(e) => Err(failed(e)),
        }
    }

    /// Whether [`Store::build_release`] could use what is there now: nothing, an
    /// intact release, or one that only misses the last step of its builder.
    pub fn check_buildable(&self, tree: &Digest, files: &[PackageFile]) -> Result<(), Error> {
        let mut differences = match self.compare_release(tree, files) {
            Err(e) if e.code == ErrorCode::MissingRelease => return Ok(()),
            differences => differences?,
        };
        let release = self.find(&["releases", tree.hex()]);
        let stat = release.and_then(|release| release.map(fs::fstat).transpose());
        let stat = stat.map_err(|e| failed(&format!("the release {tree}"), e))?;
        if stat.is_some_and(|stat| permissions(&stat) == UNFINISHED) {
            differences.retain(|difference| difference.path != ".");
        }
        intact(tree, &differences)
    }

    /// Reads a whole release and gives the first differences. Empty means that
    /// it holds exactly these files, with their contents and permissions.
    pub fn compare_release(
        &self,
        tree: &Digest,
        files: &[PackageFile],
    ) -> Result<Vec<Difference>, Error> {
        check(tree, files)?;
        let what = format!("the release {tree}");
        let Some(release) = self
            .find(&["releases", tree.hex()])
            .map_err(|e| failed(&what, e))?
        else {
            let message = format!("{what} does not exist");
            return Err(Error::new(ErrorCode::MissingRelease, message));
        };
        Comparison::of(&release, files, false).map_err(|e| io_failed(&what, e))
    }

    /// Removes the work in progress of one run. Links in it are removed, not
    /// followed. Needs the same lock as [`Store::build_release`].
    pub fn remove_staging(&self, lock: &Lock, run: &RunId) -> Result<(), Error> {
        self.require(lock)?;
        let removed = match self.find(&["staging"]) {
            Ok(Some(staging)) => dir::remove_all(staging, run.as_str()),
            other => other.map(drop),
        };
        removed.map_err(|e| failed(&format!("the staging folder of run {run}"), e))
    }

    fn check_object(&self, digest: &Digest) -> Result<(), Error> {
        self.read_object(digest, &mut io::sink()).map(drop)
    }

    fn open_object(&self, digest: &Digest) -> Result<Checked<File>, Error> {
        let failed = |e| failed(&format!("the object {digest}"), e);
        let missing = || {
            let message = format!("the object {digest} is not stored here");
            Error::new(ErrorCode::MissingObject, message)
        };
        let (folder, name) = digest.hex().split_at(2);
        let dir = self
            .find(&["objects", folder])
            .map_err(failed)?
            .ok_or_else(missing)?;
        let file = match dir::open(dir, name, OFlags::NONBLOCK) {
            Err(Errno::NOENT) => return Err(missing()),
            // A symbolic link.
            Err(Errno::LOOP) => return Err(damaged(digest)),
            file => file.map_err(failed)?,
        };
        let stat = fs::fstat(&file).map_err(failed)?;
        let size = stat.st_size as u64;
        if !is_file(&stat) || size > MAX_PACKAGE_BYTES {
            return Err(damaged(digest));
        }
        let code = ErrorCode::DamagedObject;
        Ok(Checked::new(File::from(file), digest, size, code))
    }
}

/// Passes bytes on and only reports the end if they were the expected ones.
/// Copying from it therefore fails, however it is copied, if they were not.
struct Checked<R> {
    input: Take<R>,
    hash: Sha256,
    digest: Digest,
    /// What the error means to the caller.
    code: ErrorCode,
}

impl<R: Read> Checked<R> {
    /// `size` is at most `MAX_PACKAGE_BYTES`.
    fn new(input: R, digest: &Digest, size: u64, code: ErrorCode) -> Self {
        Self {
            // The extra byte shows that there is more than expected.
            input: input.take(size + 1),
            hash: Sha256::new(),
            digest: digest.clone(),
            code,
        }
    }
}

impl<R: Read> Read for Checked<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.input.read(buffer)?;
        self.hash.update(&buffer[..read]);
        // Exactly the extra byte is left if the size is right.
        let matches =
            || self.input.limit() == 1 && Digest::finish(self.hash.clone()) == self.digest;
        if read == 0 && !buffer.is_empty() && !matches() {
            let error = match self.code {
                ErrorCode::DamagedObject => damaged(&self.digest),
                code => Error::new(
                    code,
                    format!("the contents are not those of {}", self.digest),
                ),
            };
            return Err(io::Error::new(io::ErrorKind::InvalidData, error));
        }
        Ok(read)
    }
}

/// Copies the files of a skill to a new folder that only the user can read. Each of them
/// has to hold exactly what it did when it was listed, and no link is followed. Who puts
/// the folder in its place makes it durable.
pub(crate) fn copy_files(from: &OwnedFd, files: &[PackageFile], to: &OwnedFd) -> Result<(), Error> {
    for file in files {
        let input = open_source(from, &file.path)?;
        let code = ErrorCode::ContentMismatch;
        let mut input = Checked::new(input, &file.sha256, file.size, code);
        let (folders, name) = split(&file.path);
        let copy = || -> io::Result<()> {
            let mut folder = dir::descend(to, [])?;
            for name in folders {
                folder = dir::make_dir(&folder, name)?;
            }
            let mut copy = File::from(dir::make_private(&folder, name)?);
            io::copy(&mut input, &mut copy)?;
            if file.executable {
                fs::fchmod(&copy, Mode::RWXU)?;
            }
            dir::hand_over(&copy)?;
            Ok(dir::hand_over(&folder)?)
        };
        copy().map_err(|e| io_failed(file.path.as_str(), e))?;
        crash::point("after copying a file");
    }
    Ok(())
}

/// Opens a file below the folder of a skill.
fn open_source(source: &OwnedFd, path: &RelativePath) -> Result<File, Error> {
    let (folders, name) = split(path);
    // Without NONBLOCK, opening a named pipe would wait forever.
    let file = dir::descend(source, folders)
        .and_then(|dir| dir::open(dir, name, OFlags::NONBLOCK))
        .map_err(|e| source_failed(path, e))?;
    let stat = fs::fstat(&file).map_err(|e| source_failed(path, e))?;
    if !is_file(&stat) {
        let message = format!("{path} is not a regular file");
        return Err(Error::new(ErrorCode::InvalidValue, message));
    }
    Ok(file.into())
}

/// Whether something that Fleet did not make holds exactly the files of this package:
/// the same paths and bytes, and what is executable. It is the folder with this name in
/// `dir`, or the file if the name is that of instructions, and only with `follows` what a
/// link with this name leads to. An error says what differs. Gives its device and inode.
pub(crate) fn compare_theirs(
    dir: &OwnedFd,
    name: &LinkName,
    package: &Package,
    follows: bool,
) -> Result<(u64, u64), Error> {
    let unreadable = |e: io::Error| {
        let message = format!("it cannot be compared: {}", io_failed(name.as_str(), e));
        Error::new(ErrorCode::Unreadable, message)
    };
    // Without NONBLOCK, opening a named pipe would wait forever.
    let mut flags = OFlags::CLOEXEC | OFlags::NONBLOCK;
    flags.set(OFlags::NOFOLLOW, !follows);
    flags.set(OFlags::DIRECTORY, !name.is_instructions());
    let item = retry_on_intr(|| fs::openat(dir, name.as_str(), flags, Mode::empty()));
    let item = item.map_err(|e| unreadable(e.into()))?;
    let stat = fs::fstat(&item).map_err(|e| unreadable(e.into()))?;
    let found = match (name.is_instructions(), &package.files[..]) {
        (false, files) => Comparison::of(&item, files, true),
        (true, [file]) => compare_file(&stat, file, true, || Ok(item)).map(|kind| {
            let path = name.to_string();
            kind.map(|kind| Difference { path, kind })
                .into_iter()
                .collect()
        }),
        (true, _) => Err(io::Error::other("instructions are one file")),
    };
    let found = found.map_err(unreadable)?;
    if found.is_empty() {
        return Ok((stat.st_dev as u64, stat.st_ino));
    }
    let list: Vec<String> = found.iter().map(Difference::to_string).collect();
    let message = format!("it is not the same: {}", list.join(", "));
    Err(Error::new(ErrorCode::NotManaged, message))
}

struct Comparison<'a> {
    /// Expected files that were not seen yet.
    files: BTreeMap<&'a str, &'a PackageFile>,
    folders: BTreeSet<&'a str>,
    /// Whether Fleet did not make it. Then its permissions are not those of a release,
    /// and it can have what Finder leaves everywhere.
    is_theirs: bool,
    found: Vec<Difference>,
}

impl<'a> Comparison<'a> {
    /// The first differences between this folder and one with exactly these files.
    fn of(dir: &OwnedFd, files: &'a [PackageFile], is_theirs: bool) -> io::Result<Vec<Difference>> {
        let mut comparison = Self {
            files: files.iter().map(|f| (f.path.as_str(), f)).collect(),
            folders: folders(files),
            is_theirs,
            found: Vec::new(),
        };
        comparison.folder(dir, "")?;
        // Files that the comparison did not come across. It only stops early
        // when the list is full, so none of these was merely skipped.
        let Self {
            files, mut found, ..
        } = comparison;
        found.extend(files.into_keys().map(|path| Difference {
            path: path.to_owned(),
            kind: DifferenceKind::Missing,
        }));
        found.truncate(MAX_DIFFERENCES);
        Ok(found)
    }

    /// Compares one folder that belongs in the release. It does not enter a
    /// folder that does not, so the work is bounded by what was pinned.
    fn folder(&mut self, dir: &OwnedFd, path: &str) -> io::Result<()> {
        if !self.is_theirs && permissions(&fs::fstat(dir)?) != FOLDER {
            let path = if path.is_empty() { "." } else { path };
            self.differs(path, DifferenceKind::Permissions);
        }
        let mut names = dir::names(dir)?;
        names.sort();
        for name in names {
            if self.found.len() >= MAX_DIFFERENCES {
                break;
            }
            // Expected names are ASCII, so a replaced character never matches.
            let text = name.to_string_lossy();
            let path = if path.is_empty() {
                text.into_owned()
            } else {
                format!("{path}/{text}")
            };
            let stat = fs::statat(dir, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW)?;
            // As when a skill is pinned.
            if self.is_theirs && name.to_bytes() == b".DS_Store" && is_file(&stat) {
                continue;
            }
            let kind = if let Some(file) = self.files.remove(path.as_str()) {
                let open = || dir::open(dir, name.as_c_str(), OFlags::NONBLOCK);
                compare_file(&stat, file, self.is_theirs, open)?
            } else if !self.folders.contains(path.as_str()) {
                Some(DifferenceKind::Extra)
            } else if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
                Some(DifferenceKind::Type)
            } else {
                self.folder(&dir::open(dir, name.as_c_str(), OFlags::DIRECTORY)?, &path)?;
                None
            };
            if let Some(kind) = kind {
                self.differs(&path, kind);
            }
        }
        Ok(())
    }

    fn differs(&mut self, path: &str, kind: DifferenceKind) {
        self.found.push(Difference {
            path: path.to_owned(),
            kind,
        });
    }
}

fn intact(tree: &Digest, differences: &[Difference]) -> Result<(), Error> {
    if differences.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = differences.iter().map(Difference::to_string).collect();
    let message = format!("the release {tree} was changed: {}", list.join(", "));
    Err(Error::new(ErrorCode::ModifiedRelease, message))
}

fn compare_file(
    stat: &fs::Stat,
    file: &PackageFile,
    is_theirs: bool,
    open: impl FnOnce() -> Result<OwnedFd, Errno>,
) -> io::Result<Option<DifferenceKind>> {
    if !is_file(stat) {
        return Ok(Some(DifferenceKind::Type));
    }
    let is_right = match is_theirs {
        true => permissions(stat).contains(Mode::XUSR) == file.executable,
        false => permissions(stat) == file_mode(file),
    };
    if !is_right {
        return Ok(Some(DifferenceKind::Permissions));
    }
    let input = File::from(open()?);
    let mut input = Checked::new(input, &file.sha256, file.size, ErrorCode::ModifiedRelease);
    match io::copy(&mut input, &mut io::sink()) {
        Ok(_) => Ok(None),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Ok(Some(DifferenceKind::Contents)),
        Err(e) => Err(e),
    }
}

/// Refuses a list of files that could not become one folder, or that does not
/// belong to this digest.
fn check(tree: &Digest, files: &[PackageFile]) -> Result<(), Error> {
    let size = files
        .iter()
        .try_fold(0u64, |sum, file| sum.checked_add(file.size));
    if size.is_none_or(|size| size > MAX_PACKAGE_BYTES) {
        return Err(too_large());
    }
    if let Some((index, _)) = path_clashes(files.iter().map(|f| &f.path)).first() {
        let message = format!("{} clashes with another file", files[*index].path);
        return Err(Error::new(ErrorCode::NameConflict, message));
    }
    if tree_digest(files)? != *tree {
        let message = format!("these are not the files of the package {tree}");
        return Err(Error::new(ErrorCode::InvalidValue, message));
    }
    Ok(())
}

/// Every folder that these files need.
fn folders(files: &[PackageFile]) -> BTreeSet<&str> {
    let paths = files.iter().map(|file| file.path.as_str());
    paths
        .flat_map(|path| path.match_indices('/').map(|(end, _)| &path[..end]))
        .collect()
}

/// Separates the folders from the name of the file.
fn split(path: &RelativePath) -> (Vec<&str>, &str) {
    let mut parts: Vec<&str> = path.as_str().split('/').collect();
    let name = parts.pop().unwrap_or_default();
    (parts, name)
}

fn file_mode(file: &PackageFile) -> Mode {
    if file.executable {
        EXECUTABLE
    } else {
        READ_ONLY
    }
}

fn permissions(stat: &fs::Stat) -> Mode {
    Mode::from_raw_mode(stat.st_mode)
}

fn is_absent(error: &Error) -> bool {
    matches!(
        error.code,
        ErrorCode::MissingObject | ErrorCode::DamagedObject
    )
}

fn damaged(digest: &Digest) -> Error {
    let message = format!("the stored object {digest} is damaged");
    Error::new(ErrorCode::DamagedObject, message)
}

fn too_large() -> Error {
    let message = format!("a package can hold at most {MAX_PACKAGE_BYTES} bytes");
    Error::new(ErrorCode::PackageTooLarge, message)
}

/// The source belongs to the user, so its problems are not those of storage.
fn source_failed(path: &RelativePath, e: Errno) -> Error {
    let (code, reason) = match e {
        Errno::NOENT => (ErrorCode::MissingFile, "does not exist".to_owned()),
        Errno::LOOP | Errno::NOTDIR => {
            let reason = "is, or passes through, a symbolic link or a file";
            (ErrorCode::UnsafePath, reason.to_owned())
        }
        _ => (ErrorCode::Internal, format!("cannot be read: {e}")),
    };
    Error::new(code, format!("{path} {reason}"))
}
