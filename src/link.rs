//! Changes one link in a folder of the user. Whatever is found under the name
//! instead of the expected link stays, or comes back to where it was.
//!
//! No system can remove or replace a link only if it is the expected one. So the
//! link is first moved to a temporary name in one step, and looked at there.

use std::os::fd::OwnedFd;

use rustix::fs::{
    AtFlags, FileType, RenameFlags, readlinkat, renameat_with, statat, symlinkat, unlinkat,
};
use rustix::io::Errno;

use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::model::{Held, Side};

/// Why a change was not made.
#[derive(Debug)]
pub struct Failed {
    pub reason: Error,
    /// The name or the temporary name does not hold what it held before.
    pub is_stuck: bool,
}

/// Changes what `name` in this folder leads to: exactly `from` before and `to`
/// after, `None` for no link. Swap the two to undo it. `spare` is a name that
/// nothing else uses. After `Ok` it is free again.
pub fn change(
    dir: &OwnedFd,
    name: &str,
    spare: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<(), Failed> {
    crash::point("before changing a link");
    let Some(from) = from else {
        // The system refuses a name that is taken.
        let made = to.map_or(Ok(()), |to| symlinkat(to, dir, name));
        crash::point("after making a link");
        return made.map_err(|e| failed(name, e, false));
    };
    if let Some(to) = to {
        symlinkat(to, dir, spare).map_err(|e| failed(spare, e, false))?;
        crash::point("after making a link under a temporary name");
    }
    let moved = match to {
        Some(_) => renameat_with(dir, spare, dir, name, RenameFlags::EXCHANGE),
        None => renameat_with(dir, name, dir, spare, RenameFlags::NOREPLACE),
    };
    crash::point("after moving a link");
    if let Err(e) = moved {
        let taken = if e == Errno::EXIST { spare } else { name };
        return Err(match to.map_or(Ok(true), |to| remove(dir, spare, to)) {
            Ok(is_free) => failed(taken, e, !is_free),
            Err(e) => failed(spare, e, true),
        });
    }
    match remove(dir, spare, from) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(e) => return Err(failed(spare, e, true)),
    }

    Err(put_back(dir, name, spare, to))
}

/// Moves what is under the temporary name back to `name`: it is not ours. `to`
/// is the link of ours that has the name now. If somebody took the place
/// meanwhile, both items stay where they are.
pub(crate) fn put_back(dir: &OwnedFd, name: &str, spare: &str, to: Option<&str>) -> Failed {
    crash::point("before putting back what is not ours");
    let mut back = Err(Errno::NOENT);
    if to.is_some() {
        back = renameat_with(dir, spare, dir, name, RenameFlags::EXCHANGE);
    }
    // Also when our own link was removed meanwhile, so that there is nothing to
    // exchange it with.
    if back == Err(Errno::NOENT) {
        back = renameat_with(dir, spare, dir, name, RenameFlags::NOREPLACE);
    }
    crash::point("after putting back what is not ours");
    let is_free = back.and_then(|()| to.map_or(Ok(true), |to| remove(dir, spare, to)));
    let why = is_free.err().unwrap_or(Errno::EXIST);
    failed(name, why, is_free != Ok(true))
}

/// Tries both ways of moving on two links of its own. Some file systems refuse
/// them, and FAT says that it exchanged two names while it lost one of them.
pub fn probe(dir: &OwnedFd, names: [&str; 2]) -> Result<(), Error> {
    let [one, two] = names;
    crash::point("before trying the file system");
    let mut tried = symlinkat(one, dir, one)
        .and_then(|()| symlinkat(two, dir, two))
        .map_err(|e| failed(one, e, false).reason);
    if tried.is_ok() {
        crash::point("while trying the file system");
        let exchanged = renameat_with(dir, one, dir, two, RenameFlags::EXCHANGE);
        let replaced = renameat_with(dir, one, dir, two, RenameFlags::NOREPLACE);
        tried = judge(dir, names, [exchanged, replaced]);
    }
    tried = tried.and(remove_probes(dir, names));
    crash::point("after trying the file system");
    tried
}

/// Removes both links of [`probe`]. They can have changed places.
pub(crate) fn remove_probes(dir: &OwnedFd, names: [&str; 2]) -> Result<(), Error> {
    let mut result = Ok(());
    for name in names {
        for text in names {
            let removed = remove(dir, name, text).map(drop);
            result = result.and(removed.map_err(|e| failed(name, e, true).reason));
        }
    }
    result
}

/// Whether both ways of moving did what they should. `exchanged` had to work and
/// `replaced` had to find the name taken.
fn judge(dir: &OwnedFd, names: [&str; 2], moved: [Result<(), Errno>; 2]) -> Result<(), Error> {
    let [one, two] = names;
    let message = "the disk with this folder cannot exchange two links safely";
    let is_unsafe = Err(Error::new(ErrorCode::UnsafeStorage, message));
    for result in moved {
        match result {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) if is_unsupported(e) => return is_unsafe,
            Err(e) => return Err(failed(one, e, false).reason),
        }
    }
    let mut is_right = moved == [Ok(()), Err(Errno::EXIST)];
    for (name, text) in [(one, two), (two, one)] {
        let holds = |link| holds(dir, name, link).map_err(|e| failed(name, e, false).reason);
        if !holds(Some(text))? {
            is_right = false;
            // Somebody else took the name. That says nothing about the disk.
            if !holds(None)? && !holds(Some(name))? {
                return Err(failed(name, Errno::EXIST, false).reason);
            }
        }
    }
    if is_right { Ok(()) } else { is_unsafe }
}

