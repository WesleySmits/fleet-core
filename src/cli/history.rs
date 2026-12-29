use std::fmt::Write as _;
use std::path::Path;

use fleet::error::Error;
use fleet::measure::clock;
use fleet::model::{Averages, DayHistory, Failed, Millis, Series, Slept, TargetId, Track};
use fleet::status::{self, FromThere, StatusHistory};
use fleet::store::Store;

use super::Reply;
use super::status::{ago, percentage, span};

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
    text += &failed("Failed measurements", &known.failures, known.now_ms);
    if let (Some(name), Some(there)) = (name, &known.from_there) {
        let title = format!("Failed measurements by {name} itself");
        text += &failed(&title, &there.failures, known.now_ms);
    }
    let name = name.map_or("This computer", |name| name.as_str());
    text += &slept(name, &known.slept, known.now_ms);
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
        let _ = writeln!(text, "What else {name} measured itself is unknown: {error}");
    }
    text
}

/// One line for each reason in the last day, however often it was in the way.
fn failed(title: &str, failures: &[Failed], now: Millis) -> String {
    let mut told: Vec<Failed> = Vec::new();
    for one in failures {
        let is_same =
            |known: &&mut Failed| known.error == one.error && known.lacks() == one.lacks();
        match told.iter_mut().find(is_same) {
            // They come from old to new.
            Some(known) => {
                known.first_ms = known.first_ms.min(one.first_ms);
                known.last_ms = one.last_ms;
            }
            None => told.push(one.clone()),
        }
    }
    let mut text = String::new();
    for one in &told {
        let names = ["CPU", "memory", "disk"].into_iter().zip(one.lacks());
        let names: Vec<_> = names.filter_map(|(name, is)| is.then_some(name)).collect();
        let when = match (
            ago(now.checked_sub(one.first_ms)),
            ago(now.checked_sub(one.last_ms)),
        ) {
            (first, last) if first == last => last,
            (first, last) => format!("first {first}, last {last}"),
        };
        let _ = writeln!(text, "  {}, {when}: {}", names.join(", "), one.error);
    }
    match text.is_empty() {
        true => text,
        false => format!("{title}\n{text}"),
    }
}

fn slept(name: &str, slept: &[Slept], now: Millis) -> String {
    // In the order of their ends. After the clock was set back a later one can begin earlier.
    let first_ms = slept.iter().map(|one| one.from_ms).min();
    let (Some(first_ms), Some(last)) = (first_ms, slept.last()) else {
        return String::new();
    };
    let all = slept.iter().map(|one| one.slept_ms);
    let all = span(all.fold(0, Millis::saturating_add));
    let from = ago(now.checked_sub(first_ms));
    let until = ago(now.checked_sub(last.until_ms));
    format!("{name} slept {all} in all between {from} and {until}.\n")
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

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Millis = 60 * 60 * 1000;

    #[test]
    fn a_reason_is_told_once_and_sleep_in_all() {
        let failure = |ago: Millis, says: &str, cpu| Failed {
            first_ms: 10 * HOUR - ago,
            last_ms: 10 * HOUR - ago,
            cpu,
            memory: true,
            disk: false,
            error: Error::new(ErrorCode::Internal, says),
        };
        let failures = [
            failure(3 * HOUR, "no sensor", true),
            failure(2 * HOUR, "no sensor", false),
            failure(HOUR, "too busy", true),
            failure(0, "no sensor", true),
        ];
        let text = failed("Failed", &failures, 10 * HOUR);
        let says = "Failed\n  CPU, memory, first 3 h ago, last 0 s ago: no sensor\n  \
                    memory, 2 h ago: no sensor\n  CPU, memory, 1 h ago: too busy\n";
        assert_eq!(text, says);
        assert_eq!(failed("Failed", &[], 0), "");

        let sleep = |from, until| Slept {
            from_ms: from * HOUR,
            until_ms: until * HOUR,
            slept_ms: HOUR,
        };
        let text = slept("laptop", &[sleep(2, 3), sleep(1, 6)], 10 * HOUR);
        assert_eq!(
            text,
            "laptop slept 2 h in all between 9 h ago and 4 h ago.\n"
        );
        assert_eq!(slept("laptop", &[], 0), "");
    }
    use fleet::error::ErrorCode;

    fn told(read_ms: Option<Millis>, since_ms: Option<Millis>, error: Option<Error>) -> String {
        let there = FromThere {
            read_ms,
            since_ms,
            error,
            failures: Vec::new(),
        };
        from_there(&"laptop".parse().unwrap(), &there, 200_000)
    }

    #[test]
    fn it_says_what_the_other_one_told_and_what_is_unknown() {
        let error = || Some(Error::new(ErrorCode::NotReachable, "no answer"));
        let includes = "This includes what laptop measured itself, as it told 2 min ago.\n";
        let nothing = "laptop has no averages of its own, as it told 2 min ago.\n";
        let unknown = "What else laptop measured itself is unknown: no answer";

        assert_eq!(told(Some(80_000), Some(1_000), None), includes);
        assert_eq!(told(Some(80_000), None, None), nothing);
        let both = told(Some(80_000), Some(1_000), error());
        assert!(both.starts_with(&format!("{includes}{unknown}")), "{both}");
        // It never told anything, so there is no moment to name.
        let never = told(None, None, error());
        assert!(never.starts_with(unknown), "{never}");
    }
}
