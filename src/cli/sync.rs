use std::collections::BTreeSet;
use std::env::var_os;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::Path;

use fleet::config::{Location, Pinned, pin};
use fleet::error::{Error, ErrorCode, quoted};
use fleet::failure::{Began, Failure};
use fleet::model::{RunId, TakeOver};
use fleet::store::{Lock, Store, state_root};
use fleet::sync::{Computer, LOCK, News, Outcome, Skill, Synced, TakenOver, Wish, sync};
use lexopt::{Arg, ValueExt as _};

use super::{Lost, Reply, config, once, only, usage};

/// `fleet sync`. It brings the lock file in line with the folders of the skills, and
/// places what the configuration asks for without a question.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Failure> {
    let (mut target, mut option, mut yes) = (None, None, None);
    let (mut only, mut review) = (BTreeSet::new(), false);
    let (mut take_over, mut is_dry_run) = (TakeOver::Nothing, false);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => {
                let value = args.value().map_err(usage)?;
                once(&mut target, "--target", value.parse().map_err(usage)?)?;
            }
            Arg::Long("only") => {
                only.insert(only::goal(&args.value().map_err(usage)?)?);
            }
            Arg::Long("review") => review = true,
            Arg::Long("yes") => {
                let code = args.value().map_err(usage)?;
                once(&mut yes, "--yes", code.parse().map_err(usage)?)?;
            }
            Arg::Long("take-over") => take_over = TakeOver::Links,
            // The other one includes this.
            Arg::Long("same") if take_over == TakeOver::Links => {}
            Arg::Long("same") => take_over = TakeOver::Same,
            Arg::Long("dry-run") => is_dry_run = true,
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            other => return Err(usage(other.unexpected()).into()),
        }
    }
    if !only.is_empty() {
        if target.is_some() || is_dry_run || take_over != TakeOver::Nothing {
            return Err(
                usage("--only cannot have --target, --dry-run, --same or --take-over").into(),
            );
        }
        let how = only::How::new(review, yes, json)?;
        return only::run(&config::locate(option)?, &only, &how);
    }
    if review || yes.is_some() {
        return Err(usage("--review and --yes are only for 'fleet sync --only'").into());
    }
    let wish = Wish {
        only: target.as_ref(),
        take_over,
        is_dry_run,
        ..Wish::default()
    };
    let location = config::locate(option)?;
    let root = state_root(|name| var_os(name))?;
    let store = Store::open(&root)?;
    let _alone = alone(&store)?;
    match place((&root, &store), &location, wish, pin)? {
        Placed::Synced(synced) => reply(&synced, Did::Place),
        Placed::Nothing(pinned) => {
            let mut reply = config::pinned(*pinned)?;
            reply.text += "No skill was placed.\n";
            Ok(reply)
        }
    }
}

pub enum Placed {
    Synced(Synced),
    /// The configuration cannot be used. This says why.
    Nothing(Box<Pinned>),
}

/// Lets `pin` bring the lock file in line with the folders of the skills, and then brings
/// the computers in line with the configuration. The caller is [`alone`].
pub fn place(
    (root, store): (&Path, &Store),
    location: &Location,
    wish: Wish<'_>,
    pin: impl FnOnce(&Location) -> Result<Pinned, Error>,
) -> Result<Placed, Failure> {
    let pinned = pin(location).map_err(|e| {
        let message = format!("{e}; no skill was placed");
        config::pinning(Error::new(e.code, message))
    })?;
    let Some(desired) = &pinned.checked.desired else {
        return Ok(Placed::Nothing(Box::new(pinned)));
    };
    let sources = pinned.checked.folder.to_string_lossy();
    let synced = sync(root, store, desired, &sources, wish, &started);
    // An error means that no skill was placed. But what is pinned is changed.
    let mut synced = synced.map_err(|e| match pinned.packages[..] {
        [] => e.into(),
        _ => {
            let message = format!("{e}; before that, fleet.lock was updated");
            config::after_pin(Error::new(e.code, message), true)
        }
    })?;
    synced.pinned = pinned.packages;
    Ok(Placed::Synced(synced))
}

/// Says how to undo it, as soon as there can be something to undo, and how far it is if it
/// takes long.
pub fn started(news: News) {
    match news {
        News::Starts(id) => say(&format!(
            "If this stops halfway: fleet rollback {}",
            short(id)
        )),
        News::Done(done, all) if done % 50 == 0 && done < all => {
            say(&format!("{done} of {all} done"));
        }
        News::Done(..) => {}
    }
}

/// Waits until no other sync or undo of one is going on.
pub fn alone(store: &Store) -> Result<Lock, Error> {
    store.try_lock(LOCK).or_else(|e| match e.code {
        ErrorCode::Busy => {
            say("Waiting until another fleet sync or rollback is done");
            store.lock(LOCK)
        }
        _ => Err(e),
    })
}

