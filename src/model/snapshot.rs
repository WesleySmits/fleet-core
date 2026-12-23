//! What a snapshot of a volume is, as far as its name and number tell.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode, quoted};

/// Who made a snapshot. Only its name tells.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SnapshotKind {
    /// A local one of Time Machine.
    TimeMachine,
    /// macOS made it to install an update, or runs from it.
    MacosUpdate,
    /// Another program, or a person.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub uuid: String,
    /// It can hold any character, so quote it.
    pub name: String,
    pub kind: SnapshotKind,
    /// The moment in the name of one of Time Machine, such as `2026-01-05 14:30:12`.
    /// The name does not say in which time zone.
    pub moment: Option<String>,
    /// macOS may remove it by itself when it needs the room. `None` if macOS does not
    /// say it.
    pub is_purgeable: Option<bool>,
}

impl Snapshot {
    pub fn new(uuid: String, name: String, is_purgeable: Option<bool>) -> Self {
        let date = time_machine(&name);
        let kind = match date {
            Some(_) => SnapshotKind::TimeMachine,
            None if name.starts_with("com.apple.os.update-") => SnapshotKind::MacosUpdate,
            None => SnapshotKind::Other,
        };
        Self {
            uuid,
            kind,
            moment: date.and_then(moment),
            name,
            is_purgeable,
        }
    }
}

/// The part of the name that differs for each local snapshot of Time Machine. The
/// backups on a disk of Time Machine have another ending.
fn time_machine(name: &str) -> Option<&str> {
    let name = name.strip_prefix("com.apple.TimeMachine.")?;
    name.strip_suffix(".local").filter(|date| !date.is_empty())
}

/// Reads `2026-01-05-143012`.
fn moment(date: &str) -> Option<String> {
    const FORM: &[u8] = b"0000-00-00-000000";
    let fits = date.len() == FORM.len()
        && date.bytes().zip(FORM).all(|(b, form)| match form {
            b'0' => b.is_ascii_digit(),
            _ => b == *form,
        });
    fits.then(|| {
        let (day, time) = (&date[..10], &date[11..]);
        format!("{day} {}:{}:{}", &time[..2], &time[2..4], &time[4..])
    })
}

/// A volume as it was when somebody planned to change it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeAt {
    pub uuid: String,
    pub mount_point: String,
    /// Such as `disk3s5`.
    pub device: String,
}

/// Removes this one snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotTask {
    pub volume: VolumeAt,
    pub uuid: String,
    pub name: String,
    pub moment: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedSnapshot {
    pub uuid: String,
    pub name: String,
}

/// Lets macOS remove snapshots of Time Machine until this many bytes are free.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThinTask {
    pub volume: VolumeAt,
    pub bytes: u64,
    /// All that can go. macOS chooses among them.
    pub snapshots: Vec<NamedSnapshot>,
}

/// The volume with the files of the users.
pub const DATA: &str = "/System/Volumes/Data";

/// More than any disk of a Mac has.
pub const MAX_FREED: u64 = 1_000_000_000_000_000;

impl VolumeAt {
    /// These end up in a command, also in one that a person is told to use.
    fn check(&self) -> Result<(), Error> {
        let numbers = self.device.strip_prefix("disk");
        let numbers = numbers.and_then(|rest| rest.split_once('s'));
        let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let is_device = numbers.is_some_and(|(disk, part)| is_number(disk) && is_number(part));
        match is_uuid(&self.uuid) && is_device && self.mount_point.starts_with('/') {
            true => Ok(()),
            false => Err(wrong("this is no volume of a Mac", &self.device)),
        }
    }
}

impl SnapshotTask {
    pub(super) fn check(&self) -> Result<(), Error> {
        self.volume.check()?;
        check_snapshot(&self.uuid, &self.name)
    }
}

