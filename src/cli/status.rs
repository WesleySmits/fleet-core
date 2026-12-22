use std::env::var_os;
use std::fmt::Write as _;
use std::path::Path;

use fleet::error::Error;
use fleet::measure;
use fleet::model::{Millis, Observation, Usage};
use fleet::status::{self, Shown, Status};
use fleet::store::{Store, state_root};
use lexopt::Arg;

use super::{Reply, usage};

/// `fleet status` only reads what is stored. With `--refresh` it measures and
/// stores first, and the exit code tells whether every value was measured.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Error> {
    let mut refresh = false;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("refresh") if !refresh => refresh = true,
            other => return Err(usage(other.unexpected())),
        }
    }
    let root = state_root(|name| var_os(name))?;
    let status = if refresh {
        let home = var_os("HOME");
        let measure = || measure::this_computer(home.as_deref().map(Path::new));
        status::refresh(&Store::open(&root)?, measure, measure::clock)?
    } else {
        match Store::open_existing(&root)? {
            Some(store) => status::stored(&store, measure::clock)?,
            None => Status::new(Observation::NEVER, None, measure::clock()),
        }
    };
    let mut reply = Reply::new(&status, text(&status))?;
    reply.exit = u8::from(refresh && status.has_failure());
    Ok(reply)
}

fn text(status: &Status) -> String {
    if status.is_empty() {
        return "Nothing was measured yet. Run 'fleet status --refresh' to do that.\n".into();
    }
    let mut text = String::new();
    if let Some(error) = &status.lost {
        let _ = writeln!(text, "The values from before are gone: {error}");
    }
    let now = status.now_ms;
    text += &line("CPU", &status.cpu, now, |cpu| {
        percentage(u16::from(*cpu).into())
    });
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

fn amount(usage: &Usage) -> String {
    let (used, total) = (usage.used_bytes(), usage.total_bytes());
    let gib = |bytes: u64| {
        let tenths = (u128::from(bytes) * 10) >> 30;
        format!("{}.{}", tenths / 10, tenths % 10)
    };
    let part = u128::from(used) * 10_000 / u128::from(total);
    format!("{} of {} GiB ({})", gib(used), gib(total), percentage(part))
}

fn percentage(basis_points: u128) -> String {
    format!("{}.{}%", basis_points / 100, basis_points / 10 % 10)
}

pub fn ago(age: Option<Millis>) -> String {
    let Some(age) = age else {
        return "at an unknown moment, because the clock was set back".into();
    };
    match age / 1000 {
        s @ 0..60 => format!("{s} s ago"),
        s @ 60..3600 => format!("{} min ago", s / 60),
        s @ 3600..172_800 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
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
