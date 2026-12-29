//! Moves everything in a worktree that no commit has to a backup, and gives the
//! worktree the versions of the commit back. `docs/worktrees.md` says what a user can
//! rely on.
//!
//! No file of the user is copied, and nothing is deleted. The manifest is complete and
//! on the disk before the first file moves. From then on every moment is a valid state:
//! each file is in the worktree or in the backup, and looking tells where.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rustix::fs::{FileType, Mode, OFlags, RenameFlags, symlinkat};
use rustix::io::Errno;

use super::backup::{self, Backup, COMMITTED, FILES, FOLDER, MANIFEST};
use super::changes::{Gathered, Piece, below, gather, path_of};
use super::look::{LIMIT, at};
use super::names::kept_as;
use super::stop::{self, nobody_works_in};
use super::tree::{Rights, Tree, failed};
use crate::contract::encode;
use crate::crash;
use crate::error::{Error, ErrorCode, quoted};
use crate::git::{self, Git, Version};
use crate::hands::outdated;
use crate::look::{Here, Progress, each};
use crate::model::{
    ABOUT, BackupRecord, CheckoutId, Committed, Digest, Form, MAX_SAVED, Manifest, Millis, Moved,
    Refused, RunId, SaveTask, SavedEntry, Staged, Task, can_be_link, clash, is_inside,
};
use crate::operate::{After, Ask, Found, Tell};
use crate::store::{Store, dir};

/// What the last look before the step found.
pub struct Held {
    seen: Gathered,
    folder: Tree,
    shared: Tree,
}

/// What saving this worktree would do. It changes nothing.
pub fn find(here: &Here<'_>, worktree: &CheckoutId, tell: &mut Ask<'_>) -> Result<Found, Error> {
    let looked = path_of(here.root, worktree).and_then(|path| look(here, &path, tell));
    // Nobody waits any more, which says nothing about the worktree.
    tell(Progress::default())?;
    Ok(match looked {
        Ok((task, _)) => Found {
            steps: vec![Task::SaveWorktree(task)],
            refused: Vec::new(),
        },
        Err(error) => Found {
            steps: Vec::new(),
            refused: vec![Refused {
                what: worktree.to_string(),
                error,
            }],
        },
    })
}

/// Looks again, directly before the step.
pub fn check(here: &Here<'_>, planned: &SaveTask, tell: &mut Tell<'_>) -> Result<Held, Error> {
    let mut tell = |progress| {
        tell(progress);
        Ok(())
    };
    let (now, held) = look(here, &planned.path, &mut tell)?;
    match now == *planned {
        true => Ok(held),
        false => Err(outdated(
            "something in this worktree changed since this was planned; plan it again",
        )),
    }
}

fn look(here: &Here<'_>, path: &str, tell: &mut Ask<'_>) -> Result<(SaveTask, Held), Error> {
    let found = nobody_works_in(here, path, stop::TO_SAVE, tell)?;
    let folder = Tree::open(Path::new(path))?;
    let git_dir = git::dirs(Path::new(path))?.shared;
    let shared = Tree::open(&git_dir)?;
    if folder.device()? != shared.device()? {
        let message = format!(
            "this worktree is on another disk than {}, where its backup would be. Fleet could \
             only copy it, and does not do that",
            quoted(&git_dir.to_string_lossy())
        );
        return Err(Error::new(ErrorCode::NotPermitted, message));
    }
    has_room(&shared, folder.device()?)?;
    let seen = gather(Path::new(path), here.home, tell)?;
    can_move(&seen, Path::new(path))?;
    // One that is staged too: Git can keep it next to the old name.
    let new = seen.pieces.iter();
    let new = new.filter(|piece| piece.change.committed.is_none());
    let git = Git::find(Arc::new(AtomicBool::new(false)))?.within(LIMIT);
    let new = new.map(|piece| &*piece.unsaved.path);
    if let Some((kept, there)) = kept_as(&git, Path::new(path), new)? {
        let message = format!(
            "Git knows {} as {}, and for this disk both are the same name. Give it the old name \
             back, also for Git if it is staged, or commit the new one",
            quoted(&there),
            quoted(&kept)
        );
        return Err(Error::new(ErrorCode::NameConflict, message));
    }
    let mut moved = Moved::default();
    for one in seen.pieces.iter().map(|piece| &piece.unsaved) {
        moved.add(&one.path, one.kind, one.disk_bytes);
    }
    let folders = seen.pieces.iter().filter(|piece| piece.unsaved.is_folder);
    let folders = folders.map(|piece| below(&folder.at(&piece.unsaved.path), tell));
    let folders = folders.collect::<Result<Vec<_>, _>>()?;
    let staged = seen.pieces.iter().filter(|piece| is_staged(piece)).count();
    let task = SaveTask {
        worktree: found.id,
        path: path.into(),
        git_dir: crate::projects::text(&git_dir)?,
        branch: seen.branch.clone(),
        head: seen.head.clone(),
        moved,
        staged: staged as u32,
        contents: Digest::of(format!("{:?}", (&seen.pieces, folders)).as_bytes()),
    };
    fits(&seen, &task)?;
    let held = Held {
        seen,
        folder,
        shared,
    };
    Ok((task, held))
}

