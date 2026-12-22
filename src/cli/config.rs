use std::env::var_os;
use std::ffi::OsString;
use std::fmt::Write as _;

use fleet::config::{self, Checked, ChosenBy, File, Location};
use fleet::error::{Error, ErrorCode, printable};
use lexopt::Arg;

use super::{Reply, once, usage};

/// `fleet config check`. Reads only; the exit code tells whether the files can
/// be used.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Error> {
    let mut check = false;
    let mut option = None;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            Arg::Value(value) if !check && value == "check" => check = true,
            other => return Err(usage(other.unexpected())),
        }
    }
    if !check {
        return Err(usage("expected 'fleet config check'"));
    }
    reply(&load(option)?)
}

/// `option` is the value of `--config`.
pub fn load(option: Option<OsString>) -> Result<Checked, Error> {
    let location = Location::choose(option, var_os("FLEET_CONFIG"), var_os("HOME"))?;
    Ok(config::load(&location))
}

/// The report about both files. Other commands also give it when there are
/// problems.
pub fn reply(checked: &Checked) -> Result<Reply, Error> {
    let report = &checked.report;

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
