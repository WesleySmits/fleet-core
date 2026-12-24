//! The snapshots of the volumes of a Mac, through `diskutil`. `docs/snapshots.md`
//! says what each value means. Reading needs no extra rights.

mod change;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contract::{Message, Room};
use crate::error::{Error, ErrorCode, quoted};
pub use crate::model::DATA;
use crate::model::{Millis, Problems, Snapshot, Source, is_uuid, sort_snapshots};
use crate::plist;
use crate::tool::{self, Tool};

/// The answer to `fleet snapshots`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshots {
    /// The clock of the computer that this is about, like all times in it.
    pub now_ms: Millis,
    pub volumes: Source<Vec<Volume>>,
}

impl Message for Snapshots {
    const SCHEMA: &'static str = "fleet.snapshots";
}

/// A volume that is mounted, and what it holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Volume {
    pub uuid: String,
    /// It can hold any character, like the mount point.
    pub name: String,
    pub mount_point: String,
    /// Such as `disk3s5`. It can be another one after the next start.
    pub device: String,
    /// Each volume has its own answer.
    pub snapshots: Source<Vec<Snapshot>>,
}

impl Snapshots {
    /// Whether anything could not be read at all.
    pub fn has_failed(&self) -> bool {
        let mut volumes = self.volumes.data().into_iter().flatten();
        self.volumes.has_failed() || volumes.any(|volume| volume.snapshots.has_failed())
    }
}

/// How long one question to `diskutil` can take, and all of them together. A disk
/// that hangs must not cost the answers about the others.
const LIMIT: Duration = Duration::from_secs(5);
const ALL: Duration = Duration::from_secs(20);

/// Where the programs are. Only a test names other places.
#[derive(Clone, Debug)]
pub struct Disks {
    pub diskutil: PathBuf,
    pub tmutil: PathBuf,
}

impl Default for Disks {
    fn default() -> Self {
        Self {
            diskutil: "/usr/sbin/diskutil".into(),
            tmutil: "/usr/bin/tmutil".into(),
        }
    }
}

/// A volume before anybody looked what it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mounted {
    pub uuid: String,
    pub name: String,
    pub mount_point: String,
    pub device: String,
    /// What `diskutil` has to be asked for. It wants something that is mounted, and of
    /// the system that is only a snapshot.
    asked: String,
    /// Another volume has the same UUID, also if that one is not mounted.
    has_double: bool,
    /// The UUIDs of its snapshots that are mounted themselves, so something uses them.
    used: Vec<String>,
}

impl Disks {
    fn ask(&self, args: &[&str]) -> Result<Vec<u8>, Error> {
        // On a computer without it, this says so in fewer words.
        tool::first(&[&self.diskutil])?;
        Tool::new(&self.diskutil)
            .args(args)
            .limit(LIMIT)
            .run()?
            .success()
    }

    /// The volumes that are mounted now, and what is wrong with the others.
    pub fn volumes(&self) -> Result<(Vec<Mounted>, Problems), Error> {
        mounted(&self.ask(&["list", "-plist"])?)
    }

    pub fn snapshots(&self, volume: &Mounted) -> Result<(Vec<Snapshot>, Problems), Error> {
        held(&self.ask(&["apfs", "listSnapshots", "-plist", &volume.asked])?)
    }

    /// What all volumes hold, one after the other.
    fn all(&self, clock: impl Fn() -> Millis) -> Result<(Vec<Looked>, Problems), Error> {
        let start = Instant::now();
        let (volumes, problems) = self.volumes()?;
        let volumes = volumes.into_iter().map(|volume| {
            let at = clock();
            let held = match start.elapsed() < ALL {
                true => self.snapshots(&volume),
                false => Err(late()),
            };
            (volume, at, held)
        });
        Ok((volumes.collect(), problems))
    }
}

pub fn read(disks: &Disks, clock: impl Fn() -> Millis) -> Snapshots {
    let at = clock();
    let volumes = match disks.all(&clock) {
        Err(e) => Source::without(at, e),
        Ok((all, problems)) => Source::new(at, fitting(all), problems),
    };
    Snapshots {
        now_ms: clock(),
        volumes,
    }
}

fn late() -> Error {
    let message = "the other volumes took all the time that there is, so nobody looked";
    Error::new(ErrorCode::TimedOut, message)
}

