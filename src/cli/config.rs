use std::env::var_os;
use std::ffi::OsString;
use std::fmt::Write as _;

use fleet::config::{
    self, Change, Checked, ChosenBy, File, Location, PinReport, Pinned, PinnedPackage, Report,
};
use fleet::error::{Error, ErrorCode, printable};
use fleet::failure::{Began, Failure};
use lexopt::Arg;

use super::{Reply, once, usage};

/// `fleet config check` and `fleet config pin`. The exit code tells whether the
/// files can be used.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Failure> {
    let mut command = None;
    let mut option = None;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            Arg::Value(value) if command.is_none() && (value == "check" || value == "pin") => {
                command = Some(value);
            }
            other => return Err(usage(other.unexpected()).into()),
        }
    }
    match command {
        None => Err(usage("expected 'fleet config check' or 'fleet config pin'").into()),
        Some(command) if command == "pin" => {
            let pin = config::pin(&locate(option)?);
            pinned(pin.map_err(pinning)?)
        }
        Some(_) => Ok(reply(&load(option)?)?),
    }
}

/// The report of `fleet config pin`. `sync` also gives it when there are problems.
pub fn pinned(pinned: Pinned) -> Result<Reply, Failure> {
    let is_written = !pinned.packages.is_empty();
    told(pinned).map_err(|e| after_pin(e, is_written))
}

/// Then the lock file is as it was, or it is the new one and may not survive a loss of power.
pub fn pinning(error: Error) -> Failure {
    let is_written = error.code == ErrorCode::NotDurable;
    after_pin(error, is_written)
}

/// The lock file can be written already. Again, it gets only what is still to be done, unless
/// that file itself may not last.
pub fn after_pin(error: Error, is_written: bool) -> Failure {
    match is_written {
        true => Failure::resumable(error, Began::Yes),
        false => error.into(),
    }
}

fn told(Pinned { packages, checked }: Pinned) -> Result<Reply, Error> {
    let has_problems = checked.desired.is_none();
    if has_problems && packages.is_empty() {
        let mut reply = reply(&checked)?;
        reply.text += "The lock file was not changed.\n";
        return Ok(reply);
    }
    let mut text = describe(&checked.report);
    for PinnedPackage { name, change } in &packages {
        let _ = writeln!(text, "{name}: {}", word(*change));
    }
    if packages.is_empty() {
        text += "Every pin is right already. Nothing was written.\n";
    }
    let check = checked.report;
    let mut reply = Reply::new(&PinReport { packages, check }, text)?;
    if has_problems {
        reply.exit = ErrorCode::InvalidValue.exit_code();
    }
    Ok(reply)
}

pub fn word(change: Change) -> &'static str {
    match change {
        Change::Added => "added",
        Change::Changed => "changed",
    }
}

/// `option` is the value of `--config`.
pub fn locate(option: Option<OsString>) -> Result<Location, Error> {
    Location::choose(option, var_os("FLEET_CONFIG"), var_os("HOME"))
}

pub fn load(option: Option<OsString>) -> Result<Checked, Error> {
    Ok(config::load(&locate(option)?))
}

/// The report about both files. Other commands also give it when there are
/// problems.
pub fn reply(checked: &Checked) -> Result<Reply, Error> {
    let report = &checked.report;
    let mut text = describe(report);
    let mut reply = Reply::new(report, String::new())?;
    match &checked.desired {
        Some(desired) => {
            let _ = writeln!(
                text,
                "No problems found. Targets: {}. Pinned packages: {}.\n\
                 File contents were not compared with the lock file.",
                desired.targets.len(),
                desired.packages.len()
            );
        }
        None => {
            let _ = writeln!(text, "Problems found: {}", report.problem_count);
            reply.exit = ErrorCode::InvalidValue.exit_code();
        }
    }
    reply.text = text;
    Ok(reply)
}

/// Which files were used, and what is wrong with them.
fn describe(report: &Report) -> String {
    let reason = match report.chosen_by {
        ChosenBy::Option => "--config",
        ChosenBy::Environment => "FLEET_CONFIG",
        ChosenBy::Default => "the default location",
    };
    let (config, lock) = (printable(&report.config), printable(&report.lock));
    let mut text = format!("Configuration: {config} (from {reason})\nLock file: {lock}\n");
    for problem in &report.problems {
        let path = match problem.file {
            File::Config => &config,
            File::Lock => &lock,
        };
        let line = problem
            .line
            .map_or(String::new(), |line| format!(":{line}"));
        let code = problem.code;
        let _ = writeln!(text, "{path}{line}: {code}: {}", problem.message);
    }
    text
}

#[cfg(test)]
mod tests {
    use fleet::failure::Action;

    use super::*;

    #[test]
    fn a_lock_file_that_may_not_last_is_written() {
        let action = |code| pinning(Error::new(code, "why")).action.unwrap();
        let (began, can_repeat) = (Began::Yes, false);
        assert_eq!(action(ErrorCode::NotDurable), Action { began, can_repeat });
        let refused = ErrorCode::ContentMismatch;
        assert_eq!(action(refused), Action::after(refused));
    }
}