/// What a system or a disk answers that does not know this way of moving.
fn is_unsupported(e: Errno) -> bool {
    [Errno::NOTSUP, Errno::OPNOTSUPP, Errno::INVAL, Errno::NOSYS].contains(&e)
}

/// Whether the name holds exactly this link, or nothing for `None`.
pub fn holds(dir: &OwnedFd, name: &str, link: Option<&str>) -> Result<bool, Errno> {
    let held = look(dir, name, link, None)?;
    Ok(held == link.map_or(Held::Nothing, |_| Held::From))
}

/// Whether the name holds exactly what there is on this side of a change.
pub(crate) fn has(dir: &OwnedFd, name: &str, side: &Side) -> Result<bool, Errno> {
    let inode = match side {
        Side::Nothing => return holds(dir, name, None),
        Side::Link(text) => return holds(dir, name, Some(text)),
        Side::Kept(inode) => *inode,
    };
    match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => {
            let is_link = FileType::from_raw_mode(stat.st_mode) == FileType::Symlink;
            Ok(!is_link && stat.st_ino == inode)
        }
        Err(Errno::NOENT) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Which of the two sides of a change this name holds.
pub(crate) fn look(
    dir: &OwnedFd,
    name: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<Held, Errno> {
    let held = readlinkat(dir, name, Vec::new());
    let is = |link: Option<&str>| match (&held, link) {
        (Ok(text), Some(link)) => link.as_bytes() == text.as_bytes(),
        _ => false,
    };
    Ok(match held {
        Err(Errno::NOENT) => Held::Nothing,
        // Not a link.
        Err(Errno::INVAL) => Held::Other,
        Err(e) => return Err(e),
        Ok(_) if is(from) => Held::From,
        Ok(_) if is(to) => Held::To,
        Ok(_) => Held::Other,
    })
}

/// Removes this link of ours from a temporary name. `true` means that the name
/// is free, `false` that it holds something else. There is no step between
/// looking and removing in which a test could show how short that moment is.
pub(crate) fn remove(dir: &OwnedFd, name: &str, link: &str) -> Result<bool, Errno> {
    crash::point("before removing a link");
    if !holds(dir, name, Some(link))? {
        return holds(dir, name, None);
    }
    unlinkat(dir, name, AtFlags::empty())?;
    crash::point("after removing a link");
    Ok(true)
}

pub(crate) fn failed(name: &str, e: Errno, is_stuck: bool) -> Failed {
    let (code, reason) = match e {
        Errno::EXIST => (ErrorCode::NotManaged, "holds something else now".into()),
        Errno::NOENT => (ErrorCode::NotManaged, "is not there any more".into()),
        Errno::XDEV => (
            ErrorCode::UnsafeStorage,
            "is on another disk than Fleet's state folder".into(),
        ),
        Errno::ACCESS | Errno::PERM | Errno::ROFS => (
            ErrorCode::NotPermitted,
            format!("cannot be changed by you: {e}"),
        ),
        _ => (ErrorCode::Internal, format!("cannot be changed: {e}")),
    };
    Failed {
        reason: Error::new(code, format!("{name} {reason}")),
        is_stuck,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Most disks work, and few tests can fill one. So this only judges.
    #[test]
    fn only_a_disk_that_cannot_exchange_is_called_unsafe() {
        let folder = tempfile::tempdir().unwrap();
        let dir = std::fs::File::open(folder.path()).unwrap().into();
        let names = ["a", "b"];
        let code = |moved| judge(&dir, names, moved).map_err(|e| e.code);
        let taken = Err(Errno::EXIST);
        symlinkat("b", &dir, "a").unwrap();
        symlinkat("a", &dir, "b").unwrap();
        assert_eq!(code([Ok(()), taken]), Ok(()));
        for e in [Errno::NOTSUP, Errno::OPNOTSUPP, Errno::INVAL, Errno::NOSYS] {
            assert_eq!(code([Err(e), taken]), Err(ErrorCode::UnsafeStorage));
            assert_eq!(code([Ok(()), Err(e)]), Err(ErrorCode::UnsafeStorage));
        }
        for e in [Errno::NOSPC, Errno::DQUOT, Errno::IO] {
            assert_eq!(code([Err(e), taken]), Err(ErrorCode::Internal));
            assert_eq!(code([Ok(()), Err(e)]), Err(ErrorCode::Internal));
        }
        assert_eq!(
            code([Err(Errno::ROFS), taken]),
            Err(ErrorCode::NotPermitted)
        );
        // It replaced a name that was taken.
        assert_eq!(code([Ok(()), Ok(())]), Err(ErrorCode::UnsafeStorage));
        // It says that it exchanged them, but one is gone or nothing happened.
        unlinkat(&dir, "a", AtFlags::empty()).unwrap();
        assert_eq!(code([Ok(()), taken]), Err(ErrorCode::UnsafeStorage));
        symlinkat("a", &dir, "a").unwrap();
        assert_eq!(code([Ok(()), taken]), Err(ErrorCode::UnsafeStorage));
        unlinkat(&dir, "a", AtFlags::empty()).unwrap();
        symlinkat("mine", &dir, "a").unwrap();
        assert_eq!(code([Ok(()), taken]), Err(ErrorCode::NotManaged));
    }
}