/// The backups have to be in a folder that Fleet made, on the disk of the worktree.
fn has_room(shared: &Tree, disk: u64) -> Result<(), Error> {
    let path = shared.at(FOLDER);
    let there = shared.stat(FOLDER).map_err(|e| failed(&path, e))?;
    let shown = quoted(&path.to_string_lossy());
    match there {
        None => Ok(()),
        #[allow(clippy::unnecessary_cast)]
        Some(stat) if FileType::from_raw_mode(stat.st_mode).is_dir() => {
            if stat.st_dev as u64 == disk {
                return Ok(());
            }
            let message = format!("{shown} is on another disk than this worktree");
            Err(Error::new(ErrorCode::NotPermitted, message))
        }
        Some(_) => {
            let message = format!(
                "{shown}, where the backup would be, is a link or a file, and Fleet did not make \
                 it. Move it away first"
            );
            Err(Error::new(ErrorCode::UnsafePath, message))
        }
    }
}

/// An error if the list of the backup would be too long to read back. The versions of the
/// commit are not known yet, so this counts the most that each of them can take.
fn fits(seen: &Gathered, planned: &SaveTask) -> Result<(), Error> {
    let committed = seen.pieces.iter().map(|piece| {
        let version = piece.change.committed.as_ref()?;
        Some(Committed {
            object: version.object.clone(),
            form: form(&version.mode)?,
            bytes: u64::MAX,
            digest: planned.contents.clone(),
        })
    });
    let run = RunId::from_random([u8::MAX; 16]);
    let manifest = manifest(seen, &run, planned, Millis::MAX, committed);
    encode(&manifest).map(drop).map_err(|_| {
        let message = format!(
            "the paths of these {} changes are too long together to write them down. Is there a \
             folder that Git should ignore?",
            seen.pieces.len()
        );
        Error::new(ErrorCode::MessageTooLarge, message)
    })
}

fn manifest(
    seen: &Gathered,
    run: &RunId,
    planned: &SaveTask,
    saved_at_ms: Millis,
    committed: impl IntoIterator<Item = Option<Committed>>,
) -> Manifest {
    let entries = seen.pieces.iter().zip(committed);
    let entries = entries.map(|(piece, committed)| SavedEntry {
        path: piece.unsaved.path.clone(),
        kind: piece.unsaved.kind,
        is_folder: piece.unsaved.is_folder,
        was_staged: is_staged(piece),
        disk_bytes: piece.unsaved.disk_bytes,
        committed,
    });
    Manifest {
        about: ABOUT.into(),
        backup: run.clone(),
        saved_at_ms,
        worktree: planned.worktree.clone(),
        path: planned.path.clone(),
        branch: planned.branch.clone(),
        head: planned.head.clone(),
        entries: entries.collect(),
    }
}

fn is_staged(piece: &Piece) -> bool {
    piece.unsaved.staged != Staged::No
}