/// While the command goes on.
pub fn say(line: &str) {
    // Nobody may be listening.
    let _ = io::stderr().write_all(format!("{line}\n").as_bytes());
}

pub fn short(id: &RunId) -> &str {
    &id.as_str()[..8]
}

/// For a sync that changed something while its outcome cannot be shown.
pub fn untold(id: &RunId, e: &Error) -> Error {
    let message = format!(
        "{e}; 'fleet rollback {}' undoes what this changed",
        short(id)
    );
    Error::new(ErrorCode::OutcomeUnknown, message)
}

/// What the command was for.
#[derive(Clone, Copy, PartialEq)]
pub enum Did {
    Place,
    Remove,
    Undo,
}

pub fn reply(synced: &Synced, did: Did) -> Result<Reply, Failure> {
    // It was done, or there was nothing to do.
    told(synced, did).map_err(|e| Failure::resumable(e, Began::Unknown))
}

fn told(synced: &Synced, did: Did) -> Result<Reply, Error> {
    let mut text = String::new();
    for package in &synced.pinned {
        let word = config::word(package.change);
        let _ = writeln!(text, "fleet.lock: {word} {}", package.name);
    }
    let computers = synced.computers.iter();
    text.extend(computers.map(|c| block(c, did)));
    // Undoing it leaves the lock file as it is.
    let place = match synced.pinned[..] {
        [] => "",
        _ => " on the computers",
    };
    for id in &synced.undo_first {
        let _ = writeln!(
            text,
            "First undo the later sync: fleet rollback {}",
            short(id)
        );
    }
    let mut skills = synced.computers.iter().flat_map(|c| &c.skills);
    let has_conflict = skills.clone().any(|s| s.outcome == Outcome::Conflict);
    let is_dry_run = skills.clone().any(|s| s.outcome == Outcome::Planned);
    text += &match (&synced.id, synced.exit_code()) {
        (Some(id), _) => format!("To undo all of this{place}: fleet rollback {}\n", short(id)),
        // A part of it can still be there.
        (None, _) if has_conflict => String::new(),
        (None, _) if is_dry_run => {
            format!("This only looked. Nothing was changed{place}.\n")
        }
        (None, 0) if did == Did::Undo => {
            "Everything is as it was before. Nothing was changed.\n".into()
        }
        (None, 0) if did == Did::Remove => "It was not there. Nothing was changed.\n".into(),
        (None, 0) => {
            format!("Everything is as the configuration says. Nothing was changed{place}.\n")
        }
        (None, _) => format!("Nothing was changed{place}.\n"),
    };
    let run = skills.find_map(|skill| skill.run.clone());
    let lost = Lost {
        sync: synced.id.clone(),
        run,
    };
    let mut reply = Reply::new(synced, text).map_err(|e| lost.explain(e))?;
    reply.exit = synced.exit_code();
    reply.lost = lost;
    Ok(reply)
}

fn block(computer: &Computer, did: Did) -> String {
    let mut text = format!("{}\n", computer.target);
    for skill in &computer.skills {
        let word = match skill.outcome {
            Outcome::Unchanged => continue,
            Outcome::Changed => match did {
                Did::Place => "placed",
                Did::Remove => "removed",
                Did::Undo => "put back",
            },
            Outcome::Planned if did == Did::Remove => "would remove",
            Outcome::Planned => "would place",
            Outcome::Refused => "refused",
            Outcome::Conflict => "conflict",
            Outcome::Unknown => "unknown",
        };
        let _ = write!(text, "  {word}: {} for {}", skill.skill, skill.product);
        if let Some(reason) = &skill.reason {
            let run = skill.run.as_ref();
            let run = run.map_or(String::new(), |run| format!(", run {run}"));
            let _ = write!(text, "{run}\n    {}: {reason}", reason.code);
        }
        text.push('\n');
        for TakenOver { path, to, kept } in &skill.taken_over {
            let (path, to) = (quoted(path), quoted(to));
            let _ = match kept {
                true => writeln!(text, "    in the place of the same {path}, kept in {to}"),
                false => writeln!(text, "    in the place of the link {path} to {to}"),
            };
        }
        for path in &skill.still_kept {
            let path = quoted(path);
            let _ = writeln!(text, "    what was there before Fleet stays in {path}");
        }
    }
    let is_right = |skill: &&Skill| skill.outcome == Outcome::Unchanged;
    let right = computer.skills.iter().filter(is_right).count();
    if right > 0 || computer.skills.is_empty() && computer.error.is_none() {
        let what = match did {
            Did::Remove => "was not there",
            _ => "right already",
        };
        let _ = writeln!(text, "  {what}: {right}");
    }
    if let Some(error) = &computer.error {
        let _ = writeln!(text, "  error: {}: {error}", error.code);
    }
    if computer.not_tried > 0 {
        let _ = writeln!(text, "  not tried: {}", computer.not_tried);
    }
    text
}