type Held = Result<(Vec<Snapshot>, Problems), Error>;
/// A volume, just before anybody looked, and what it holds.
type Looked = (Mounted, Millis, Held);

/// Puts them together, with no more than fits in one document.
fn fitting(all: Vec<Looked>) -> Vec<Volume> {
    let mut room = Room::default();
    let volumes = all.into_iter().map(|(volume, at, held)| {
        let held = held.and_then(|(mut snapshots, mut problems)| {
            sort_snapshots(&mut snapshots);
            let gone = room.fit(&mut snapshots)?;
            if gone > 0 {
                let message = format!("{gone} more do not fit in one document");
                problems.add(Error::new(ErrorCode::MessageTooLarge, message));
            }
            Ok((snapshots, problems))
        });
        Volume {
            uuid: volume.uuid,
            name: volume.name,
            mount_point: volume.mount_point,
            device: volume.device,
            snapshots: match held {
                Ok((snapshots, problems)) => Source::new(at, snapshots, problems),
                Err(e) => Source::failed(at, e),
            },
        }
    });
    volumes.collect()
}

#[derive(Deserialize)]
struct Listing {
    #[serde(rename = "AllDisksAndPartitions")]
    disks: Vec<Disk>,
}

#[derive(Deserialize)]
struct Disk {
    /// Only a disk with APFS has them.
    #[serde(default, rename = "APFSVolumes")]
    volumes: Vec<Entry>,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "DeviceIdentifier")]
    device: String,
    #[serde(rename = "MountPoint")]
    mount_point: Option<String>,
    #[serde(rename = "VolumeName")]
    name: Option<String>,
    #[serde(rename = "VolumeUUID")]
    uuid: Option<String>,
    #[serde(default, rename = "MountedSnapshots")]
    snapshots: Vec<MountedSnapshot>,
}

#[derive(Deserialize)]
struct MountedSnapshot {
    #[serde(rename = "SnapshotBSD")]
    device: Option<String>,
    #[serde(rename = "SnapshotMountPoint")]
    mount_point: Option<String>,
    #[serde(rename = "SnapshotUUID")]
    uuid: Option<String>,
}

/// The mounted APFS volumes in the answer of `diskutil list -plist`, without those
/// that only macOS itself uses.
fn mounted(answer: &[u8]) -> Result<(Vec<Mounted>, Problems), Error> {
    let listing: Listing = plist::read("diskutil", answer)?;
    let entries: Vec<_> = listing.disks.into_iter().flat_map(|d| d.volumes).collect();
    // A mounted snapshot is in the list too, as if it were a volume, with its own UUID
    // in the place of that of the volume.
    let snapshots = entries.iter().flat_map(|entry| &entry.snapshots);
    let snapshots: Vec<_> = snapshots.filter_map(|s| s.device.clone()).collect();
    let volumes = entries.iter().filter(|e| !snapshots.contains(&e.device));
    let uuids: Vec<_> = volumes.filter_map(|entry| entry.uuid.clone()).collect();
    let (mut found, mut problems) = (Vec::new(), Problems::default());
    for entry in entries {
        if snapshots.contains(&entry.device) {
            continue;
        }
        let used = entry.snapshots.iter().filter_map(|s| s.uuid.clone());
        let used = used.collect();
        let mut place = entry.mount_point.map(|at| (at, None));
        if place.is_none() {
            // The system runs from a snapshot, and its volume is not mounted itself. At any
            // other place somebody mounted only a snapshot, to get a file back.
            let mounted = entry.snapshots.into_iter();
            let mut mounted = mounted.filter(|s| s.mount_point.as_deref() == Some("/"));
            place = mounted.find_map(|s| Some((s.mount_point?, Some(s.device?))));
        }
        let Some((mount_point, snapshot)) = place.filter(|(at, _)| matters(at)) else {
            continue;
        };
        let Some(uuid) = entry.uuid.filter(|uuid| is_uuid(uuid)) else {
            let message = format!(
                "diskutil gives no UUID of the volume at {}",
                quoted(&mount_point)
            );
            problems.add(Error::new(ErrorCode::Internal, message));
            continue;
        };
        found.push(Mounted {
            // The UUID stays the same if the devices get other numbers in the meantime.
            asked: snapshot.unwrap_or_else(|| uuid.clone()),
            has_double: uuids.iter().filter(|one| **one == uuid).count() > 1,
            used,
            uuid,
            name: entry.name.unwrap_or_default(),
            mount_point,
            device: entry.device,
        });
    }
    found.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    Ok((found, problems))
}

