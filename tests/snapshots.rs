//! `fleet snapshots`: what is on the volumes of a Mac. A script stands for
//! `diskutil`, and gives the answer in a file for each question. No test makes or
//! removes a snapshot.

#[allow(dead_code)]
#[path = "support/route.rs"]
mod route;
#[allow(dead_code)]
mod support;
#[allow(dead_code)]
#[path = "support/talk.rs"]
mod talk;
#[allow(dead_code)]
#[path = "support/terminal.rs"]
mod terminal;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::measure::clock;
use fleet::model::{SnapshotKind, SourceState};
use fleet::snapshots::{Disks, Snapshots, read};
use route::{Two, perform};
use support::snapshot;
use world::*;

#[test]
fn other_process() {
    perform();
}

const DATA: &str = "/System/Volumes/Data";

fn uuid(number: usize) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

/// The stand-in, and the folder with its answers.
struct Stand {
    folder: PathBuf,
}

impl Stand {
    /// The volume of the users and another disk, both without snapshots.
    fn new(world: &World) -> Self {
        let folder = world.path("disks");
        fs::create_dir(&folder).unwrap();
        let script = format!(
            "#!/bin/sh\ncd '{}' || exit 9\necho \"$*\" >>calls\n\
             case $1 in list) name=list ;; *) name=$4 ;; esac\n\
             [ -e \"fail-$name\" ] && {{ cat \"fail-$name\" >&2; exit 1; }}\n\
             [ -e \"hang-$name\" ] && exec sleep 20\ncat \"$name\"\n",
            folder.display()
        );
        fs::write(folder.join("diskutil"), script).unwrap();
        chmod(&folder.join("diskutil"), 0o755);
        let stand = Self { folder };
        stand.mount(&[("disk3s5", DATA, 5), ("disk5s1", "/Volumes/Example", 7)]);
        stand.hold(5, &[]);
        stand.hold(7, &[]);
        stand
    }

    fn disks(&self) -> Disks {
        Disks {
            diskutil: self.folder.join("diskutil"),
        }
    }

    fn set(&self, name: &str, text: &str) {
        fs::write(self.folder.join(name), text).unwrap();
    }

    fn list(&self, name: &str, body: &str) {
        let text = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n{body}\n</plist>\n"
        );
        self.set(name, &text);
    }

    fn mount(&self, volumes: &[(&str, &str, usize)]) {
        let volumes = volumes.iter().map(|(device, at, number)| {
            format!(
                "<dict><key>DeviceIdentifier</key><string>{device}</string><key>MountPoint</key>\
                 <string>{at}</string><key>VolumeName</key><string>Example</string>\
                 <key>VolumeUUID</key><string>{}</string></dict>",
                uuid(*number)
            )
        });
        let volumes: String = volumes.collect();
        let body = format!(
            "<dict><key>AllDisksAndPartitions</key><array><dict><key>APFSVolumes</key>\
             <array>{volumes}</array></dict></array></dict>"
        );
        self.list("list", &body);
    }

    /// The snapshots of this volume, each with the number of its UUID and its name.
    fn hold(&self, volume: usize, snapshots: &[(usize, &str)]) {
        let snapshots = snapshots.iter().map(|(number, name)| {
            format!(
                "<dict><key>SnapshotName</key><string>{name}</string><key>SnapshotUUID</key>\
                 <string>{}</string><key>Purgeable</key><true/></dict>",
                uuid(*number)
            )
        });
        let snapshots: String = snapshots.collect();
        let body = format!("<dict><key>Snapshots</key><array>{snapshots}</array></dict>");
        self.list(&uuid(volume), &body);
    }
}

#[test]
fn each_volume_has_its_own_answer() {
    let world = World::new();
    let stand = Stand::new(&world);
    let time_machine = "com.apple.TimeMachine.2026-01-05-143012.local";
    stand.hold(5, &[(1, "com.example.backup"), (2, time_machine)]);
    stand.set(&format!("fail-{}", uuid(7)), "no permission");
    let all = read(&stand.disks(), clock);
    assert_eq!(all.volumes.state(), SourceState::Complete);
    let [data, other] = &all.volumes.data().unwrap()[..] else {
        panic!("{all:?}")
    };
    let kinds: Vec<_> = data
        .snapshots
        .data()
        .unwrap()
        .iter()
        .map(|s| s.kind)
        .collect();
    assert_eq!(kinds, [SnapshotKind::TimeMachine, SnapshotKind::Other]);
    // Not being allowed to look is not an empty list.
    assert_eq!(other.snapshots.state(), SourceState::Failed);
    let why = other.snapshots.problems()[0].error.to_string();
    assert!(why.contains("no permission"), "{why}");
    assert!(all.has_failed());
    let calls = fs::read_to_string(stand.folder.join("calls")).unwrap();
    let asked = |volume| format!("apfs listSnapshots -plist {}\n", uuid(volume));
    assert_eq!(calls, format!("list -plist\n{}{}", asked(5), asked(7)));
}

