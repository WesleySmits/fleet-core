//! What one folder that can go takes on its own, and how much of that surely
//! becomes free without it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use serde::{Deserialize, Serialize};

use super::entry::Entry;
use super::find::{Category, WayBack};
use super::places::Identity;
use super::walk::lock;
use super::{Total, keep_largest};
use crate::contract::Room;
use crate::error::Error;
use crate::model::{Millis, SinceScan};

/// A folder that can be made or downloaded again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suggestion {
    pub category: Category,
    pub path: String,
    /// Together these say which folder it is, also after it was renamed.
    pub device: u64,
    pub inode: u64,
    /// As if nothing else was scanned.
    pub total: Total,
    /// The part of `total.disk_bytes` in files that have a name somewhere else too.
    /// They stay there.
    pub linked_elsewhere_bytes: u64,
    /// What no other file has. A snapshot can still hold on to it. `None` if the file
    /// system does not tell.
    pub at_least_freed_bytes: Option<u64>,
    /// The newest change of anything in it.
    pub changed_at_ms: Millis,
    /// For people.
    pub why: String,
    pub way_back: WayBack,
    /// `None` if Fleet did nothing to it since then, see [`crate::model::ChangesSinceScan`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_scan: Option<SinceScan>,
}

/// The largest ones, and what there is to say about all of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suggestions {
    pub largest: Vec<Suggestion>,
    pub others: u64,
    pub others_disk_bytes: u64,
    /// Of all, with the others.
    pub at_least_freed_bytes: Option<u64>,
}

impl Suggestion {
    fn key(&self) -> (u64, &str) {
        (self.total.disk_bytes, &self.path)
    }
}

impl Default for Suggestions {
    fn default() -> Self {
        Self {
            largest: Vec::new(),
            others: 0,
            others_disk_bytes: 0,
            at_least_freed_bytes: Some(0),
        }
    }
}

impl Suggestions {
    /// Now and then this leaves out the smallest, so that there are never many.
    pub fn add(&mut self, one: Suggestion, most: usize) {
        let freed = self.at_least_freed_bytes.zip(one.at_least_freed_bytes);
        self.at_least_freed_bytes = freed.map(|(all, one)| all + one);
        self.largest.push(one);
        if self.largest.len() >= 2 * most {
            self.keep(most);
        }
    }

    pub fn keep(&mut self, most: usize) {
        self.change(|list| {
            keep_largest(list, most, Suggestion::key);
            Ok(())
        })
        .unwrap_or_default();
    }

    /// Leaves out what does not fit in a message.
    pub fn fit(&mut self, room: &mut Room) -> Result<(), Error> {
        self.change(|list| room.fit(list).map(|_| ()))
    }

    /// What is gone after a change belongs to the others.
    fn change(
        &mut self,
        change: impl FnOnce(&mut Vec<Suggestion>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let sum = |list: &[Suggestion]| list.iter().map(|one| one.total.disk_bytes).sum::<u64>();
        let before = (self.largest.len(), sum(&self.largest));
        change(&mut self.largest)?;
        self.others += before.0.saturating_sub(self.largest.len()) as u64;
        self.others_disk_bytes += before.1.saturating_sub(sum(&self.largest));
        Ok(())
    }
}

/// One that is being added up.
pub struct Item {
    category: Category,
    identity: Identity,
    sum: Mutex<Sum>,
}

/// What a part of an item adds to it.
pub struct Sum {
    pub total: Total,
    freed: u64,
    linked_elsewhere: u64,
    changed_at_ms: Millis,
    /// The files with a name that was not seen yet, by their number, and how many of
    /// those they have.
    links: HashMap<u64, Link>,
    /// See [`Item::is_unfit`].
    is_unfit: bool,
}

/// A file with a name that was not seen yet, as it was when the first one was. It can
/// grow in the meantime, and then its size would not add up.
struct Link {
    left: u32,
    disk_bytes: u64,
    own_bytes: u64,
}

impl Default for Sum {
    fn default() -> Self {
        Self {
            total: Total::NONE,
            freed: 0,
            linked_elsewhere: 0,
            changed_at_ms: 0,
            links: HashMap::new(),
            is_unfit: false,
        }
    }
}

/// How many links all items together remember. This fits in 20 MB.
pub struct LinkRoom(AtomicUsize);

impl Default for LinkRoom {
    fn default() -> Self {
        Self(AtomicUsize::new(300_000))
    }
}

/// What nobody else has of these blocks. It counts only if the system tells.
fn own(total: &Total) -> u64 {
    let shared = total.shared_bytes.unwrap_or(total.disk_bytes);
    total.disk_bytes.saturating_sub(shared)
}

impl Sum {
    /// Something with one name, or a folder.
    pub fn add(&mut self, entry: &Entry<'_>) {
        let total = entry.total();
        self.freed += own(&total);
        self.total.add(&total);
        self.changed_at_ms = self.changed_at_ms.max(entry.changed_at_ms);
    }
}

impl Item {
    pub fn new(category: Category, identity: Identity) -> Self {
        Self {
            category,
            identity,
            sum: Mutex::default(),
        }
    }

