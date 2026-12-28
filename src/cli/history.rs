use std::fmt::Write as _;
use std::path::Path;

use fleet::error::Error;
use fleet::measure::clock;
use fleet::model::{Averages, DayHistory, Millis, Series, TargetId, Track};
use fleet::status::{self, FromThere, StatusHistory};
use fleet::store::Store;

use super::Reply;
use super::status::{ago, percentage};

/// `fleet status --history`, which only reads what is stored. `other` is `None` for
/// this computer, whatever its `name` is.
pub fn reply(
    root: &Path,
    other: Option<&TargetId>,
    name: Option<&TargetId>,
) -> Result<Reply, Error> {
    let known = match Store::open_existing(root)? {
        Some(store) => status::detailed(&store, other, clock)?,
        None => {
            let now = clock();
            StatusHistory::new(&Averages::empty(now), &DayHistory::empty(now), now)
        }
    };
    let mut text = name.map_or(String::new(), |name| format!("Target: {name}\n"));
    text += &block("Last hour", &known.hour, known.now_ms);
    text += &block("Last 24 hours", &known.day, known.now_ms);
    text += "An average is of the measurements that were made, not of all the time.\n";
    if let (Some(name), Some(there)) = (name, &known.from_there) {
        text += &from_there(name, there, known.now_ms);
    }
    Reply::new(&known, text)
}

fn from_there(name: &TargetId, there: &FromThere, now: Millis) -> String {
    let mut text = match (there.read_ms, there.since_ms) {
        (Some(read), Some(_)) => {
            let when = ago(now.checked_sub(read));
            format!("This includes what {name} measured itself, as it told {when}.\n")
        }
        (Some(read), None) => {
            let when = ago(now.checked_sub(read));
            format!("{name} has no averages of its own, as it told {when}.\n")
        }
        (None, _) => String::new(),
    };
    if let Some(error) = &there.error {
        let _ = writeln!(
            text,
            "What {name} measured itself since is unknown: {error}"
        );
    }
    text
}

fn block(title: &str, series: &Series, now: Millis) -> String {
    let mut text = format!("{title}\n");
    for (name, track) in [
        ("CPU", &series.cpu),
        ("Memory", &series.memory),
        ("Disk", &series.disk),
    ] {
        let _ = writeln!(text, "  {name:<8}{}", line(track, now));
    }
    text
}

fn line(track: &Track, now: Millis) -> String {
    let Some((highest, at)) = track.highest() else {
        return "no value".into();
    };
    let average = match track.average() {
        Some((average, count)) => format!("average {} of {count}", percentage(average)),
        None => "average unknown".into(),
    };
    let when = match at {
        Some(at) => ago(now.checked_sub(at)),
        None => "at an unknown moment".into(),
    };
    format!("{average}, highest {} {when}", percentage(highest))
}
