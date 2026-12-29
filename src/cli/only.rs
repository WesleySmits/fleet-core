use std::collections::{BTreeMap, BTreeSet};
use std::env::var_os;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::panic::resume_unwind;
use std::path::Path;
use std::thread;

use fleet::config::{Change, Location};
use fleet::error::{Error, ErrorCode, printable, quoted};
use fleet::failure::Failure;
use fleet::inventory::{Entry, State};
use fleet::model::{Digest, TargetId};
use fleet::placed::Placed;
use fleet::remote::{that_computer, this_computer};
use fleet::review::{Chosen, Review, Skill, choose};
use fleet::store::{Store, state_root};
use fleet::sync::{Goal, Outcome, Wish};

use super::inventory::placed;
use super::sync::{Did, Placed as Done, alone, place, reply};
use super::terminal::approve;
use super::text::{Text, Yes};
use super::{Reply, config, usage};

/// What the yes does.
const WHAT: &str = "place this";

/// `TARGET/PRODUCT/PUBLISHER/NAME`. No part of it can have a slash.
pub fn goal(text: &OsStr) -> Result<Goal, Error> {
    let expected = || usage("--only: expected TARGET/PRODUCT/PUBLISHER/NAME");
    let text = text.to_str().ok_or_else(expected)?;
    let mut parts = text.splitn(3, '/');
    let mut next = || parts.next().ok_or_else(expected);
    let (target, product, skill) = (next()?, next()?, next()?);
    Ok((
        target.parse().map_err(usage)?,
        product.parse().map_err(usage)?,
        skill.parse().map_err(usage)?,
    ))
}

/// How somebody who has no terminal asks and answers.
pub enum How {
    Review,
    Do(Option<Yes>),
}

impl How {
    pub fn new(review: bool, yes: Option<Yes>, json: bool) -> Result<Self, Error> {
        match review {
            false => Ok(Self::Do(yes)),
            true if !json => Err(usage("--review is only for --json")),
            true if yes.is_some() => Err(usage("--review cannot have --yes")),
            true => Ok(Self::Review),
        }
    }
}

/// `fleet sync --only`. It places what the configuration says for these, and nothing else.
/// The whole of a configuration is the permission for a whole sync. For a part of it,
/// somebody has to see which part that is, so this asks.
pub fn run(location: &Location, goals: &BTreeSet<Goal>, how: &How) -> Result<Reply, Failure> {
    let root = state_root(|name| var_os(name))?;
    let (chosen, mut review) = look(&root, location, goals)?;
    if chosen.pinned.checked.desired.is_none() {
        return Ok(config::reply(&chosen.pinned.checked)?);
    }
    let paired = installations(&root, &chosen, &review)?;
    let text = list(&root, &chosen, &review, &paired)?;
    let has_changes = review.has_changes();
    let yes = match how {
        How::Review => {
            if has_changes {
                review.question = Some(text.shown().to_owned());
                review.approval_code = Some(text.yes(WHAT).to_string());
            }
            return Ok(Reply::new(&review, String::new())?);
        }
        How::Do(None) if !has_changes => {
            let text = format!("{}Nothing was changed.\n", text.shown());
            let mut reply = Reply::new(&review, text)?;
            reply.exit = review.exit_code();
            return Ok(reply);
        }
        How::Do(yes) => yes.as_ref(),
    };
    approve(&text, WHAT, yes)?;

    let store = Store::open(&root)?;
    let _alone = alone(&store)?;
    let (chosen, now) = look(&root, location, goals)?;
    let paired = installations(&root, &chosen, &now)?;
    let is_same = match chosen.pinned.checked.desired {
        Some(_) => list(&root, &chosen, &now, &paired)?.is_for_the_same(&text),
        None => false,
    };
    if !is_same {
        let message = "something in the list changed after it was shown, so nothing was changed. \
                       Look again";
        return Err(Error::new(ErrorCode::NotApproved, message).into());
    }
    let goals = review.goals();
    let wish = Wish {
        these: Some(&goals),
        paired: Some(&paired),
        ..Wish::default()
    };
    match place((&root, &store), location, wish, |at| chosen.pin(at))? {
        Done::Synced(mut synced) => {
            // Somebody chose these too.
            chosen.add_left_out(&now, &mut synced);
            reply(&synced, Did::Place)
        }
        Done::Nothing(pinned) => config::pinned(*pinned),
    }
}

