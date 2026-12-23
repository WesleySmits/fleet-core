use std::fmt::Write as _;

use fleet::error::{Error, quoted};
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::{Snapshot, SnapshotKind};
use fleet::snapshots::Snapshots;
use lexopt::Arg;

use super::look::{Place, ask, state};
use super::{Reply, usage};

/// `fleet snapshots`. The exit code is 1 if a volume, or the list of them, could not
/// be read.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let mut place = Place::default();
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    ask(place, &Question::Snapshots, json, |seen, title| {
        let Seen::Snapshots(all) = seen else {
            return Err(mixed_up());
        };
        let mut reply = Reply::new(&all, title.to_owned() + &text(&all))?;
        reply.exit = u8::from(all.has_failed());
        Ok(reply)
    })
}

fn text(all: &Snapshots) -> String {
    let mut text = String::new();
    for volume in all.volumes.data().into_iter().flatten() {
        let _ = writeln!(
            text,
            "{} on {}",
            quoted(&volume.name),
            quoted(&volume.mount_point)
        );
        match volume.snapshots.data() {
            Some(list) if list.is_empty() && volume.snapshots.problems().is_empty() => {
                text += "  No snapshots\n";
            }
            list => list
                .into_iter()
                .flatten()
                .for_each(|one| text += &line(one)),
        }
        for told in state("Snapshots", &volume.snapshots).lines() {
            let _ = writeln!(text, "  {told}");
        }
    }
    text += &state("Volumes", &all.volumes);
    text
}

fn line(one: &Snapshot) -> String {
    let kind = match one.kind {
        SnapshotKind::TimeMachine => "Time Machine",
        SnapshotKind::MacosUpdate => "macOS update",
        SnapshotKind::Other => "other",
    };
    let purge = match one.is_purgeable {
        Some(true) => ", macOS may remove it by itself",
        Some(false) => "",
        None => ", unknown if macOS may remove it by itself",
    };
    // The name of one of Time Machine says nothing more than its moment.
    let what = one.moment.clone().unwrap_or_else(|| quoted(&one.name));
    format!("  {}  {kind}{purge}  {what}\n", one.uuid)
}