/// Refuses what would not come back as it was, or what nobody knows completely.
fn can_move(seen: &Gathered, folder: &Path) -> Result<(), Error> {
    let refuse = |code, message: String| Err(Error::new(code, message));
    let shown = |path: &str| super::changes::shown(folder, path);
    // Before anything else: what leads out of the worktree also leads out of the backup.
    let mut paths = seen.pieces.iter().map(|piece| &*piece.unsaved.path);
    if let Some(path) = paths.find(|path| !is_inside(path)) {
        let message = format!("{} is no path that Fleet writes to", quoted(path));
        return refuse(ErrorCode::UnsafePath, message);
    }
    let is_link = |piece: &&Piece| {
        let version = piece.change.committed.as_ref();
        version.is_some_and(|version| form(&version.mode) == Some(Form::Link))
    };
    let mut links = seen.pieces.iter().filter(is_link);
    if let Some(link) = links.find(|piece| !can_be_link(&piece.unsaved.path)) {
        let message = format!(
            "{} is a link in the commit, and Git takes no link with that name",
            shown(&link.unsaved.path)
        );
        return refuse(ErrorCode::UnsafePath, message);
    }
    if let Some(problem) = seen.problems.first() {
        let message = format!("not everything in it is known, so nothing moves: {problem}");
        return refuse(problem.code, message);
    }
    if let Some(first) = seen.hidden.first.first() {
        let message = format!(
            "Git does not say whether {} changed, so nobody knows what a backup needs",
            shown(first)
        );
        return refuse(ErrorCode::NotPermitted, message);
    }
    if seen.pieces.is_empty() {
        let message = "Git knows of no file in it that is in no commit, other than what can be \
                       made again, so there is nothing to save";
        return refuse(ErrorCode::InvalidValue, message.into());
    }
    if seen.pieces.len() > MAX_SAVED {
        let message = format!(
            "{} changes are too many to save at once; the most is {MAX_SAVED}. Is there a folder \
             that Git should ignore?",
            seen.pieces.len()
        );
        return refuse(ErrorCode::MessageTooLarge, message);
    }
    fits_a_backup(&seen.pieces, folder)?;
    if let Some((above, below)) = clash(seen.pieces.iter().map(|one| &*one.unsaved.path)) {
        let message = format!(
            "{} and {} cannot both be there. One of them is in the commit, and the other came in \
             its place; 'git reset' or a commit makes this clear",
            shown(above),
            shown(below)
        );
        return refuse(ErrorCode::NameConflict, message);
    }
    let committed = seen.pieces.iter();
    for piece in committed.filter(|piece| piece.change.committed.is_some()) {
        let path = &piece.unsaved.path;
        // Git can say nothing about it, because a rule ignores it.
        for above in Path::new(path).ancestors().skip(1) {
            let there = at(&folder.join(above))?;
            if there.is_some_and(|stat| !stat.is_dir()) {
                let message = format!(
                    "{} belongs in a folder, but a link or a file is there now. Fleet cannot put \
                     the version of the commit back",
                    shown(path)
                );
                return refuse(ErrorCode::NameConflict, message);
            }
        }
        if piece.stamp.is_none() && at(&folder.join(path))?.is_some() {
            let message = format!(
                "for Git {} is gone, but this disk still finds it, by a name with other capitals \
                 or accents. Give it the old name back, or commit the new one",
                shown(path)
            );
            return refuse(ErrorCode::NameConflict, message);
        }
    }
    Ok(())
}

/// A backup has one version of each file, and all of it has to go back later.
fn fits_a_backup(pieces: &[Piece], folder: &Path) -> Result<(), Error> {
    let refuse = |code, message: String| Err(Error::new(code, message));
    let shown = |path: &str| super::changes::shown(folder, path);
    let mut files = BTreeSet::new();
    for piece in pieces {
        let path = &piece.unsaved.path;
        if piece.unsaved.staged == Staged::Other {
            if piece.stamp.is_none() {
                let message = format!(
                    "{} is staged or announced, and is gone from the folder. A backup has no room \
                     for what only Git has; commit it, or bring it back with 'git \
                     checkout-index' and its path",
                    shown(path)
                );
                return refuse(ErrorCode::NotPermitted, message);
            }
            let message = format!(
                "{} is staged, and has other contents in the folder. A backup has room for one of \
                 these; commit the staged one, or take the one in the folder with 'git add'",
                shown(path)
            );
            return refuse(ErrorCode::NotPermitted, message);
        }
        if let Some(version) = &piece.change.committed
            && form(&version.mode).is_none()
        {
            let message = format!("Fleet does not know how to put {} back", shown(path));
            return refuse(ErrorCode::NotPermitted, message);
        }
        let only_name = piece.stamp.filter(|stamp| !stamp.has_other_names());
        if only_name.is_some_and(|stamp| !files.insert(stamp.file())) {
            let message = format!(
                "{} is there under two names that this disk takes for the same one",
                shown(path)
            );
            return refuse(ErrorCode::NameConflict, message);
        }
    }
    Ok(())
}

fn form(mode: &str) -> Option<Form> {
    match mode {
        "100644" => Some(Form::File),
        "100755" => Some(Form::Program),
        "120000" => Some(Form::Link),
        _ => None,
    }
}

