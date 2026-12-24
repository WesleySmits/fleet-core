//! Removes snapshots of Time Machine. Nobody can put one back, so each look here
//! is about one volume by its UUID, and a list that is not complete decides nothing.

use std::time::Duration;

use super::{DATA, Disks, Mounted};
use crate::error::{Error, ErrorCode, quoted};
use crate::hands::outdated;
use crate::measure::clock;
use crate::model::{
    MAX_FREED, MAX_STEPS, NamedSnapshot, Refused, SNAPSHOT_MS, Snapshot, SnapshotKind,
    SnapshotTask, Task, ThinTask, VolumeAt, is_uuid, sort_snapshots,
};
use crate::operate::{After, Found, Ready};
use crate::tool::{self, Tool};

/// How hard macOS tries, from 1 to 4. A person asked for the room and saw all that
/// can go for it.
const URGENCY: &str = "4";

/// What `diskutil` gets to remove exactly this one. `tmutil deletelocalsnapshots`
/// would go by the date, and remove those of all volumes.
fn delete_args(task: &SnapshotTask) -> [&str; 6] {
    let device = &task.volume.device;
    // Without the last one it can end before the snapshot is gone.
    [
        "apfs",
        "deleteSnapshot",
        device,
        "-uuid",
        &task.uuid,
        "-wait",
    ]
}

fn thin_args(task: &ThinTask) -> [String; 4] {
    [
        "thinlocalsnapshots".into(),
        task.volume.mount_point.clone(),
        task.bytes.to_string(),
        URGENCY.into(),
    ]
}

fn at(volume: &Mounted) -> VolumeAt {
    VolumeAt {
        uuid: volume.uuid.clone(),
        mount_point: volume.mount_point.clone(),
        device: volume.device.clone(),
    }
}

fn of_time_machine(all: &[Snapshot]) -> Vec<NamedSnapshot> {
    let all = all.iter().filter(|s| s.kind == SnapshotKind::TimeMachine);
    let named = all.map(|s| NamedSnapshot {
        uuid: s.uuid.clone(),
        name: s.name.clone(),
    });
    named.collect()
}

impl Disks {
    /// All snapshots of this volume, or an error if any of them could not be read.
    fn complete(&self, volume: &Mounted) -> Result<Vec<Snapshot>, Error> {
        let (mut all, problems) = self.snapshots(volume)?;
        if !problems.is_empty() {
            let message = format!(
                "not everything on the volume at {} could be read",
                quoted(&volume.mount_point)
            );
            return Err(Error::new(ErrorCode::Unreadable, message));
        }
        sort_snapshots(&mut all);
        Ok(all)
    }

    /// The volume with this UUID. A copy of a disk can have the same one, and then
    /// nobody can tell whose snapshots `diskutil` shows.
    fn only(&self, uuid: &str) -> Result<Option<Mounted>, Error> {
        let mut volumes = self.volumes()?.0.into_iter();
        match volumes.find(|volume| volume.uuid == uuid) {
            Some(volume) => not_double(&volume).map(|()| Some(volume)),
            None => Ok(None),
        }
    }

    /// The volume of a plan, still at its place.
    fn same(&self, planned: &VolumeAt) -> Result<Mounted, Error> {
        let volume = self.only(&planned.uuid)?;
        volume
            .filter(|volume| at(volume) == *planned)
            .ok_or_else(|| {
                outdated(
                    "this volume is not there any more, or not where it was when this was planned",
                )
            })
    }

    /// What the volume of a plan holds now, wherever it is. One that is not there says
    /// nothing about its snapshots.
    fn held_by(&self, planned: &VolumeAt) -> Result<Vec<Snapshot>, Error> {
        let volume = self.only(&planned.uuid)?.ok_or_else(|| {
            let message = format!(
                "the volume that was at {} is not mounted, so nobody can tell what is on it",
                quoted(&planned.mount_point)
            );
            Error::new(ErrorCode::Unreadable, message)
        })?;
        self.complete(&volume)
    }