#[test]
fn a_list_of_volumes_that_cannot_be_read_is_not_a_computer_without_volumes() {
    let world = World::new();
    let stand = Stand::new(&world);
    for (answer, code) in [("", ErrorCode::Internal), ("{}", ErrorCode::Internal)] {
        stand.set("list", answer);
        let all = read(&stand.disks(), clock);
        assert_eq!(all.volumes.state(), SourceState::Failed);
        assert_eq!(all.volumes.problems()[0].error.code, code);
    }
    stand.set("fail-list", "it broke");
    assert!(read(&stand.disks(), clock).has_failed());
    // Without the program there is nothing to read, as on Linux.
    fs::remove_file(stand.disks().diskutil).unwrap();
    let all = read(&stand.disks(), clock);
    assert_eq!(all.volumes.state(), SourceState::Absent);
    let code = all.volumes.problems()[0].error.code;
    assert_eq!((code, all.has_failed()), (ErrorCode::NotInstalled, false));
}

#[test]
fn a_disk_that_hangs_does_not_cost_the_answer_about_the_others() {
    let world = World::new();
    let stand = Stand::new(&world);
    stand.set(&format!("hang-{}", uuid(5)), "");
    let start = Instant::now();
    let all = read(&stand.disks(), clock);
    assert!(start.elapsed() < Duration::from_secs(12));
    let states = all.volumes.data().unwrap().iter();
    let states: Vec<_> = states.map(|v| v.snapshots.state()).collect();
    assert_eq!(states, [SourceState::Failed, SourceState::Complete]);
}

#[test]
fn it_shows_the_volumes_of_a_mac_and_stores_nothing() {
    let world = World::new();
    let before = snapshot(&world.path(""));
    let (text, json) = world.both(&["snapshots"]);
    let all: Snapshots = decode(&json.stdout).unwrap();
    if cfg!(target_os = "macos") {
        let volumes = all.volumes.data().unwrap();
        // Not a snapshot that it runs from, and not twice.
        let count = |at: &str| volumes.iter().filter(|v| v.mount_point == at).count();
        assert_eq!((count("/"), count(DATA)), (1, 1), "{text}");
        assert!(text.contains(DATA), "{text}");
    } else {
        assert_eq!(json.status.code(), Some(0));
        assert_eq!(all.volumes.state(), SourceState::Absent);
        let code = all.volumes.problems()[0].error.code;
        assert_eq!(code, ErrorCode::NotInstalled);
        assert!(text.contains("Volumes: not on this computer"), "{text}");
    }
    assert_eq!(snapshot(&world.path("")), before);
    assert_eq!(world.error(&["snapshots", "x"]).0, ErrorCode::Usage);
}

#[test]
fn another_computer_answers_the_same() {
    let two = Two::new();
    two.pair();
    let out = two.fleet(&two.desk, &["snapshots", "--target", "laptop", "--json"]);
    let there: Snapshots = decode(&out.stdout).unwrap();
    let here = two.laptop.fleet(&["snapshots", "--json"]);
    let here: Snapshots = decode(&here.stdout).unwrap();
    // Snapshots can come and go in the meantime, but the volumes stay.
    let volumes = |all: &Snapshots| {
        let all = all.volumes.data().into_iter().flatten();
        all.map(|v| (v.uuid.clone(), v.mount_point.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(volumes(&there), volumes(&here));
    assert_eq!(there.volumes.state(), here.volumes.state());
}

/// The names of the fields that a client can count on.
#[test]
fn clients_can_rely_on_this_document() {
    let promised = include_bytes!("client/snapshots.json");
    let all: Snapshots = decode(promised).unwrap();
    // Nothing is missing in it, because it is exactly what Fleet would write.
    let written = fleet::contract::encode(&all).unwrap();
    let [written, promised] = [&written[..], promised]
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap());
    assert_eq!(written, promised);
}