/// Takes the step. What it gives is what Git still calls changed.
pub fn save(
    here: &Here<'_>,
    held: Held,
    run: &RunId,
    planned: &SaveTask,
    tell: &mut Tell<'_>,
) -> Result<Option<String>, Error> {
    let git = Git::find(Arc::new(AtomicBool::new(false)))?;
    let store = Store::open(here.root)?;
    let all = held.shared.make(FOLDER)?;
    let own = all.make_new(run.as_str())?;
    let save = Save {
        git: &git,
        worktree: &held.folder,
        files: own.make(FILES)?,
        committed: own.make(COMMITTED)?,
        own,
        seen: &held.seen,
    };
    let prepared = save.prepare(here, &store, run, planned, tell);
    if let Err(e) = prepared {
        // Nothing moved yet, so all that is in there came from Git.
        let _ = dir::remove_all(all.folder(), run.as_str());
        let _ = store.remove(&backup::record_path(run));
        return Err(e);
    }
    save.go(tell)
}

struct Save<'a> {
    git: &'a Git,
    worktree: &'a Tree,
    own: Tree,
    files: Tree,
    committed: Tree,
    seen: &'a Gathered,
}

impl Save<'_> {
    fn prepare(
        &self,
        here: &Here<'_>,
        store: &Store,
        run: &RunId,
        planned: &SaveTask,
        tell: &mut Tell<'_>,
    ) -> Result<(), Error> {
        let mut heard = |progress| {
            tell(progress);
            Ok(())
        };
        self.make_folders(&mut heard)?;
        let committed = self.write_committed(&mut heard)?;
        // Everything is ready to move. Is it still what was planned?
        let path = Path::new(&planned.path);
        let is_same = Tree::open(path)?.is_same(self.worktree)?
            && gather(path, here.home, &mut heard)? == *self.seen;
        if !is_same {
            return Err(outdated(
                "something in this worktree changed just now, so nothing moved",
            ));
        }
        let manifest = manifest(self.seen, run, planned, (here.clock)(), committed);
        manifest.check(run)?;
        let paths = self.seen.pieces.iter().map(|piece| &*piece.unsaved.path);
        self.files.hand_over(paths.clone())?;
        self.committed.hand_over(paths)?;
        self.write_manifest(&manifest)?;
        let record = BackupRecord {
            backup: run.clone(),
            folder: crate::projects::text(self.own.path())?,
            path: planned.path.clone(),
            saved_at_ms: manifest.saved_at_ms,
        };
        store.create(&backup::record_path(run), &encode(&record)?)
    }

    /// Before the manifest, so that after it only names have to change.
    fn make_folders(&self, tell: &mut Ask<'_>) -> Result<(), Error> {
        for piece in &self.seen.pieces {
            tell(Progress::default())?;
            let path = &piece.unsaved.path;
            for tree in [&self.files, &self.committed] {
                let made = tree.made_spot(path, Rights::Private);
                made.map_err(|e| failed(&tree.at(path), e))?;
            }
        }
        Ok(())
    }

    /// The version of the commit of each change, in the order of the changes.
    fn write_committed(&self, tell: &mut Ask<'_>) -> Result<Vec<Option<Committed>>, Error> {
        let stop = AtomicBool::new(false);
        let write = |piece: &Piece| {
            let version = piece.change.committed.as_ref();
            let written = version.map(|version| self.write_one(&piece.unsaved.path, version));
            written.transpose()
        };
        let mut items = 0;
        let all = each(&stop, &self.seen.pieces, write, |_| {
            items += 1;
            tell(Progress {
                items,
                ..Progress::default()
            })
        })?;
        all.into_iter().collect()
    }

    fn write_one(&self, path: &str, version: &Version) -> Result<Committed, Error> {
        let git = self.git.within(LIMIT);
        let wrong = |e: Errno| failed(&self.committed.at(path), e);
        let to = self.committed.spot(path).map_err(wrong)?;
        let form = form(&version.mode).ok_or_else(|| wrong(Errno::INVAL))?;
        if form == Form::Link {
            let leads_to = git.contents(self.worktree.path(), &version.object)?;
            symlinkat(&*leads_to, &to.folder, to.name).map_err(wrong)?;
        } else {
            // The rights that Git gives a file too.
            let mode = if form == Form::Program { 0o777 } else { 0o666 };
            let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY;
            let file = to.make(flags, Mode::from_raw_mode(mode)).map_err(wrong)?;
            let copy = file.try_clone().map_err(|_| wrong(Errno::MFILE))?;
            git.write(self.worktree.path(), &version.object, copy)?;
            dir::hand_over(&file).map_err(wrong)?;
        }
        let seen = backup::version(&self.committed, path).map_err(wrong)?;
        let (seen, bytes, digest) = seen.ok_or_else(|| wrong(Errno::NOENT))?;
        if seen != form {
            // A user who takes away the right to run a program from all new files.
            return Err(wrong(Errno::PERM));
        }
        Ok(Committed {
            object: version.object.clone(),
            form,
            bytes,
            digest,
        })
    }

    /// Also proves that this disk can give a file a name without replacing another one.
    fn write_manifest(&self, manifest: &Manifest) -> Result<(), Error> {
        let bytes = encode(manifest)?;
        let published = dir::publish(
            self.own.folder(),
            MANIFEST,
            &*bytes,
            dir::PRIVATE_FILE,
            RenameFlags::NOREPLACE,
            || Ok(()),
        );
        let at = self.own.at(MANIFEST);
        let is_durable = published.map_err(|e| match Errno::from_io_error(&e) {
            Some(e) => failed(&at, e),
            None => Error::new(ErrorCode::Internal, format!("{}: {e}", at.display())),
        })?;
        match is_durable {
            true => Ok(()),
            false => Err(Error::new(
                ErrorCode::NotDurable,
                "the disk does not say that the manifest is safe, so nothing moved",
            )),
        }
    }

    /// From here on nothing is undone, because half a backup is a backup too. One that
    /// cannot move does not hold up the others.
    fn go(&self, tell: &mut Tell<'_>) -> Result<Option<String>, Error> {
        let mut troubles = Vec::new();
        let mut unstage = Vec::new();
        for (at, piece) in self.seen.pieces.iter().enumerate() {
            tell(Progress {
                items: at as u64,
                at: Some(piece.unsaved.path.clone()),
                ..Progress::default()
            });
            match self.move_one(piece) {
                Ok(()) if is_staged(piece) => unstage.push(piece),
                Ok(()) => {}
                Err(e) => troubles.push(e),
            }
        }
        let paths = self.seen.pieces.iter().map(|piece| &*piece.unsaved.path);
        for tree in [&self.files, &self.committed, self.worktree] {
            troubles.extend(tree.hand_over(paths.clone()).err());
        }
        troubles.extend(self.own.sync().err());
        // The last thing, so that a backup from before this moment brings back exactly
        // what there was.
        crash::point("before changing the index");
        troubles.extend(self.unstage(&unstage).err());
        crash::point("after changing the index");
        match stop::together(troubles) {
            Some(e) => Err(e),
            None => Ok(self.still_changed()),
        }
    }

    fn move_one(&self, piece: &Piece) -> Result<(), Error> {
        let path = &*piece.unsaved.path;
        let here = |e| failed(&self.worktree.at(path), e);
        if let Some(stamp) = &piece.stamp {
            let from = self.worktree.spot(path).map_err(here)?;
            let to = self.files.spot(path);
            let to = to.map_err(|e| failed(&self.files.at(path), e))?;
            crash::point("before a change moves");
            from.move_to(&to).map_err(here)?;
            crash::point("after a change moved");
            // Then the version in the index is one that nothing else has.
            let is_other = to
                .stat()
                .is_ok_and(|now| !stamp.has_same_contents(&now.into()));
            if is_staged(piece) && is_other {
                let shown = quoted(&self.worktree.at(path).to_string_lossy());
                let message = format!(
                    "somebody wrote in {shown} at that moment. That is in the backup, and the \
                     version before it is still staged"
                );
                return self.put_back(path, piece).and(Err(outdated(&message)));
            }
        }
        self.put_back(path, piece)
    }

    /// Gives the worktree the version of the commit.
    fn put_back(&self, path: &str, piece: &Piece) -> Result<(), Error> {
        if piece.change.committed.is_none() {
            return Ok(());
        }
        let from = self.committed.spot(path);
        let from = from.map_err(|e| failed(&self.committed.at(path), e))?;
        let here = |e| match e {
            Errno::EXIST => {
                let shown = quoted(&self.worktree.at(path).to_string_lossy());
                let message = format!(
                    "a new file came at {shown} at that moment, and stays. The version of the \
                     commit is in the backup"
                );
                Error::new(ErrorCode::AlreadyExists, message)
            }
            e => failed(&self.worktree.at(path), e),
        };
        let to = self.worktree.made_spot(path, Rights::Usual).map_err(here)?;
        crash::point("before the version of the commit comes back");
        from.move_to(&to).map_err(here)?;
        crash::point("after the version of the commit came back");
        Ok(())
    }

    /// Only if nobody staged or committed something in the meantime.
    fn unstage(&self, pieces: &[&Piece]) -> Result<(), Error> {
        if pieces.is_empty() {
            return Ok(());
        }
        let folder = self.worktree.path();
        let now = self.git.within(LIMIT).changes(folder)?;
        let is_same = |piece: &&Piece| {
            let path = Path::new(&piece.unsaved.path);
            let before = &piece.change;
            match now.paths.get(path) {
                // One that Git says nothing about is as in the commit.
                None => before.staged == before.committed,
                Some(change) => change.staged == before.staged,
            }
        };
        if now.head != self.seen.head || !pieces.iter().all(is_same) {
            return Err(outdated(
                "somebody staged or committed something at that moment, so Fleet left it as it is",
            ));
        }
        let paths: Vec<_> = pieces
            .iter()
            .map(|piece| (&*piece.unsaved.path, piece.change.committed.as_ref()))
            .collect();
        let lines = self.own.unnamed_file()?;
        let git = self.git.within(LIMIT);
        git.unstage(folder, now.head.as_deref(), &paths, lines)
    }

    /// Everything moved. But Git can compare a file with something else than what it
    /// keeps, for example with other line endings.
    fn still_changed(&self) -> Option<String> {
        let now = match self.git.within(LIMIT).changes(self.worktree.path()) {
            Ok(now) => now,
            Err(e) => return Some(format!("Git could not say whether it is clean now: {e}")),
        };
        let first = now.paths.keys().next()?;
        Some(format!(
            "Git still calls {} of its files changed, the first is {}. That can come from \
             something new, a filter, or a setting for line endings",
            now.paths.len(),
            quoted(&first.to_string_lossy())
        ))
    }
}

