use std::fmt::Write as _;

use fleet::error::{Error, quoted};
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::{Snapshot, SnapshotKind, Wish};
use fleet::snapshots::Snapshots;
use lexopt::{Arg, ValueExt as _};

use super::look::{Place, ask, state};
use super::operate::{How, carry_out};
use super::{Reply, usage};

const EXPECTED: &str = "expected 'fleet snapshots', 'fleet snapshots delete UUID...' or \
                        'fleet snapshots free SIZE'";

/// `fleet snapshots`, and what it can change. When it only looks, the exit code is 1 if
/// a volume, or the list of them, could not be read.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut how, mut words) = (Place::default(), How::default(), Vec::new());
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Long("dry-run") => how.dry_run()?,
            Arg::Long("review") => how.review(json)?,
            Arg::Long("yes") => how.yes(&mut args)?,
            Arg::Value(word) => words.push(word.string().map_err(usage)?),
            other => return Err(usage(other.unexpected())),
        }
    }
    let wish = match &words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] if !how.is_given() => return look(place, json),
        ["delete", _, ..] => Wish::DeleteSnapshots {
            snapshots: words.split_off(1),
        },
        ["free", size] => Wish::ThinSnapshots {
            bytes: bytes(size)?,
        },
        _ => return Err(usage(EXPECTED)),
    };
    carry_out(place, &wish, &how, json)
}

/// Reads `20GB` or `20GiB`. A number without a unit could mean anything.
fn bytes(text: &str) -> Result<u64, Error> {
    let end = text.bytes().take_while(u8::is_ascii_digit).count();
    let (number, unit) = text.split_at(end);
    let unit: Option<u64> = match unit {
        "MB" => Some(1_000_000),
        "GB" => Some(1_000_000_000),
        "TB" => Some(1_000_000_000_000),
        "MiB" => Some(1 << 20),
        "GiB" => Some(1 << 30),
        "TiB" => Some(1 << 40),
        _ => None,
    };
    let number = number.parse::<u64>().ok().filter(|number| *number > 0);
    let bytes = number.zip(unit).and_then(|(n, unit)| n.checked_mul(unit));
    bytes.ok_or_else(|| usage("expected a size such as 20GB, with MB, GB, TB, MiB, GiB or TiB"))
}

fn look(place: Place, json: bool) -> Result<Reply, Error> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_needs_a_whole_number_and_a_unit() {
        assert_eq!(bytes("20GB").unwrap(), 20_000_000_000);
        assert_eq!(bytes("500MiB").unwrap(), 500 << 20);
        for text in [
            "",
            "20",
            "GB",
            "0GB",
            "1.5GB",
            "-1GB",
            "20 GB",
            "20gb",
            "99999999999TB",
        ] {
            assert!(bytes(text).is_err(), "{text}");
        }
    }
}