    pub(crate) fn find(&self, wanted: &[String]) -> Result<Found, Error> {
        if !(1..=MAX_STEPS).contains(&wanted.len()) {
            let message = format!("name at least one snapshot, and at most {MAX_STEPS}");
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        let (volumes, problems) = self.all(clock)?;
        let mut is_whole = problems.is_empty();
        let mut all = Vec::new();
        for (volume, _, held) in &volumes {
            match held {
                Ok((snapshots, problems)) => {
                    is_whole &= problems.is_empty();
                    all.extend(snapshots.iter().map(|one| (at(volume), one.clone())));
                }
                Err(_) => is_whole = false,
            }
        }
        let mut found = Found::default();
        for what in wanted {
            let task = pick(&all, what, is_whole);
            let task = task.and_then(|task| {
                for (volume, ..) in &volumes {
                    if volume.uuid == task.volume.uuid {
                        not_double(volume)?;
                        not_used(volume, &task.uuid)?;
                    }
                }
                Ok(task)
            });
            match task {
                Ok(task) => {
                    let task = Task::DeleteSnapshot(task);
                    if !found.steps.contains(&task) {
                        found.steps.push(task);
                    }
                }
                Err(error) => found.refused.push(Refused {
                    what: what.clone(),
                    error,
                }),
            }
        }
        Ok(found)
    }

    pub(crate) fn check_delete(&self, planned: &SnapshotTask) -> Result<Ready, Error> {
        let volume = self.same(&planned.volume)?;
        not_used(&volume, &planned.uuid)?;
        let all = self.complete(&volume)?;
        match all.iter().find(|one| one.uuid == planned.uuid) {
            Some(one) if one.name == planned.name => Ok(Ready::Yes),
            Some(_) => Err(outdated("this snapshot has another name now")),
            None if all.iter().any(|one| one.name == planned.name) => Err(outdated(
                "there is another snapshot with this name now than the one that was planned",
            )),
            None => Ok(Ready::Already),
        }
    }

    pub(crate) fn delete(
        &self,
        planned: &SnapshotTask,
        beat: &mut dyn FnMut(),
    ) -> Result<(), Error> {
        let args = delete_args(planned);
        let by_hand = format!("/usr/sbin/diskutil {}", args.join(" "));
        change(Tool::new(&self.diskutil).args(args), &by_hand, beat).map(drop)
    }

    pub(crate) fn is_deleted(&self, planned: &SnapshotTask) -> Result<bool, Error> {
        let all = self.held_by(&planned.volume)?;
        Ok(!all.iter().any(|one| one.uuid == planned.uuid))
    }

    /// Looks what macOS could remove from the volume with the files of the users.
    pub(crate) fn find_room(&self, bytes: u64) -> Result<Found, Error> {
        if !(1..=MAX_FREED).contains(&bytes) {
            let message = "ask for more than nothing, and for no more than 1000 TB";
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        let volumes = self.volumes()?.0;
        tool::first(&[&self.tmutil])?;
        let place = |at: &str| volumes.iter().find(|volume| volume.mount_point == at);
        // An older Mac has everything on one volume, and does not run from a snapshot. On any
        // other a very busy `diskutil` can leave out where the files of the users are.
        let whole = || place("/").filter(|volume| volume.asked == volume.uuid);
        let volume = place(DATA).or_else(whole).ok_or_else(|| {
            let message = "Fleet cannot find the volume with the files of the users";
            Error::new(ErrorCode::Unreadable, message)
        })?;
        not_double(volume)?;
        let snapshots = of_time_machine(&self.complete(volume)?);
        let mut found = Found::default();
        if snapshots.is_empty() {
            let message = format!(
                "there is no snapshot of Time Machine on {}, so macOS has nothing to remove",
                quoted(&volume.mount_point)
            );
            found.refused.push(Refused {
                what: format!("{bytes} bytes"),
                error: Error::new(ErrorCode::InvalidValue, message),
            });
        } else {
            found.steps.push(Task::ThinSnapshots(ThinTask {
                volume: at(volume),
                bytes,
                snapshots,
            }));
        }
        Ok(found)
    }

    /// A person agreed to lose what is in the plan, and nothing else.
    pub(crate) fn check_thin(&self, planned: &ThinTask) -> Result<Ready, Error> {
        let now = of_time_machine(&self.complete(&self.same(&planned.volume)?)?);
        if now.iter().any(|one| !planned.snapshots.contains(one)) {
            return Err(outdated(
                "there is a snapshot of Time Machine now that the plan does not name; ask again",
            ));
        }
        Ok(match now.is_empty() {
            true => Ready::Already,
            false => Ready::Yes,
        })
    }

    pub(crate) fn thin(&self, planned: &ThinTask, beat: &mut dyn FnMut()) -> Result<String, Error> {
        let args = thin_args(planned);
        let by_hand = format!("/usr/bin/tmutil {}", args.join(" "));
        change(Tool::new(&self.tmutil).args(&args), &by_hand, beat)
    }

    /// macOS decides how many go, and none is an answer too. So it is done if `tmutil`
    /// ended well and the list can be read. If nobody saw how it ended, it is only
    /// certain that nothing more can come if all are gone.
    pub(crate) fn is_thinned(&self, planned: &ThinTask, ended_well: bool) -> Result<After, Error> {
        let now = self.held_by(&planned.volume)?;
        let is_there = |uuid: &str| now.iter().any(|one| one.uuid == uuid);
        let gone = planned.snapshots.iter().filter(|one| !is_there(&one.uuid));
        let gone: Vec<_> = gone.map(|one| one.uuid.clone()).collect();
        Ok(After {
            is_done: ended_well || gone.len() == planned.snapshots.len(),
            gone,
            ..After::default()
        })
    }
}

/// Gives what the program said. `by_hand` is what a person can do if macOS does not let
/// Fleet do it.
fn change(tool: Tool, by_hand: &str, beat: &mut dyn FnMut()) -> Result<String, Error> {
    let told = tool
        .limit(Duration::from_millis(SNAPSHOT_MS))
        .run_while(&mut || {
            beat();
            Ok(())
        })?;
    let output = String::from_utf8_lossy(&told.output);
    let (output, errors) = (output.trim(), told.errors.trim());
    // Either can say why nothing happened, also after a good end. What is too long loses
    // its end, so the errors come first.
    let said = [errors, output].map(str::to_owned);
    let said = said.into_iter().filter(|text| !text.is_empty());
    let said = said.collect::<Vec<_>>().join("\n");
    let (code, message) = match told.code {
        Some(0) => return Ok(said),
        // It can have done a part before that.
        Some(code) => {
            // The journal cuts off the end, so what to do comes first.
            let message = format!(
                "macOS ended this with error {code}. Somebody with the rights of root can try '{by_hand}' in a \
                 terminal. It says {}",
                quoted(&said)
            );
            (ErrorCode::Internal, message)
        }
        // It asked another program of macOS, and that one was not killed.
        None => {
            let message = "the program was killed, and macOS can still go on with it";
            (ErrorCode::Interrupted, message.into())
        }
    };
    Err(Error::new(code, message))
}

/// A copy of a disk can have the same UUID, and then nobody can tell whose snapshots
/// `diskutil` shows.
fn not_double(volume: &Mounted) -> Result<(), Error> {
    if !volume.has_double {
        return Ok(());
    }
    let message = "two volumes have the same UUID, such as a copy of a disk; take one of them \
                   away first";
    Err(Error::new(ErrorCode::NameConflict, message))
}

/// Somebody can be getting files back from one that is mounted.
fn not_used(volume: &Mounted, uuid: &str) -> Result<(), Error> {
    if !volume.used.iter().any(|one| one == uuid) {
        return Ok(());
    }
    let message = "this snapshot is mounted, so something uses it; unmount it first";
    Err(Error::new(ErrorCode::NotPermitted, message))
}

/// The snapshot with this UUID, if Fleet may remove it.
fn pick(all: &[(VolumeAt, Snapshot)], what: &str, is_whole: bool) -> Result<SnapshotTask, Error> {
    let refuse = |code, message: &str| Err(Error::new(code, message));
    let uuid = what.to_ascii_uppercase();
    if !is_uuid(&uuid) {
        let message = "this is no whole UUID; 'fleet snapshots' shows them";
        return refuse(ErrorCode::InvalidValue, message);
    }
    let mut fitting = all.iter().filter(|(_, one)| one.uuid == uuid);
    let (volume, one) = match (fitting.next(), fitting.next()) {
        (Some(found), None) => found,
        (Some(_), Some(_)) => {
            let message = "more than one volume has a snapshot with this UUID, such as a copy of \
                           a disk; take one of them away first";
            return refuse(ErrorCode::NameConflict, message);
        }
        (None, _) if !is_whole => {
            let message = "it is not on the volumes that could be read, and not all could; \
                           'fleet snapshots' says why";
            return refuse(ErrorCode::Unreadable, message);
        }
        (None, _) => {
            let message = "there is no snapshot with this UUID on a volume that is mounted";
            return refuse(ErrorCode::InvalidValue, message);
        }
    };
    let whose = match one.kind {
        SnapshotKind::TimeMachine => {
            return Ok(SnapshotTask {
                volume: volume.clone(),
                uuid,
                name: one.name.clone(),
                moment: one.moment.clone(),
            });
        }
        SnapshotKind::MacosUpdate => "macOS made this one for an update, and can need it to start",
        SnapshotKind::Other => "another program made this one",
    };
    let message = format!("{whose}; Fleet only removes local snapshots of Time Machine");
    refuse(ErrorCode::NotPermitted, &message)
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "00000000-0000-4000-8000-00000000000A";
    const NAME: &str = "com.apple.TimeMachine.2026-01-05-143012.local";

    fn volume(number: u8) -> VolumeAt {
        VolumeAt {
            uuid: format!("00000000-0000-4000-8000-00000000000{number}"),
            mount_point: DATA.into(),
            device: format!("disk3s{number}"),
        }
    }

    #[test]
    fn the_programs_are_asked_for_exactly_this() {
        let delete = SnapshotTask {
            volume: volume(5),
            uuid: UUID.into(),
            name: NAME.into(),
            moment: None,
        };
        let expected = ["apfs", "deleteSnapshot", "disk3s5", "-uuid", UUID, "-wait"];
        assert_eq!(delete_args(&delete), expected);
        let thin = ThinTask {
            volume: volume(5),
            bytes: 20_000_000_000,
            snapshots: Vec::new(),
        };
        let expected = ["thinlocalsnapshots", DATA, "20000000000", "4"];
        assert_eq!(thin_args(&thin), expected);
    }

    #[test]
    fn only_one_of_time_machine_without_any_doubt_is_picked() {
        let one = |name: &str| Snapshot::new(UUID.into(), name.into(), None);
        let code = |all: &[_], what: &str, is_whole| {
            let picked = pick(all, what, is_whole);
            picked.map(|task| task.volume.device).map_err(|e| e.code)
        };
        let good = [(volume(5), one(NAME))];
        assert_eq!(code(&good, UUID, true), Ok("disk3s5".into()));
        assert_eq!(
            code(&good, &UUID.to_lowercase(), false),
            Ok("disk3s5".into())
        );
        for what in ["", NAME, &UUID[..35], "2026-01-05-143012"] {
            assert_eq!(code(&good, what, true), Err(ErrorCode::InvalidValue));
        }
        for name in ["com.apple.os.update-0123", "com.example.backup"] {
            let other = [(volume(5), one(name))];
            assert_eq!(code(&other, UUID, true), Err(ErrorCode::NotPermitted));
        }
        let twice = [(volume(5), one(NAME)), (volume(7), one(NAME))];
        assert_eq!(code(&twice, UUID, true), Err(ErrorCode::NameConflict));
        assert_eq!(code(&[], UUID, true), Err(ErrorCode::InvalidValue));
        // Nobody can say that it does not exist.
        assert_eq!(code(&[], UUID, false), Err(ErrorCode::Unreadable));
    }
}