    pub fn add(&self, more: Sum) {
        let mut sum = lock(&self.sum);
        sum.total.add(&more.total);
        sum.freed += more.freed;
        sum.changed_at_ms = sum.changed_at_ms.max(more.changed_at_ms);
    }

    /// A file with more names. It only becomes free if all of them are in here.
    /// `false` if there was no room to remember it: then it can count more than once,
    /// and never as free.
    pub fn link(&self, entry: &Entry<'_>, room: &LinkRoom) -> bool {
        let mut sum = lock(&self.sum);
        let total = entry.total();
        if let Some(link) = sum.links.get_mut(&entry.inode) {
            link.left = link.left.saturating_sub(1);
            if link.left == 0
                && let Some(link) = sum.links.remove(&entry.inode)
            {
                room.0.fetch_add(1, Relaxed);
                sum.freed += link.own_bytes;
                sum.linked_elsewhere = sum.linked_elsewhere.saturating_sub(link.disk_bytes);
            }
            return true;
        }
        sum.total.add(&total);
        sum.linked_elsewhere += total.disk_bytes;
        sum.changed_at_ms = sum.changed_at_ms.max(entry.changed_at_ms);
        let take = |left: usize| left.checked_sub(1);
        if room.0.try_update(Relaxed, Relaxed, take).is_err() {
            return false;
        }
        let link = Link {
            left: u32::try_from(entry.links.saturating_sub(1)).unwrap_or(u32::MAX),
            disk_bytes: total.disk_bytes,
            own_bytes: own(&total),
        };
        sum.links.insert(entry.inode, link);
        true
    }

    /// Something in it cannot be made again, or nobody can tell what is in it.
    pub fn is_unfit(&self) {
        lock(&self.sum).is_unfit = true;
    }

    pub fn category(&self) -> Category {
        self.category
    }

