//! Takes over a folder or file of the user, and gives it back. It changes places with a
//! link of Fleet in one step, so the name always leads to one of the two, and there is no
//! second copy next to it that a program could find. The other place is in the state
//! folder, where nothing else uses it.

use std::os::fd::OwnedFd;

use rustix::fs::{RenameFlags, renameat_with, symlinkat};
use rustix::io::Errno;

use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::link::{self, Failed, failed};
use crate::model::{Held, Side};

pub(crate) struct Swap<'a> {
    /// The folder of the user.
    pub dir: &'a OwnedFd,
    /// The same name in both folders.
    pub name: &'a str,
    /// The folder of the run in the state folder.
    pub kept: &'a OwnedFd,
    /// Of the folder or file of the user.
    pub inode: u64,
    /// What our link says.
    pub link: &'a str,
}

impl Swap<'_> {
    /// Puts our link in the place of the folder or file. `check` then looks at what was
    /// moved. If that is not right, it goes back.
    pub fn take(&self, check: impl FnOnce() -> Result<(), Error>) -> Result<(), Failed> {
        crash::point("before taking something over");
        symlinkat(self.link, self.kept, self.name).map_err(|e| failed(self.name, e, false))?;
        crash::point("after making a link in the state folder");
        let moved = self.exchange();
        crash::point("after taking something over");
        if let Err(e) = moved {
            let is_free = link::remove(self.kept, self.name, self.link) == Ok(true);
            return Err(failed(self.name, e, !is_free));
        }
        self.confirm(check)
    }

    /// The last part of [`take`](Self::take).
    pub fn confirm(&self, check: impl FnOnce() -> Result<(), Error>) -> Result<(), Failed> {
        check().map_err(|why| self.put_back(&why))
    }

    /// Gives back what was moved but should not have been.
    pub fn put_back(&self, why: &Error) -> Failed {
        let changed = format!("{} was changed at that moment: {why}", self.name);
        let reason = match self.give() {
            Ok(()) => Error::new(ErrorCode::NotManaged, changed + "; it was put back"),
            Err(Failed { reason, .. }) => {
                let message = format!("{changed}; it was not put back: {reason}");
                Error::new(reason.code, message)
            }
        };
        let is_stuck = true;
        Failed { reason, is_stuck }
    }

    /// Puts the folder or file back in the place of our link, or where nothing is now.
    /// Whatever else has the name keeps it.
    pub fn give(&self) -> Result<(), Failed> {
        crash::point("before giving something back");
        let failed = |e| failed(self.name, e, false);
        if link::look(self.dir, self.name, None, Some(self.link)).map_err(failed)? == Held::Other {
            return Err(failed(Errno::EXIST));
        }
        crash::point("after looking where something goes back to");
        let mut moved = self.exchange();
        if moved == Err(Errno::NOENT) {
            let flags = RenameFlags::NOREPLACE;
            moved = renameat_with(self.kept, self.name, self.dir, self.name, flags);
        }
        crash::point("after giving something back");
        moved.map_err(failed)?;
        match self.clean() {
            Ok(true) => Ok(()),
            // Somebody took the name just before that.
            Ok(false) => Err(self.take_again()),
            Err(e) => Err(failed(e)),
        }
    }

    /// Exchanges the two once more, after something else came in the place of our link.
    pub fn take_again(&self) -> Failed {
        let moved = self.exchange();
        crash::point("after taking something over again");
        failed(self.name, moved.err().unwrap_or(Errno::EXIST), true)
    }

    /// Removes our link from the state folder. `false` if something else is there.
    pub fn clean(&self) -> Result<bool, Errno> {
        link::remove(self.kept, self.name, self.link)
    }

    /// What the name and the place in the state folder hold: `From` is the folder or
    /// file, and `To` our link.
    pub fn look(&self) -> Result<[Held; 2], Errno> {
        let held = |dir| match link::look(dir, self.name, None, Some(self.link))? {
            Held::Other if link::has(dir, self.name, &Side::Kept(self.inode))? => Ok(Held::From),
            held => Ok(held),
        };
        Ok([held(self.dir)?, held(self.kept)?])
    }

    fn exchange(&self) -> Result<(), Errno> {
        let flags = RenameFlags::EXCHANGE;
        renameat_with(self.kept, self.name, self.dir, self.name, flags)
    }
}