/// Asks all computers at the same time.
fn look(
    root: &Path,
    location: &Location,
    goals: &BTreeSet<Goal>,
) -> Result<(Chosen, Review), Error> {
    let chosen = choose(location, goals)?;
    let seen: Vec<(TargetId, Result<Placed, Error>)> = match &chosen.pinned.checked.desired {
        None => Vec::new(),
        Some(desired) => thread::scope(|threads| {
            let ask = |id: &TargetId| {
                let id = id.clone();
                threads.spawn(move || {
                    let seen = placed(root, desired, &id, None, true);
                    (id, seen)
                })
            };
            let asked: Vec<_> = chosen.targets().into_iter().map(ask).collect();
            let seen = asked.into_iter().map(|thread| thread.join());
            seen.map(|one| one.unwrap_or_else(|panic| resume_unwind(panic)))
                .collect()
        }),
    };
    let review = chosen.review(seen)?;
    Ok((chosen, review))
}

/// The installation of Fleet on each other computer that gets something.
fn installations(
    root: &Path,
    chosen: &Chosen,
    review: &Review,
) -> Result<BTreeMap<TargetId, String>, Error> {
    let desired = chosen.pinned.checked.desired.as_ref();
    let targets = desired.map(|desired| &desired.targets);
    let is_remote = |id| targets.is_some_and(|all| all[id].route.is_some());
    let all = review.computers.iter();
    let all = all.filter(|c| c.skills.iter().any(is_planned) && is_remote(&c.target));
    all.map(|c| Ok((c.target.clone(), that_computer(root, &c.target)?)))
        .collect()
}

/// Everything that the yes is for. What stays as it is can change without a new yes.
fn list(
    root: &Path,
    chosen: &Chosen,
    review: &Review,
    paired: &BTreeMap<TargetId, String>,
) -> Result<Text, Error> {
    let mut text = Text::default();
    text.bind(&(this_computer(root)?, review.changes(), chosen.pins()))?;
    text.bind(paired)?;
    for computer in &review.computers {
        let has_changes = computer.skills.iter().any(is_planned);
        let title = format!("{}\n", computer.target);
        text.append(&match has_changes {
            true => title.into(),
            false => Text::passing(title),
        });
        if let Some(e) = &computer.error {
            let line = format!("  nothing is done here: {}: {e}\n", e.code);
            text.append(&Text::passing(line));
        }
        for skill in &computer.skills {
            let lines = lines(skill);
            text.append(&match is_planned(skill) {
                true => lines.into(),
                false => Text::passing(lines),
            });
        }
    }
    for package in &review.pinned {
        let _ = match package.change {
            Change::Added => writeln!(text, "fleet.lock gets a pin for {}.", package.name),
            Change::Changed => writeln!(
                text,
                "fleet.lock gets the new files of {}. Every other place that has it gets those \
                 with the next 'fleet sync'.",
                package.name
            ),
        };
    }
    Ok(text)
}

fn is_planned(skill: &Skill) -> bool {
    skill.outcome == Outcome::Planned
}

fn lines(skill: &Skill) -> String {
    let mut text = String::new();
    let word = match skill.outcome {
        Outcome::Planned => "place",
        Outcome::Unchanged => "right already",
        _ => "leave alone",
    };
    let _ = writeln!(text, "  {word}: {} for {}", skill.skill, skill.product);
    if let Some(e) = &skill.reason {
        let _ = writeln!(text, "    {}: {e}", e.code);
    }
    if is_planned(skill) {
        let changes = skill.items.iter().filter(|i| i.state != State::Current);
        text.extend(changes.map(change));
    }
    text
}

fn change(item: &Entry) -> String {
    let short = |tree: &Digest| tree.hex()[..8].to_owned();
    let from = item.installed.as_ref();
    let from = from.map_or("nothing".into(), |r| {
        format!("{} ({})", printable(&r.version), short(&r.tree))
    });
    let to = item.desired.as_ref();
    let to = to.map_or("nothing".into(), |w| {
        format!("{} ({})", printable(&w.version), short(&w.tree))
    });
    format!("    {}: {from} becomes {to}\n", quoted(&item.path))
}