impl ThinTask {
    pub(super) fn check(&self) -> Result<(), Error> {
        self.volume.check()?;
        if self.snapshots.is_empty() || !(1..=MAX_FREED).contains(&self.bytes) {
            let bytes = self.bytes.to_string();
            return Err(wrong("nothing can free this many bytes", &bytes));
        }
        // The only places that Fleet looks for them.
        let at = &self.volume.mount_point;
        if ![DATA, "/"].contains(&&at[..]) {
            return Err(wrong("Fleet makes no room on this volume", at));
        }
        let uuids: BTreeSet<_> = self.snapshots.iter().map(|one| &one.uuid).collect();
        if uuids.len() < self.snapshots.len() {
            return Err(wrong("this names a snapshot twice on the volume", at));
        }
        let mut all = self.snapshots.iter();
        all.try_for_each(|one| check_snapshot(&one.uuid, &one.name))
    }
}

/// Fleet removes no others than those of Time Machine.
fn check_snapshot(uuid: &str, name: &str) -> Result<(), Error> {
    match is_uuid(uuid) && time_machine(name).is_some() {
        true => Ok(()),
        false => Err(wrong("this is no local snapshot of Time Machine", name)),
    }
}

fn wrong(what: &str, text: &str) -> Error {
    Error::new(ErrorCode::InvalidValue, format!("{what}: {}", quoted(text)))
}

/// Whether it is a whole UUID, as macOS writes it.
pub fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, b)| match at {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'A'..=b'F').contains(&b),
        })
}

/// The newest first, and then those without a moment by name.
pub fn sort_snapshots(all: &mut [Snapshot]) {
    all.sort_by(|a, b| {
        let by_moment = b.moment.cmp(&a.moment);
        by_moment.then_with(|| (&a.name, &a.uuid).cmp(&(&b.name, &b.uuid)))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> Snapshot {
        Snapshot::new("A".into(), name.into(), None)
    }

    #[test]
    fn the_name_tells_who_made_it_and_when() {
        use SnapshotKind::*;
        for (name, kind, moment) in [
            (
                "com.apple.TimeMachine.2026-01-05-143012.local",
                TimeMachine,
                Some("2026-01-05 14:30:12"),
            ),
            ("com.apple.TimeMachine.example.local", TimeMachine, None),
            (
                "com.apple.TimeMachine.2026-01-05-14301é.local",
                TimeMachine,
                None,
            ),
            ("com.apple.TimeMachine..local", Other, None),
            ("com.apple.TimeMachine.local", Other, None),
            // A backup on the disk of Time Machine itself.
            (
                "com.apple.TimeMachine.2026-01-05-143012.backup",
                Other,
                None,
            ),
            ("com.apple.TimeMachine.2026-01-05-143012", Other, None),
            (
                "x.com.apple.TimeMachine.2026-01-05-143012.local",
                Other,
                None,
            ),
            ("com.apple.os.update-0123ABCD", MacosUpdate, None),
            ("com.example.backup.2026-01-05-143012", Other, None),
            ("", Other, None),
        ] {
            let one = named(name);
            assert_eq!((one.kind, one.moment.as_deref()), (kind, moment), "{name}");
        }
    }

    #[test]
    fn the_newest_comes_first() {
        let mut all = [
            named("b"),
            named("com.apple.TimeMachine.2026-01-05-143012.local"),
            named("a"),
            named("com.apple.TimeMachine.2026-01-06-000000.local"),
        ];
        sort_snapshots(&mut all);
        let names = all.map(|one| one.moment.unwrap_or(one.name));
        assert_eq!(
            names,
            ["2026-01-06 00:00:00", "2026-01-05 14:30:12", "a", "b"]
        );
    }

    #[test]
    fn only_a_whole_uuid_is_one() {
        assert!(is_uuid("00000000-0000-4000-8000-00000000000A"));
        for text in [
            "",
            "00000000-0000-4000-8000-00000000000",
            "00000000-0000-4000-8000-00000000000a",
            "00000000-0000-4000-8000-00000000000G",
            "00000000000000004000080000000000000A",
        ] {
            assert!(!is_uuid(text), "{text}");
        }
    }
}
