use std::env::var_os;
use std::fmt::Write as _;
use std::path::Path;

use fleet::error::Error;
use fleet::measure;
use fleet::model::{Attempt, BasisPoints, Millis, Observation, TargetId, Usage};
use fleet::plan;
use fleet::remote::{self, STATUS_LIMIT};
use fleet::status::{self, Refreshed, Shown, Status};
use fleet::store::{Store, state_root};
use lexopt::{Arg, ValueExt as _};

use super::{Reply, config, history, once, overview, usage};

/// `fleet status` only reads what is stored. With `--refresh` it measures and
/// stores first, and the exit code tells whether every value was measured.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut refresh, mut all, mut history) = (false, false, false);
    let (mut target, mut option) = (None, None);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("refresh") if !refresh => refresh = true,
            Arg::Long("all") if !all => all = true,
            Arg::Long("history") if !history => history = true,
            Arg::Long("target") => {
                let value = args.value().map_err(usage)?;
                once(&mut target, "--target", value.parse().map_err(usage)?)?;
            }
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    if all && target.is_some() {
        return Err(usage("--all and --target cannot be used together"));
    }
    if history && (all || refresh) {
        return Err(usage("--history cannot be used with --all or --refresh"));
    }
    let root = state_root(|name| var_os(name))?;
    if all {
        let checked = config::load(option)?;
        return match &checked.desired {
            Some(desired) => overview::reply(&root, desired, refresh, json),
            None => config::reply(&checked),
        };
    }
    let Some(target) = target else {
        if option.is_some() {
            return Err(usage("--config is only for --target and --all"));
        }
        if history {
            return history::reply(&root, None, None);
        }
        return reply(here(&root, refresh)?, refresh, None);
    };
    let checked = config::load(option)?;
    let Some(desired) = &checked.desired else {
        return config::reply(&checked);
    };
    let is_local = plan::target(desired, &target)?.route.is_none();
    if is_local {
        plan::is_here(&root, desired, &target)?;
    }
    if history {
        let other = (!is_local).then_some(&target);
        return history::reply(&root, other, Some(&target));
    }
    let known = if is_local {
        here(&root, refresh)?
    } else if refresh {
        remote::refresh(&root, desired, &target, STATUS_LIMIT, measure::clock)?.into()
    } else {
        remote::stored(&root, desired, &target, measure::clock)?.into()
    };
    reply(known, refresh, Some(&target))
}

/// What to show, and what went wrong with the history.
struct Known(Status, Option<Error>);

impl From<Status> for Known {
    fn from(stored: Status) -> Self {
        Self(stored, None)
    }
}

impl From<Refreshed> for Known {
    fn from(refreshed: Refreshed) -> Self {
        Self(refreshed.status, refreshed.history_error)
    }
}

fn here(root: &Path, refresh: bool) -> Result<Known, Error> {
    if refresh {
        let store = Store::open(root)?;
        return Ok(status::refresh(&store, None, measure, measure::clock)?.into());
    }
    let stored = match Store::open_existing(root)? {
        Some(store) => status::stored(&store, None, measure::clock)?,
        None => Status::new(Observation::NEVER, None, measure::clock()),
    };
    Ok(stored.into())
}

pub fn measure() -> Attempt {
    measure::this_computer(var_os("HOME").as_deref().map(Path::new))
}

fn reply(known: Known, refresh: bool, target: Option<&TargetId>) -> Result<Reply, Error> {
    let Known(status, history_error) = known;
    let mut text = text(&status, target);
    if let Some(error) = history_error {
        let _ = writeln!(text, "{}", sentence(&error));
    }
    let mut reply = Reply::new(&status, text)?;
    reply.exit = u8::from(refresh && status.has_failure());
    Ok(reply)
}

fn text(status: &Status, target: Option<&TargetId>) -> String {
    let (mut text, mut command) = (String::new(), "fleet status".to_owned());
    if let Some(target) = target {
        let _ = writeln!(text, "Target: {target}");
        let _ = write!(command, " --target {target}");
    }
    if status.is_empty() {
        text += &format!("Nothing was measured yet. Run '{command} --refresh' to do that.\n");
        return text;
    }
    if let Some(error) = &status.lost {
        let _ = writeln!(text, "The values from before are gone: {error}");
    }
    let now = status.now_ms;
    text += &line("CPU", &status.cpu, now, |cpu| percentage(*cpu));
    text += &line("Memory", &status.memory, now, amount);
    text += &line("Disk", &status.disk, now, amount);
    text
}

fn line<T>(name: &str, shown: &Shown<T>, now: Millis, print: impl Fn(&T) -> String) -> String {
    let mut text = match &shown.reading.last_good {
        Some(good) => {
            let value = print(&good.value);
            format!("{name}: {value} in use, measured {}\n", ago(shown.age_ms))
        }
        None => format!("{name}: no value\n"),
    };
    if let Some(failure) = &shown.reading.failure {
        if shown.reading.last_good.is_some() {
            text += "  This value is old.";
        } else {
            text += " ";
        }
        let when = ago(now.checked_sub(failure.failed_at_ms));
        let _ = writeln!(text, " The last attempt, {when}, failed: {}", failure.error);
    }
    text
}

pub fn amount(usage: &Usage) -> String {
    let (used, total) = (usage.used_bytes(), usage.total_bytes());
    let gib = |bytes: u64| {
        let tenths = (u128::from(bytes) * 10) >> 30;
        format!("{}.{}", tenths / 10, tenths % 10)
    };
    let part = percentage(usage.share());
    format!("{} of {} GiB ({part})", gib(used), gib(total))
}

pub fn percentage(part: BasisPoints) -> String {
    let basis_points = u16::from(part);
    format!("{}.{}%", basis_points / 100, basis_points / 10 % 10)
}

/// An error on a line of its own.
pub fn sentence(error: &Error) -> String {
    let message = error.to_string();
    let mut rest = message.chars();
    let first = rest.next().map(|c| c.to_ascii_uppercase());
    first.into_iter().chain(rest).collect()
}

pub fn ago(age: Option<Millis>) -> String {
    let Some(age) = age else {
        return "at an unknown moment, because the clock was set back".into();
    };
    format!("{} ago", span(age))
}

/// A time that passes, in a unit that fits.
pub fn span(ms: Millis) -> String {
    match ms / 1000 {
        s @ 0..60 => format!("{s} s"),
        s @ 60..3600 => format!("{} min", s / 60),
        s @ 3600..172_800 => format!("{} h", s / 3600),
        s => format!("{} days", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::ago;

    #[test]
    fn an_age_is_shown_in_a_unit_that_fits() {
        const MINUTE: u64 = 60_000;
        for (age, shown) in [
            (999, "0 s ago"),
            (59_999, "59 s ago"),
            (MINUTE, "1 min ago"),
            (60 * MINUTE - 1, "59 min ago"),
            (60 * MINUTE, "1 h ago"),
            (48 * 60 * MINUTE, "2 days ago"),
        ] {
            assert_eq!(ago(Some(age)), shown);
        }
    }
}
