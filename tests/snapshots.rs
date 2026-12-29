//! `fleet snapshots`: what is on the volumes of a Mac. A script stands for
//! `diskutil`, and gives the answer in a file for each question. Another one stands
//! for `tmutil`. No test makes or removes a snapshot: what the program itself is
//! asked here ends before that.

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
use std::process::Output;
use std::time::{Duration, Instant};

use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::failure::Failure;
use fleet::hands::System;
use fleet::measure::clock;
use fleet::model::{
    Approval, Millis, Operation, OperationReport, Outcome, Proposal, Recovery, SnapshotKind,
    SourceState, StepState, Wish,
};
use fleet::operate::{carry_out, propose, settle};
use fleet::snapshots::{Disks, Snapshots, read};
use fleet::store::Store;
use route::{Two, perform};
use support::{Scratch, empty_store, snapshot};
use terminal::is_no_question;
use world::*;

#[test]
fn other_process() {
    perform();
}

const DATA: &str = "/System/Volumes/Data";

fn uuid(number: usize) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

/// A disk of this computer can come or go while a test looks. So it looks again, a few
/// times, until one whole look is right.
fn again<T>(look: impl Fn() -> T, is_right: impl Fn(&T) -> bool) -> T {
    let mut looks = (0..5).map(|_| look());
    looks
        .find(is_right)
        .expect("five looks, and none was right")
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
             case \"$1 $2\" in list*) name=list ;; *listSnapshots) name=$4 ;; *) . ./change; exit ;; esac\n\
             [ -e \"fail-$name\" ] && {{ cat \"fail-$name\" >&2; exit 1; }}\n\
             [ -e \"hang-$name\" ] && exec sleep 20\ncat \"$name\"\n",
            folder.display()
        );
        for program in ["diskutil", "tmutil"] {
            fs::write(folder.join(program), &script).unwrap();
            chmod(&folder.join(program), 0o755);
        }
        let stand = Self { folder };
        stand.mount(&[("disk3s5", DATA, 5), ("disk5s1", "/Volumes/Example", 7)]);
        stand.hold(5, &[]);
        stand.hold(7, &[]);
        stand.set("change", "exit 9");
        stand
    }

    fn disks(&self) -> Disks {
        Disks {
            diskutil: self.folder.join("diskutil"),
            tmutil: self.folder.join("tmutil"),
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
    let is_mac = cfg!(target_os = "macos");
    let look = || {
        let [text, json] = [&["snapshots"][..], &["snapshots", "--json"]].map(|a| world.fleet(a));
        let all: Snapshots = decode(&json.stdout).unwrap();
        (text, json, all)
    };
    let count = |all: &Snapshots, at: &str| {
        let volumes = all.volumes.data().into_iter().flatten();
        volumes.filter(|v| v.mount_point == at).count()
    };
    // While a Mac is very busy, `diskutil` can leave out where a volume is mounted.
    let is_there = |all: &Snapshots| count(all, "/") > 0 && count(all, DATA) > 0;
    let (text, json, all) = again(look, |(text, json, all)| {
        text.status == json.status && (!is_mac || is_there(all))
    });
    let text = stdout(&text);
    if is_mac {
        // Not a snapshot that it runs from, and not twice.
        assert_eq!((count(&all, "/"), count(&all, DATA)), (1, 1), "{text}");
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
    let look = || {
        let there = two.fleet(&two.desk, &["snapshots", "--target", "laptop", "--json"]);
        let here = two.laptop.fleet(&["snapshots", "--json"]);
        [there, here].map(|out| decode::<Snapshots>(&out.stdout).unwrap())
    };
    // Snapshots can come and go in the meantime.
    let volumes = |all: &Snapshots| {
        let all = all.volumes.data().into_iter().flatten();
        all.map(|v| (v.uuid.clone(), v.mount_point.clone()))
            .collect::<Vec<_>>()
    };
    again(look, |[there, here]| {
        volumes(there) == volumes(here)
            && there.volumes.state() == here.volumes.state()
            && (cfg!(target_os = "linux") || !volumes(here).is_empty())
    });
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

const OLD: (usize, &str) = (1, "com.apple.TimeMachine.2026-01-05-143012.local");
const NEW: (usize, &str) = (2, "com.apple.TimeMachine.2026-01-05-153040.local");
const UPDATE: (usize, &str) = (3, "com.apple.os.update-0123ABCD");
/// Too long ago for anything to be still going on.
const LONG: Millis = 60 * 60_000;

/// A Mac with two snapshots of Time Machine and one of an update on the volume of the
/// users, and a store for the plans.
struct Mac {
    stand: Stand,
    store: Store,
    _scratch: Scratch,
    _world: World,
}

impl Mac {
    fn new() -> Self {
        let world = World::new();
        let stand = Stand::new(&world);
        stand.hold(5, &[OLD, NEW, UPDATE]);
        let (scratch, _, store) = empty_store();
        Self {
            stand,
            store,
            _scratch: scratch,
            _world: world,
        }
    }

    fn hands(&self) -> System<'_> {
        let mut hands = System::new(None, self.store.path());
        hands.disks = self.stand.disks();
        hands
    }

    fn propose(&self, wish: &Wish) -> Proposal {
        propose(&self.store, &self.hands(), wish, &clock, &mut |_| Ok(())).unwrap()
    }

    fn planned(&self, wish: &Wish) -> Operation {
        self.propose(wish).operation.unwrap()
    }

    fn approved(&self, operation: &Operation) -> OperationReport {
        let approval = Approval::confirmed(operation, clock());
        let hands = self.hands();
        carry_out(&self.store, &hands, &approval, &clock, &mut |_| ()).unwrap()
    }

    fn settled(&self, operation: &Operation, passed: Millis) -> OperationReport {
        let later = || clock() + passed;
        settle(&self.store, &self.hands(), &operation.run, &later).unwrap()
    }

    /// While something is removed, the volume gets these, and then the program ends
    /// like this.
    fn on_change(&self, left: &[(usize, &str)], end: &str) {
        let (volume, kept) = (uuid(5), self.stand.folder.join("kept"));
        let now = self.stand.folder.join(&volume);
        fs::rename(&now, &kept).unwrap();
        self.stand.hold(5, left);
        fs::rename(&now, self.stand.folder.join("after")).unwrap();
        fs::rename(&kept, &now).unwrap();
        self.stand
            .set("change", &format!("mv after {volume}\n{end}"));
    }

    /// What was asked for besides looking.
    fn changes(&self) -> Vec<String> {
        let calls = fs::read_to_string(self.stand.folder.join("calls")).unwrap();
        let calls = calls.lines().filter(|line| !line.contains("-plist"));
        calls.map(str::to_owned).collect()
    }
}

fn delete(numbers: &[usize]) -> Wish {
    Wish::DeleteSnapshots {
        snapshots: numbers.iter().map(|number| uuid(*number)).collect(),
    }
}

const FREE: Wish = Wish::ThinSnapshots { bytes: 20 << 30 };

/// The state of the only step, and the code of its error.
fn step(report: &OperationReport) -> (StepState, Option<ErrorCode>) {
    let [step] = &report.course.as_ref().unwrap().steps[..] else {
        panic!("{report:?}")
    };
    (step.state, step.error.as_ref().map(|e| e.code))
}

fn gone(report: &OperationReport) -> &[String] {
    &report.course.as_ref().unwrap().steps[0].gone
}

const OUTDATED: (StepState, Option<ErrorCode>) =
    (StepState::Blocked, Some(ErrorCode::OutdatedPlan));

#[test]
fn exactly_the_named_snapshot_is_removed_and_that_is_read_back() {
    let mac = Mac::new();
    let operation = mac.planned(&delete(&[1]));
    assert_eq!(operation.body.recovery, Recovery::Irreversible);
    assert!(mac.changes().is_empty());
    mac.on_change(&[NEW, UPDATE], "exit 0");
    let done = mac.approved(&operation);
    assert_eq!((done.outcome, step(&done).1), (Outcome::Done, None));
    let expected = format!("apfs deleteSnapshot disk3s5 -uuid {} -wait", uuid(1));
    assert_eq!(mac.changes(), [expected]);
    // Asking again does nothing again.
    assert_eq!(mac.approved(&operation), done);
    assert_eq!(mac.changes().len(), 1);
}

#[test]
fn nothing_is_removed_without_a_yes() {
    let mac = Mac::new();
    for wish in [delete(&[1]), FREE] {
        let operation = mac.planned(&wish);
        let approval = Approval::new(&operation, clock());
        let result = carry_out(&mac.store, &mac.hands(), &approval, &clock, &mut |_| ());
        assert_eq!(result.unwrap_err().code, ErrorCode::ApprovalRequired);
    }
    assert!(mac.changes().is_empty());
}

#[test]
fn an_update_snapshot_is_refused() {
    let mac = Mac::new();
    mac.stand.hold(7, &[(4, "com.example.backup")]);
    let proposal = mac.propose(&delete(&[3, 4, 9]));
    assert_eq!(proposal.operation, None);
    let codes: Vec<_> = proposal.refused.iter().map(|r| r.error.code).collect();
    let no = ErrorCode::NotPermitted;
    assert_eq!(codes, [no, no, ErrorCode::InvalidValue]);
}

/// The disk is the same one for `diskutil`, and still another volume.
#[test]
fn another_volume_at_the_same_mount_point_blocks() {
    let mac = Mac::new();
    let plans = [delete(&[1]), FREE].map(|wish| mac.planned(&wish));
    mac.stand.mount(&[("disk3s5", DATA, 8)]);
    mac.stand.hold(8, &[OLD, NEW]);
    for operation in &plans {
        assert_eq!(step(&mac.approved(operation)), OUTDATED);
    }
    assert!(mac.changes().is_empty());
}

#[test]
fn a_volume_at_another_place_or_twice_blocks() {
    let mac = Mac::new();
    let plans = [1, 2, 1].map(|number| mac.planned(&delete(&[number])));
    let twice = [("disk3s5", DATA, 5), ("disk9s1", "/Volumes/Example", 5)];
    let blocked = (StepState::Blocked, Some(ErrorCode::NameConflict));
    for (volumes, expected) in [
        (&[("disk4s5", DATA, 5)][..], OUTDATED),
        (&[("disk3s5", "/Volumes/Example", 5)], OUTDATED),
        (&twice, blocked),
    ]
    .into_iter()
    .zip(&plans)
    .map(|((volumes, expected), plan)| (volumes, (plan, expected)))
    {
        mac.stand.mount(volumes);
        assert_eq!(step(&mac.approved(expected.0)), expected.1);
    }
    assert!(mac.changes().is_empty());
}

#[test]
fn a_mounted_snapshot_and_a_copy_that_is_not_mounted_block_too() {
    let used = format!(
        "<key>MountedSnapshots</key><array><dict><key>SnapshotBSD</key><string>disk3s5s1</string>\
         <key>SnapshotMountPoint</key><string>/Volumes/Example/back</string><key>SnapshotUUID</key>\
         <string>{}</string></dict></array></dict>",
        uuid(1)
    );
    let copy = format!(
        "</dict><dict><key>DeviceIdentifier</key><string>disk9s1</string><key>VolumeUUID</key>\
         <string>{}</string></dict>",
        uuid(5)
    );
    for (more, code) in [
        (used, ErrorCode::NotPermitted),
        (copy, ErrorCode::NameConflict),
    ] {
        let mac = Mac::new();
        let operation = mac.planned(&delete(&[1]));
        let list = fs::read_to_string(mac.stand.folder.join("list")).unwrap();
        mac.stand.set("list", &list.replacen("</dict>", &more, 1));
        assert_eq!(
            step(&mac.approved(&operation)),
            (StepState::Blocked, Some(code))
        );
        assert!(mac.changes().is_empty());
        // And nobody is asked for a yes if it is so already.
        let refused =
            |wish: &Wish| match propose(&mac.store, &mac.hands(), wish, &clock, &mut |_| Ok(())) {
                Ok(proposal) => {
                    let first = proposal.refused.first();
                    first.map(|refused| refused.error.code)
                }
                Err(e) => Some(e.code),
            };
        assert_eq!(refused(&delete(&[1])), Some(code));
        let is_double = code == ErrorCode::NameConflict;
        assert_eq!(refused(&FREE), is_double.then_some(code));
    }
}

#[test]
fn a_snapshot_with_the_same_name_and_another_uuid_blocks() {
    let mac = Mac::new();
    let operation = mac.planned(&delete(&[1]));
    mac.stand.hold(5, &[(6, OLD.1), NEW]);
    assert_eq!(step(&mac.approved(&operation)), OUTDATED);
    assert!(mac.changes().is_empty());
}

#[test]
fn a_snapshot_that_is_gone_already_is_left_at_that() {
    let mac = Mac::new();
    let operation = mac.planned(&delete(&[1]));
    mac.stand.hold(5, &[NEW]);
    let done = mac.approved(&operation);
    assert_eq!(step(&done), (StepState::Already, None));
    assert!(mac.changes().is_empty());
}

#[test]
fn a_volume_that_is_gone_is_not_done() {
    let mac = Mac::new();
    let [before, during] = [1, 2].map(|number| mac.planned(&delete(&[number])));
    let there = fs::read_to_string(mac.stand.folder.join("list")).unwrap();
    mac.stand.mount(&[]);
    assert_eq!(step(&mac.approved(&before)), OUTDATED);
    // Or it goes away while the snapshot is removed.
    fs::rename(
        mac.stand.folder.join("list"),
        mac.stand.folder.join("empty"),
    )
    .unwrap();
    mac.stand.set("list", &there);
    mac.stand.set("change", "mv empty list");
    let unknown = (StepState::Unknown, Some(ErrorCode::Unreadable));
    assert_eq!(step(&mac.approved(&during)), unknown);
    // Back again, it still holds the snapshot.
    mac.stand.set("list", &there);
    assert_eq!(step(&mac.settled(&during, LONG)).0, StepState::Failed);
}

#[test]
fn an_incomplete_list_is_unknown_and_not_done() {
    let mac = Mac::new();
    let plans = [delete(&[1]), FREE].map(|wish| mac.planned(&wish));
    for operation in &plans {
        mac.stand.hold(5, &[OLD, NEW]);
        // The snapshot is not in it, but one entry says nothing about itself.
        let broken = "<dict><key>Snapshots</key><array><dict/></array></dict>";
        mac.stand.list("after", broken);
        let change = format!("mv after {}", uuid(5));
        mac.stand.set("change", &change);
        let report = mac.approved(operation);
        assert_eq!(step(&report).0, StepState::Unknown, "{report:?}");
        // And before the step nobody can say that it is still the same.
        let next = mac.approved(&{
            let now = mac.stand.folder.join(uuid(5));
            let bad = fs::read(&now).unwrap();
            mac.stand.hold(5, &[OLD, NEW]);
            let next = mac.planned(&FREE);
            fs::write(now, bad).unwrap();
            next
        });
        assert_eq!(step(&next).0, StepState::Blocked);
    }
    assert_eq!(mac.changes().len(), 2);
}

#[test]
fn a_program_that_says_fine_while_the_snapshot_is_still_there_has_failed() {
    let mac = Mac::new();
    let operation = mac.planned(&delete(&[1]));
    mac.stand.set("change", "echo Finished; exit 0");
    let failed = (StepState::Failed, Some(ErrorCode::Internal));
    assert_eq!(step(&mac.approved(&operation)), failed);
}

#[test]
fn a_refusal_of_macos_has_failed_and_says_what_a_person_can_do() {
    let mac = Mac::new();
    let refusal = "echo 'Ownership of the affected disks is required' >&2; exit 1";
    mac.stand.set("change", refusal);
    let by_hand = [
        format!(
            "/usr/sbin/diskutil apfs deleteSnapshot disk3s5 -uuid {}",
            uuid(1)
        ),
        format!(
            "/usr/bin/tmutil thinlocalsnapshots {DATA} {} 4",
            20u64 << 30
        ),
    ];
    for (wish, by_hand) in [delete(&[1]), FREE].iter().zip(by_hand) {
        let report = mac.approved(&mac.planned(wish));
        assert_eq!(step(&report).0, StepState::Failed);
        let why = report.error().unwrap().to_string();
        assert!(why.contains(&by_hand), "{why}");
        assert!(why.contains("Ownership of the affected"), "{why}");
        assert!(gone(&report).is_empty());
    }
}

#[test]
fn a_program_that_was_killed_can_still_be_at_it() {
    let mac = Mac::new();
    let operation = mac.planned(&delete(&[1]));
    mac.stand.set("change", "kill -9 $$");
    let unknown = (StepState::Unknown, Some(ErrorCode::Interrupted));
    assert_eq!(step(&mac.approved(&operation)), unknown);
    mac.stand.hold(5, &[NEW, UPDATE]);
    assert_eq!(step(&mac.settled(&operation, 0)), (StepState::Done, None));
}

#[test]
fn free_says_which_ones_macos_chose() {
    let mac = Mac::new();
    let operation = mac.planned(&FREE);
    // All that can go, and nothing of an update.
    let plan = serde_json::to_value(&operation.body.steps[0]).unwrap();
    let named = plan["thin-snapshots"]["snapshots"].as_array().unwrap();
    let named: Vec<_> = named.iter().map(|one| one["uuid"].as_str()).collect();
    assert_eq!(named, [Some(&uuid(2)[..]), Some(&uuid(1)[..])]);
    mac.on_change(&[NEW, UPDATE], "exit 0");
    let done = mac.approved(&operation);
    assert_eq!(done.outcome, Outcome::Done);
    assert_eq!(gone(&done), [uuid(1)]);
    let expected = format!("thinlocalsnapshots {DATA} {} 4", 20u64 << 30);
    assert_eq!(mac.changes(), [expected]);
}

#[test]
fn free_is_done_if_macos_found_that_none_had_to_go() {
    let mac = Mac::new();
    mac.stand.set("change", "exit 0");
    let done = mac.approved(&mac.planned(&FREE));
    assert_eq!((done.outcome, gone(&done).len()), (Outcome::Done, 0));
}

/// Then nobody saw whether macOS wanted to remove more.
#[test]
fn free_that_was_cut_off_is_only_done_if_all_are_gone() {
    let mac = Mac::new();
    let operation = mac.planned(&FREE);
    mac.on_change(&[NEW], "kill -9 $$");
    let report = mac.approved(&operation);
    assert_eq!(step(&report).0, StepState::Unknown);
    assert_eq!(gone(&report), [uuid(1)]);
    assert_eq!(step(&mac.settled(&operation, LONG)).0, StepState::Failed);
    assert_eq!(mac.settled(&operation, LONG).outcome, Outcome::Partly);
    mac.stand.hold(5, &[]);
    let known = mac.settled(&operation, LONG);
    assert_eq!((step(&known).0, gone(&known).len()), (StepState::Done, 2));
}

#[test]
fn free_that_failed_after_it_removed_one_is_done_in_part() {
    let mac = Mac::new();
    let operation = mac.planned(&FREE);
    mac.on_change(&[NEW], "echo broke >&2; exit 1");
    let report = mac.approved(&operation);
    assert_eq!(
        step(&report),
        (StepState::Failed, Some(ErrorCode::Internal))
    );
    assert_eq!((report.outcome, gone(&report).len()), (Outcome::Partly, 1));
    let why = report.error().unwrap().to_string();
    assert!(
        why.contains("ended this with error 1") && why.contains("broke"),
        "{why}"
    );
}

#[test]
fn what_is_gone_later_is_written_down_also_if_the_state_stays() {
    let later = (6, "com.apple.TimeMachine.2026-01-05-163040.local");
    for (end, state) in [
        ("kill -9 $$", StepState::Unknown),
        ("exit 1", StepState::Failed),
    ] {
        let mac = Mac::new();
        mac.stand.hold(5, &[OLD, NEW, later]);
        let operation = mac.planned(&FREE);
        mac.on_change(&[NEW, later], end);
        let first = mac.approved(&operation);
        assert_eq!((step(&first).0, gone(&first).len()), (state, 1));
        mac.stand.hold(5, &[later]);
        let known = mac.settled(&operation, 0);
        assert_eq!((step(&known).0, gone(&known).len()), (state, 2));
        // The moment of the first look stays, or it would never end.
        let moment = |report: &OperationReport| report.course.as_ref().unwrap().steps[0].at_ms;
        assert_eq!(moment(&known), moment(&first));
        // And a list that cannot be read takes nothing back.
        mac.stand.mount(&[]);
        assert_eq!(gone(&mac.settled(&operation, 0)).len(), 2);
    }
}

#[test]
fn free_that_ended_well_is_not_failed_because_the_list_was_not_there_for_a_moment() {
    let mac = Mac::new();
    let operation = mac.planned(&FREE);
    let there = fs::read_to_string(mac.stand.folder.join("list")).unwrap();
    mac.stand.set("change", "echo nothing to do; echo >list");
    let report = mac.approved(&operation);
    assert_eq!(step(&report).0, StepState::Unknown);
    mac.stand.set("list", &there);
    let known = mac.settled(&operation, LONG);
    assert_eq!((step(&known).0, gone(&known).len()), (StepState::Done, 0));
    let said = &known.course.unwrap().steps[0].said;
    assert_eq!(said.as_deref(), Some("nothing to do"));
}

/// Fleet stops a program that says too much, but macOS can still go on.
#[test]
fn free_that_said_too_much_is_not_over_yet() {
    let mac = Mac::new();
    let operation = mac.planned(&FREE);
    mac.stand.set("change", "head -c 5000000 /dev/zero");
    let report = mac.approved(&operation);
    let told = (StepState::Unknown, Some(ErrorCode::MessageTooLarge));
    assert_eq!(step(&report), told);
    assert_eq!(step(&mac.settled(&operation, LONG)).0, StepState::Failed);
}

#[test]
fn free_tells_an_error_also_if_it_ended_well() {
    let mac = Mac::new();
    let operation = mac.planned(&FREE);
    mac.stand
        .set("change", "echo Thinned:; echo not permitted >&2");
    let course = mac.approved(&operation).course.unwrap();
    let said = course.steps[0].said.as_deref();
    assert_eq!(said, Some("not permitted\nThinned:"));
}

#[test]
fn free_names_the_list_and_blocks_if_it_got_longer() {
    let mac = Mac::new();
    let [longer, shorter, empty] = [(); 3].map(|()| mac.planned(&FREE));
    mac.stand.set("change", "exit 0");
    let later = (6, "com.apple.TimeMachine.2026-01-05-163040.local");
    mac.stand.hold(5, &[OLD, NEW, later]);
    assert_eq!(step(&mac.approved(&longer)), OUTDATED);
    // The person agreed to lose the ones that are left.
    mac.stand.hold(5, &[NEW]);
    assert_eq!(step(&mac.approved(&shorter)).0, StepState::Done);
    mac.stand.hold(5, &[UPDATE]);
    assert_eq!(step(&mac.approved(&empty)).0, StepState::Already);
    assert_eq!(mac.changes().len(), 1);
    let nothing = mac.propose(&FREE);
    assert_eq!((nothing.operation, nothing.refused.len()), (None, 1));
}

#[test]
fn without_the_programs_of_a_mac_it_is_not_installed() {
    let mac = Mac::new();
    let code = |wish: &Wish| {
        let result = propose(&mac.store, &mac.hands(), wish, &clock, &mut |_| Ok(()));
        result.unwrap_err().code
    };
    fs::remove_file(mac.stand.disks().tmutil).unwrap();
    assert_eq!(code(&FREE), ErrorCode::NotInstalled);
    fs::remove_file(mac.stand.disks().diskutil).unwrap();
    assert_eq!(code(&FREE), ErrorCode::NotInstalled);
    assert_eq!(code(&delete(&[1])), ErrorCode::NotInstalled);
}

/// Nothing here can remove anything: no volume has this UUID, and the rest is no
/// command.
#[test]
fn what_is_no_snapshot_or_no_size_is_refused() {
    let world = World::new();
    if cfg!(target_os = "macos") {
        let one = uuid(1);
        let args = ["snapshots", "delete", &one, "--dry-run", "--json"];
        let look = || {
            let out = world.fleet(&args);
            (decode::<Proposal>(&out.stdout), out)
        };
        let (proposal, out) = again(look, |(proposal, _)| proposal.is_ok());
        let proposal = proposal.unwrap();
        assert_eq!((proposal.operation, proposal.refused.len()), (None, 1));
        assert!(!out.status.success());
        let args = ["snapshots", "delete", &one, "--review", "--json"];
        let is_read = |out: &Output| out.stdout.windows(9).any(|part| part == b"\"refused\"");
        is_no_question(&again(|| world.fleet(&args), is_read));
    } else {
        for how in ["--dry-run", "--review"] {
            let args = ["snapshots", "delete", &uuid(1), how, "--json"];
            let Failure { error, .. } = decode(&world.fleet(&args).stdout).unwrap();
            assert_eq!(error.code, ErrorCode::NotInstalled);
        }
    }
    for args in [
        &["snapshots", "delete", "--dry-run"][..],
        &["snapshots", "free", "--dry-run"],
        &["snapshots", "free", "20", "--dry-run"],
        &["snapshots", "free", "1GB", "2GB", "--dry-run"],
        &["snapshots", "--dry-run"],
        &["snapshots", "--review"],
        &["snapshots", "delete", &uuid(1), "--dry-run", "--review"],
    ] {
        assert_eq!(world.error(args).0, ErrorCode::Usage, "{args:?}");
    }
}

#[test]
fn a_pairing_without_these_changes_is_refused() {
    let two = Two::new();
    two.pair();
    let file = two.laptop.root().join("pairing.json");
    let text = fs::read_to_string(&file).unwrap();
    let old = text.replace(r#","delete-snapshots","thin-snapshots""#, "");
    assert_ne!(old, text);
    fs::write(&file, old).unwrap();
    let one = uuid(1);
    for change in [["delete", &one], ["free", "1MB"]] {
        let args = [
            &["snapshots"][..],
            &change,
            &["--target", "laptop", "--dry-run"],
        ]
        .concat();
        let (code, _) = two.desk.error(&args);
        assert_eq!(code, ErrorCode::NotPermitted, "{args:?}");
    }
}
