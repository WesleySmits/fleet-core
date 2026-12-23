//! Whether the commit has everything that is in the files of a worktree. A verdict only
//! has what Git remembers of them, and that is not enough to delete something.

use std::fs::OpenOptions;
use std::io::Read as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rustix::fs::OFlags;
use sha2::{Digest as _, Sha256};

use crate::error::{Error, ErrorCode, quoted};
use crate::git::{Different, Git, Pointer};
use crate::look::{Here, Progress, each};
use crate::model::Digest;
use crate::operate::Ask;
use crate::store::Store;

/// Git reads every file for this.
const LIMIT: Duration = Duration::from_secs(30 * 60);
const BLOCK: usize = 1024 * 1024;

/// An error with the first file that is not in this commit as it is here.
pub fn are_in(here: &Here<'_>, path: &Path, head: &str, tell: &mut Ask<'_>) -> Result<(), Error> {
    let store = Store::open(here.root)?;
    let scratch = store.scratch()?;
    let index = scratch.path().join("index");
    let stop = Arc::new(AtomicBool::new(false));
    let git = Git::find(stop.clone())?.within(LIMIT);
    let compare = |_: &()| {
        let all = git.compare(path, head, &index)?;
        let in_lfs = match all.is_empty() {
            true => Default::default(),
            false => git.in_lfs(path, &index, &all)?,
        };
        Ok::<_, Error>((all, in_lfs))
    };
    // Somebody can stop waiting for it.
    let mut found = each(&stop, &[()], compare, |_| tell(Progress::default()))?;
    let (all, in_lfs) = found.remove(0)?;
    for one in &all {
        if !in_lfs.contains(&one.path) || !is_kept_by_lfs(&git, path, one, tell)? {
            let message = format!(
                "it has to stay: Git does not have what is in this file now, and does not say so: {}",
                quoted(&one.path.to_string_lossy())
            );
            return Err(Error::new(ErrorCode::NotPermitted, message));
        }
    }
    Ok(())
}

/// The repository has only a pointer to the file. So this compares the file with that.
fn is_kept_by_lfs(
    git: &Git,
    folder: &Path,
    one: &Different,
    tell: &mut Ask<'_>,
) -> Result<bool, Error> {
    let Some(object) = &one.object else {
        return Ok(false);
    };
    match git.lfs_pointer(folder, object)? {
        Some(pointer) => is_same(&folder.join(&one.path), &pointer, tell),
        None => Ok(false),
    }
}

fn is_same(path: &Path, pointer: &Pointer, tell: &mut Ask<'_>) -> Result<bool, Error> {
    let failed = |e: std::io::Error| {
        let message = format!("{} cannot be read: {e}", quoted(&path.to_string_lossy()));
        Error::new(ErrorCode::Unreadable, message)
    };
    let flags = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32;
    let file = OpenOptions::new().read(true).custom_flags(flags).open(path);
    let mut file = file.map_err(failed)?;
    let about = file.metadata().map_err(failed)?;
    if !about.is_file() || about.len() != pointer.size {
        return Ok(false);
    }
    let (mut hash, mut block, mut bytes) = (Sha256::new(), vec![0; BLOCK], 0);
    loop {
        let count = file.read(&mut block).map_err(failed)?;
        if count == 0 {
            break;
        }
        hash.update(&block[..count]);
        bytes += count as u64;
        tell(Progress {
            bytes,
            ..Progress::default()
        })?;
    }
    let is_whole = bytes == pointer.size;
    Ok(is_whole && Digest::finish(hash).to_string() == format!("sha256:{}", pointer.sha256))
}
