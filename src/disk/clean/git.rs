//! Whether Git keeps something in a folder.

use std::fs::symlink_metadata;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use super::super::entry::device;
use super::super::places::Identity;
use super::refuse;
use crate::error::{Error, ErrorCode, quoted};
use crate::git::{Git, is_bare};
use crate::look::Progress;
use crate::operate::Ask;

/// Whoever waits has to hear something at least every ten seconds.
const LIMIT: Duration = Duration::from_secs(9);

/// An error if a repository around this folder has something in it, or if that
/// cannot be told of any of them.
pub fn is_free(path: &Path, identity: Identity, tell: &mut Ask<'_>) -> Result<(), Error> {
    for above in path.ancestors().skip(1) {
        let is_inside = above
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".git"));
        if is_inside || is_bare(above) {
            let message = "it is inside the folder of a Git repository";
            return refuse(ErrorCode::NotPermitted, message);
        }
        for (name, program) in [
            (".hg", "Mercurial"),
            (".jj", "Jujutsu"),
            (".svn", "Subversion"),
        ] {
            if symlink_metadata(above.join(name)).is_ok() {
                let around = quoted(&above.to_string_lossy());
                let message = format!(
                    "{program} can keep something in it, and Fleet cannot ask that. Its \
                     repository is {around}"
                );
                return refuse(ErrorCode::NotPermitted, message);
            }
        }
        match symlink_metadata(above.join(".git")) {
            Ok(_) => {
                tell(Progress::default())?;
                ask(above, path, identity)?;
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                let around = quoted(&above.to_string_lossy());
                let message = format!("cannot tell whether {around} is a Git repository: {e}");
                return refuse(ErrorCode::Unreadable, message);
            }
        }
    }
    Ok(())
}

fn ask(repository: &Path, path: &Path, identity: Identity) -> Result<(), Error> {
    let shown = quoted(&repository.to_string_lossy());
    let is_it = |below: &Path| {
        let there = rustix::fs::stat(repository.join(below));
        there.is_ok_and(|there| (device(&there), there.st_ino) == identity)
    };
    let below = path.strip_prefix(repository).unwrap_or(path);
    let git = Git::find(Default::default()).map(|git| git.within(LIMIT));
    match git.and_then(|git| git.first_kept(repository, below, is_it)) {
        Ok(None) => Ok(()),
        Ok(Some(file)) => {
            let message = format!(
                "the Git repository {shown} keeps something in it: {}",
                quoted(&file)
            );
            refuse(ErrorCode::NotPermitted, message)
        }
        Err(e) => {
            let message = format!("Git cannot tell what it keeps of {shown}: {e}");
            refuse(e.code, message)
        }
    }
}