/// Whether everything is in the backup, by looking.
pub fn is_saved(run: &RunId, planned: &SaveTask) -> Result<After, Error> {
    // Without it nobody can tell: its disk can be away.
    let shared = Tree::open(Path::new(&planned.git_dir))?;
    let folder = shared.at(FOLDER).join(run.as_str());
    let not_yet = |left: &str, part| After {
        left: Some(left.into()),
        part,
        ..After::default()
    };
    let nothing = "Nothing moved. The same command starts again";
    let backup = match Backup::open(&folder, run, &planned.path) {
        Ok(backup) => backup,
        // It was stopped before there was a list, so nothing moved.
        Err(e) if e.code == ErrorCode::MissingFile => return Ok(not_yet(nothing, None)),
        Err(e) => return Err(e),
    };
    let (mut moved, mut is_done, mut unseen) = (0, true, None);
    for entry in &backup.manifest.entries {
        match backup.has(entry) {
            Ok(true) => moved += 1,
            Ok(false) => is_done = false,
            Err(e) => unseen = Some(e),
        }
        if entry.committed.is_some() {
            match backup.committed.stat(&entry.path) {
                Ok(aside) => is_done &= aside.is_none(),
                Err(e) => unseen = Some(failed(&backup.committed.at(&entry.path), e)),
            }
        }
    }
    let least = if unseen.is_some() { "at least " } else { "" };
    // One that is not in the backup is enough to know that it is not done.
    if is_done {
        if let Some(e) = unseen {
            return Err(e);
        }
        if is_unstaged(&backup, planned)? {
            return Ok(true.into());
        }
    }
    if moved == 0 && least.is_empty() {
        return Ok(not_yet(nothing, None));
    }
    // Not the same command: what was staged can have moved already, and then a second one
    // refuses.
    let left = "What is not in the worktree any more is in the backup with the ID of this \
                operation, and can be put back";
    let all = backup.manifest.entries.len();
    let part = format!("{least}{moved} of {all} changes are in the backup now");
    // Also if Fleet could not look at one of them: then nobody knows that nothing moved.
    Ok(not_yet(left, Some(part)))
}

fn is_unstaged(backup: &Backup, planned: &SaveTask) -> Result<bool, Error> {
    let mut staged = backup.manifest.entries.iter().filter(|one| one.was_staged);
    if staged.clone().next().is_none() {
        return Ok(true);
    }
    let git = Git::find(Arc::new(AtomicBool::new(false)))?.within(LIMIT);
    let now = git.changes(Path::new(&planned.path))?;
    Ok(!staged.any(|one| {
        let change = now.paths.get(Path::new(&one.path));
        change.is_some_and(|change| change.is_staged)
    }))
}