    /// After everything in it was added. If it cannot go after all, it is only told.
    pub fn result(&self, path: String, room: &LinkRoom) -> Suggestion {
        let sum = std::mem::take(&mut *lock(&self.sum));
        room.0.fetch_add(sum.links.len(), Relaxed);
        let category = match sum.is_unfit {
            true => Category::OtherCache,
            false => self.category,
        };
        Suggestion {
            category,
            path,
            device: self.identity.0,
            inode: self.identity.1,
            total: sum.total,
            linked_elsewhere_bytes: sum.linked_elsewhere,
            at_least_freed_bytes: sum.total.shared_bytes.map(|_| sum.freed),
            changed_at_ms: sum.changed_at_ms,
            why: category.why().into(),
            way_back: category.way_back(),
            since_scan: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::entry::Kind;
    use super::*;

    fn file(inode: u64, links: u64, private: Option<u64>) -> Entry<'static> {
        Entry {
            name: b"a",
            kind: Kind::File,
            inode,
            links,
            disk_bytes: 100,
            apparent_bytes: 90,
            private_bytes: private,
            changed_at_ms: inode,
            is_cloud: false,
            is_mount: false,
            owner: 1,
            is_locked: false,
            has_rights: false,
            written: 0,
            touched: 0,
            born: 0,
            added_at_ms: None,
        }
    }

    fn result(item: &Item, room: &LinkRoom) -> (u64, u64, Option<u64>) {
        let one = item.result("/a".into(), room);
        let freed = one.at_least_freed_bytes;
        (one.total.disk_bytes, one.linked_elsewhere_bytes, freed)
    }

    #[test]
    fn only_what_nobody_else_has_becomes_free() {
        let item = Item::new(Category::NodeModules, (1, 2));
        let room = LinkRoom::default();
        let mut sum = Sum::default();
        sum.add(&file(1, 1, Some(100)));
        sum.add(&file(2, 1, Some(30)));
        item.add(sum);
        // Both names are here.
        assert!(item.link(&file(3, 2, Some(100)), &room));
        assert!(item.link(&file(3, 2, Some(100)), &room));
        // The third name is not.
        assert!(item.link(&file(4, 3, Some(100)), &room));
        assert!(item.link(&file(4, 3, Some(100)), &room));
        assert_eq!(result(&item, &room), (400, 100, Some(230)));
        // And all room is there again.
        assert_eq!(room.0.load(Relaxed), 300_000);
    }

    /// Cargo writes files with two names, and a scan can come in between.
    #[test]
    fn a_file_that_changes_between_its_names_counts_as_it_was_at_the_first() {
        let with = |disk_bytes| Entry {
            disk_bytes,
            ..file(3, 2, Some(disk_bytes))
        };
        for (first, last) in [(100, 700), (700, 100), (0, 100), (100, 0)] {
            let item = Item::new(Category::RustTarget, (1, 2));
            let room = LinkRoom::default();
            assert!(item.link(&with(first), &room));
            assert!(item.link(&with(last), &room));
            assert_eq!(result(&item, &room), (first, 0, Some(first)));
        }
        // And it can get more or fewer names.
        let item = Item::new(Category::RustTarget, (1, 2));
        let room = LinkRoom::default();
        for links in [2, 3, 3, 3] {
            item.link(&file(3, links, Some(100)), &room);
        }
        let (disk, elsewhere, freed) = result(&item, &room);
        assert!(elsewhere <= disk && freed.unwrap() <= disk);
    }

    #[test]
    fn what_holds_something_else_is_only_told() {
        for category in [Category::RustTarget, Category::UvCache] {
            let item = Item::new(category, (1, 2));
            item.is_unfit();
            let told = item.result("/a".into(), &LinkRoom::default());
            assert_eq!(told.category, Category::OtherCache);
            assert_eq!(told.way_back, WayBack::Unknown);
        }
    }

    #[test]
    fn what_is_unknown_is_never_told_as_free() {
        let item = Item::new(Category::NodeModules, (1, 2));
        let mut sum = Sum::default();
        sum.add(&file(1, 1, None));
        item.add(sum);
        let room = LinkRoom(AtomicUsize::new(0));
        assert!(!item.link(&file(3, 2, Some(100)), &room));
        assert_eq!(result(&item, &room), (200, 100, None));

        let full = Item::new(Category::NodeModules, (1, 2));
        (0..2).for_each(|_| assert!(!full.link(&file(3, 2, Some(100)), &room)));
        assert_eq!(result(&full, &room).2, Some(0));
    }

    #[test]
    fn the_smallest_ones_are_only_counted() {
        let item = |bytes| {
            let mut one = Item::new(Category::PipCache, (1, bytes))
                .result(format!("/{bytes}"), &LinkRoom::default());
            one.total.disk_bytes = bytes;
            one.at_least_freed_bytes = Some(1);
            one
        };
        let mut all = Suggestions::default();
        (1..=10).for_each(|bytes| all.add(item(bytes), 3));
        all.keep(3);
        let sizes: Vec<_> = all.largest.iter().map(|one| one.total.disk_bytes).collect();
        assert_eq!(sizes, [10, 9, 8]);
        assert_eq!((all.others, all.others_disk_bytes), (7, 28));
        assert_eq!(all.at_least_freed_bytes, Some(10));
    }
}
