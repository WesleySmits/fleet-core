use serde::{Deserialize, Serialize};

use super::{Digest, Millis};
use crate::disk::{Category, WayBack};
use crate::error::{Error, ErrorCode, quoted};

/// A folder that goes as a whole, and everything that tells whether it is still the same.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderTask {
    /// How somebody named it.
    pub asked: String,
    /// The whole path, without a link in it.
    pub path: String,
    pub category: Category,
    pub way_back: WayBack,
    /// The ID of its disk. The number of that can change when it is connected again.
    pub volume: String,
    pub device: u64,
    pub inode: u64,
    pub files: u64,
    pub folders: u64,
    pub disk_bytes: u64,
    /// What nothing else has too. `None` if the disk does not tell.
    pub at_least_freed_bytes: Option<u64>,
    /// How many snapshots of its disk there are, which can hold on to all of it.
    pub snapshots: Option<u64>,
    /// The newest change of anything in it.
    pub changed_at_ms: Millis,
    /// Of which files and folders there are in it, and when each one changed.
    pub contents: Digest,
}

impl FolderTask {
    pub(super) fn check(&self) -> Result<(), Error> {
        let is_good = self.path.starts_with('/')
            && !self.path.contains('\0')
            && self.category.is_advised()
            && self.way_back == self.category.way_back();
        if is_good {
            return Ok(());
        }
        let message = format!("Fleet never deletes this: {}", quoted(&self.path));
        Err(Error::new(ErrorCode::InvalidValue, message))
    }
}
