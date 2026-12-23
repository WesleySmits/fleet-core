use std::env::var_os;
use std::fmt::Write as _;

use fleet::config::pin;
use fleet::error::Error;
use fleet::inspect::untold;
use fleet::store::state_root;
use fleet::sync::{Computer, Outcome, Skill, Synced, sync};
use lexopt::{Arg, ValueExt as _};

use super::{Reply, config, once, usage};

/// `fleet sync`. It brings the lock file in line with the folders of the skills, and
/// places what the configuration asks for without a question.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Error> {
    let (mut target, mut option) = (None, None);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => {
                let value = args.value().map_err(usage)?;
                once(&mut target, "--target", value.parse().map_err(usage)?)?;
            }
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    let root = state_root(|name| var_os(name))?;
    let pinned = pin(&config::locate(option)?)
        .map_err(|e| Error::new(e.code, format!("{e}; no skill was placed")))?;
    let Some(desired) = &pinned.checked.desired else {
        let mut reply = config::pinned(pinned)?;
        reply.text += "No skill was placed.\n";
        return Ok(reply);
    };
    let sources = pinned.checked.folder.to_string_lossy();
    let synced = sync(&root, desired, &sources, target.as_ref());
    let mut synced = synced.map_err(|e| match pinned.packages[..] {
        [] => e,
        _ => Error::new(e.code, format!("{e}; before that, fleet.lock was updated")),
    })?;
    synced.pinned = pinned.packages;
    reply(&synced, false)
}

/// `is_undo` if this was a `fleet rollback` of a sync.
pub fn reply(synced: &Synced, is_undo: bool) -> Result<Reply, Error> {
    let mut text = String::new();
    for package in &synced.pinned {
        let word = config::word(package.change);
        let _ = writeln!(text, "fleet.lock: {word} {}", package.name);
    }
    let computers = synced.computers.iter();
    text.extend(computers.map(|c| block(c, is_undo)));
    // Undoing it leaves the lock file as it is.
    let place = match synced.pinned[..] {
        [] => "",
        _ => " on the computers",
    };
    text += &match (&synced.id, synced.exit_code()) {
        (Some(id), _) => format!(
            "To undo all of this{place}: fleet rollback {}\n",
            &id.as_str()[..8]
        ),
        (None, 0) if is_undo => "Everything is as it was before. Nothing was changed.\n".into(),
        (None, 0) => {
            format!("Everything is as the configuration says. Nothing was changed{place}.\n")
        }
        (None, _) => format!("Nothing was changed{place}.\n"),
    };
    let mut skills = synced.computers.iter().flat_map(|c| &c.skills);
    let run = skills.find_map(|skill| skill.run.clone());
    let mut reply = Reply::new(synced, text).map_err(|e| match &run {
        // It must not look as if nothing was done.
        Some(run) => untold(run, &e),
        None => e,
    })?;
    reply.exit = synced.exit_code();
    reply.run = run;
    Ok(reply)
}

fn block(computer: &Computer, is_undo: bool) -> String {
    let mut text = format!("{}\n", computer.target);
    for skill in &computer.skills {
        let word = match skill.outcome {
            Outcome::Unchanged => continue,
            Outcome::Changed if is_undo => "put back",
            Outcome::Changed => "placed",
            Outcome::Refused => "refused",
            Outcome::Unknown => "unknown",
        };
        let _ = write!(text, "  {word}: {} for {}", skill.skill, skill.product);
        if let Some(reason) = &skill.reason {
            let run = skill.run.as_ref();
            let run = run.map_or(String::new(), |run| format!(", run {run}"));
            let _ = write!(text, "{run}\n    {}: {reason}", reason.code);
        }
        text.push('\n');
    }
    let is_right = |skill: &&Skill| skill.outcome == Outcome::Unchanged;
    let right = computer.skills.iter().filter(is_right).count();
    if right > 0 || computer.skills.is_empty() && computer.error.is_none() {
        let _ = writeln!(text, "  right already: {right}");
    }
    if let Some(error) = &computer.error {
        let _ = writeln!(text, "  error: {}: {error}", error.code);
    }
    if computer.not_tried > 0 {
        let _ = writeln!(text, "  not tried: {}", computer.not_tried);
    }
    text
}
