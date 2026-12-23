//! What a snapshot of a volume is, as far as its name and number tell.

use serde::{Deserialize, Serialize};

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