/// Time Machine leaves out what is below `/System`, except for the files of the users.
fn matters(mount_point: &str) -> bool {
    mount_point == DATA || !mount_point.starts_with("/System/")
}

#[derive(Deserialize)]
struct Answer {
    #[serde(rename = "Snapshots")]
    snapshots: Vec<Value>,
}

#[derive(Deserialize)]
struct One {
    #[serde(rename = "SnapshotName")]
    name: String,
    #[serde(rename = "SnapshotUUID")]
    uuid: String,
    #[serde(rename = "Purgeable")]
    is_purgeable: Option<bool>,
}

/// The answer of `diskutil apfs listSnapshots -plist`. One that cannot be used is a
/// problem, and the others are still there.
fn held(answer: &[u8]) -> Result<(Vec<Snapshot>, Problems), Error> {
    let answer: Answer = plist::read("diskutil", answer)?;
    let mut problems = Problems::default();
    let one = |value| {
        let one = serde_json::from_value::<One>(value).ok();
        one.filter(|one| is_uuid(&one.uuid)).ok_or_else(|| {
            let message = "diskutil tells about a snapshot without a name or UUID";
            Error::new(ErrorCode::Internal, message)
        })
    };
    let all = answer.snapshots.into_iter();
    let all = all.filter_map(|value| problems.keep(one(value)));
    let all = all.map(|one| Snapshot::new(one.uuid, one.name, one.is_purgeable));
    let all = all.collect();
    Ok((all, problems))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SnapshotKind, SourceState};

    const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n";

    fn uuid(number: usize) -> String {
        format!("00000000-0000-4000-8000-{number:012}")
    }

    fn field(name: &str, value: &str) -> String {
        format!("<key>{name}</key><string>{value}</string>")
    }

    fn entry(device: &str, mount_point: Option<&str>, number: usize, mounted: &str) -> String {
        format!(
            "<dict>{}{}{}{}<key>MountedSnapshots</key><array>{mounted}</array></dict>",
            field("DeviceIdentifier", device),
            mount_point.map_or(String::new(), |at| field("MountPoint", at)),
            field("VolumeName", "Example &amp; more"),
            field("VolumeUUID", &uuid(number)),
        )
    }

    fn listing(entries: &[String]) -> Vec<u8> {
        format!(
            "{HEAD}<dict><key>AllDisksAndPartitions</key><array><dict><key>Content</key>\
             <string>GUID_partition_scheme</string></dict><dict><key>APFSVolumes</key><array>{}\
             </array></dict></array></dict>\n</plist>\n",
            entries.concat()
        )
        .into()
    }

    #[test]
    fn a_mounted_snapshot_is_no_volume_of_its_own() {
        let mounted = format!(
            "<dict>{}{}</dict>",
            field("SnapshotBSD", "disk3s1s1"),
            field("SnapshotMountPoint", "/")
        );
        let answer = listing(&[
            entry("disk3s5", Some(DATA), 5, ""),
            entry("disk3s1", None, 1, &mounted),
            entry("disk3s1s1", Some("/"), 9, ""),
            entry("disk3s3", None, 3, ""),
            entry("disk3s6", Some("/System/Volumes/VM"), 6, ""),
            entry("disk5s1", Some("/Volumes/Example"), 7, ""),
        ]);
        let (found, problems) = mounted_of(&answer);
        assert!(problems.is_empty());
        let found: Vec<_> = found
            .iter()
            .map(|v| (&*v.mount_point, &*v.device, &*v.uuid, &*v.asked))
            .collect();
        let [one, five, seven] = [1, 5, 7].map(uuid);
        assert_eq!(
            found,
            [
                ("/", "disk3s1", &*one, "disk3s1s1"),
                (DATA, "disk3s5", &*five, &*five),
                ("/Volumes/Example", "disk5s1", &*seven, &*seven),
            ]
        );
    }

    #[test]
    fn a_volume_of_which_only_a_snapshot_is_mounted_is_not_there() {
        let used = |at: &str| {
            format!(
                "<dict>{}{}{}</dict>",
                field("SnapshotBSD", "disk5s1s1"),
                field("SnapshotMountPoint", at),
                field("SnapshotUUID", &uuid(2))
            )
        };
        let answer = |place| {
            listing(&[
                entry("disk3s5", Some(DATA), 5, ""),
                entry("disk5s1", place, 7, &used("/Volumes/Example/back")),
                entry("disk5s1s1", Some("/Volumes/Example/back"), 9, ""),
                entry("disk6s1", None, 5, ""),
            ])
        };
        let (found, _) = mounted_of(&answer(None));
        assert_eq!(found.len(), 1);
        // Nor is a copy that is not mounted, but nobody can tell them apart.
        assert!(found[0].has_double);
        let (found, _) = mounted_of(&answer(Some("/Volumes/Example")));
        assert_eq!(found[1].used, [uuid(2)]);
        assert!(!found[1].has_double);
    }

    fn mounted_of(answer: &[u8]) -> (Vec<Mounted>, Problems) {
        mounted(answer).unwrap()
    }

    #[test]
    fn a_volume_without_a_uuid_is_a_problem() {
        let answer = listing(&[
            entry("disk3s5", Some(DATA), 5, ""),
            entry("disk5s1", Some("/Volumes/Example"), 7, ""),
        ]);
        let answer = String::from_utf8(answer).unwrap().replace(&uuid(7), "");
        let (found, problems) = mounted_of(answer.as_bytes());
        assert_eq!((found.len(), problems.is_empty()), (1, false));
        assert_eq!(found[0].name, "Example & more");
        // Another answer than expected is not an empty one.
        for answer in ["<dict/>", "<array/>", "<true/>"] {
            assert!(mounted(format!("{HEAD}{answer}</plist>").as_bytes()).is_err());
        }
    }

    fn answer(snapshots: &str) -> Vec<u8> {
        format!("{HEAD}<dict><key>Snapshots</key><array>{snapshots}</array></dict></plist>").into()
    }

    fn snapshot(number: usize, name: &str, more: &str) -> String {
        format!(
            "<dict>{}{}<key>SnapshotXID</key><integer>7</integer>{more}</dict>",
            field("SnapshotName", name),
            field("SnapshotUUID", &uuid(number))
        )
    }

    #[test]
    fn a_snapshot_that_makes_no_sense_makes_the_list_incomplete() {
        let good = snapshot(
            1,
            "com.apple.TimeMachine.2026-01-05-143012.local",
            "<key>Purgeable</key><true/>",
        );
        let (all, problems) = held(&answer(&good)).unwrap();
        assert!(problems.is_empty());
        assert_eq!(all[0].kind, SnapshotKind::TimeMachine);
        assert_eq!(all[0].is_purgeable, Some(true));

        let bad = format!("<dict>{}</dict>", field("SnapshotName", "a"));
        let (all, problems) = held(&answer(&(good + &bad))).unwrap();
        assert_eq!((all.len(), problems.is_empty()), (1, false));
        let (all, problems) = held(&answer(&snapshot(1, "a", ""))).unwrap();
        assert!(problems.is_empty() && all[0].is_purgeable.is_none());
        assert_eq!(held(&answer("")).unwrap().0, []);
        assert!(held(format!("{HEAD}<dict/></plist>").as_bytes()).is_err());
    }

    #[test]
    fn what_does_not_fit_in_one_document_is_counted() {
        let volume = |number| Mounted {
            uuid: uuid(number),
            name: "Example".into(),
            mount_point: "/Volumes/Example".into(),
            device: "disk5s1".into(),
            asked: uuid(number),
            has_double: false,
            used: Vec::new(),
        };
        let many = (0..20_000).map(|n| Snapshot::new(uuid(n), "\u{1}".repeat(20), None));
        let all = [
            (volume(1), 1, Ok((many.collect(), Problems::default()))),
            (volume(2), 1, Err(late())),
        ];
        let volumes = fitting(all.into());
        let shown = volumes[0].snapshots.data().unwrap().len();
        assert_eq!(volumes[0].snapshots.state(), SourceState::Partial);
        let problem = volumes[0].snapshots.problems()[0].error.to_string();
        assert_eq!(
            problem,
            format!("{} more do not fit in one document", 20_000 - shown)
        );
        let volumes = Source::new(1, volumes, Problems::default());
        let all = Snapshots { now_ms: 1, volumes };
        assert!(all.has_failed());
        crate::contract::encode(&all).unwrap();
    }
}
