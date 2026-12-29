use std::env::var_os;
use std::fmt::Write as _;
use std::path::Path;

use fleet::apply::reconcile;
use fleet::error::{Error, ErrorCode, quoted};
use fleet::failure::{Began, Failure};
use fleet::measure::clock;
use fleet::model::TakeOver;
use fleet::remote::this_computer;
use fleet::share::{
    Common, Edit, Found, Here, Look, NewText, ShareReview, Skill, Tool, known, look, write,
};
use fleet::store::{Store, state_root};
use fleet::sync::{Synced, Wish, sync};
use lexopt::{Arg, ValueExt as _};

use super::look::size;
use super::only::How;
use super::sync::{Did, alone, started};
use super::terminal::approve;
use super::text::Text;
use super::{Reply, config, once, usage};

/// What the yes does.
const WHAT: &str = "share this";

/// `fleet share`. It looks what the AI tools here have, asks once, writes that in the
/// configuration, and then does what `fleet sync --same` does.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Failure> {
    let (mut option, mut yes, mut without) = (None, None, Vec::new());
    let mut review = false;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            Arg::Long("yes") => {
                let code = args.value().map_err(usage)?;
                once(&mut yes, "--yes", code.parse().map_err(usage)?)?;
            }
            Arg::Long("review") => review = true,
            Arg::Long("without") => {
                let name = args.value().map_err(usage)?;
                without.push(name.string().map_err(usage)?);
            }
            other => return Err(usage(other.unexpected()).into()),
        }
    }
    let how = How::new(review, yes, json)?;
    let root = state_root(|name| var_os(name))?;
    let here = Here {
        root: &root,
        location: &config::locate(option)?,
        env: &|name| var_os(name),
        without: &without,
    };
    let found = match look(&here)? {
        Look::Broken(checked) => {
            let mut reply = config::reply(&checked)?;
            reply.text += "Nothing was shared.\n";
            return Ok(reply);
        }
        Look::Found(found) => *found,
    };
    let has_question = found.has_news() && !matches!(found.edit, Edit::ByHand(_));
    let yes = match how {
        How::Do(yes) => yes,
        How::Review => {
            let question = has_question.then(|| question(&root, &found)).transpose()?;
            let is_by_hand = matches!(found.edit, Edit::ByHand(_));
            let review = ShareReview {
                question: question.as_ref().map(|text| text.shown().to_owned()),
                approval_code: question.map(|text| text.yes(WHAT).to_string()),
                share: found.answer(None),
            };
            let mut reply = Reply::new(&review, String::new())?;
            if is_by_hand {
                reply.exit = ErrorCode::InvalidValue.exit_code();
            }
            return Ok(reply);
        }
    };
    if let Edit::ByHand(lines) = &found.edit {
        let text = by_hand(&found, lines);
        let mut reply = Reply::new(&found.answer(None), text)?;
        reply.exit = ErrorCode::InvalidValue.exit_code();
        return Ok(reply);
    }
    if !has_question {
        let text = nothing(&here, &found)?;
        return Ok(Reply::new(&found.answer(None), text)?);
    }
    approve(&question(&root, &found)?, WHAT, yes.as_ref())?;
    let (found, synced) = carry_out(&here, found)?;
    // It is done, and only cannot be shown.
    reply(found, synced).map_err(|e| Failure::resumable(e, Began::Yes))
}

fn question(root: &Path, found: &Found) -> Result<Text, Error> {
    let mut text = list(found);
    // The list leaves out the files of each skill, and what is in them.
    text.bind(&(this_computer(root)?, found))?;
    Ok(text)
}

/// The caller asked. Looks again first, because a yes is only for what was shown.
fn carry_out(here: &Here, shown: Found) -> Result<(Found, Synced), Failure> {
    let store = Store::open(here.root)?;
    let _alone = alone(&store)?;
    if !matches!(look(here)?, Look::Found(now) if *now == shown) {
        let message = "something in the list changed after it was shown, so nothing was changed. \
                       Look again with 'fleet share'";
        return Err(Error::new(ErrorCode::NotApproved, message).into());
    }
    // From here on it is finished by the next one, wherever it stops.
    let changing = |e| Failure::resumable(e, Began::Unknown);
    if let Some(run) = &shown.halfway {
        reconcile(&store, here.root, run, clock).map_err(changing)?;
    }
    let pinned = write(&shown, here.location).map_err(changing)?;
    // Skills that are in it already and only wait to be placed change nothing in it.
    let is_written = shown.edit != Edit::Nothing || !pinned.packages.is_empty();
    let written = |e: Error| {
        if !is_written {
            return changing(e);
        }
        let next = match e.code {
            ErrorCode::NotDurable | ErrorCode::OutcomeUnknown => "",
            _ => ". Run 'fleet share' again to go on",
        };
        let message = format!("{e}; the configuration was written already{next}");
        Failure::resumable(Error::new(e.code, message), Began::Yes)
    };
    let Some(desired) = pinned.checked.desired else {
        return Err(written(Error::new(ErrorCode::Internal, "no configuration")));
    };
    let sources = pinned.checked.folder.to_string_lossy();
    let wish = Wish {
        take_over: TakeOver::Same,
        these: Some(&shown.goals),
        ..Wish::default()
    };
    let synced = sync(here.root, &store, &desired, &sources, wish, &started);
    let mut synced = synced.map_err(written)?;
    synced.pinned = pinned.packages;
    Ok((shown, synced))
}

fn reply(found: Found, synced: Synced) -> Result<Reply, Error> {
    let done = super::sync::reply(&synced, Did::Place).map_err(|failure| failure.error)?;
    let config = folder(&found);
    let mut text = done.text;
    if synced.id.is_some() {
        text += "That puts back what was there before. The configuration stays, so the next \
                 'fleet sync' places it again.\n";
    }
    text += "\nWhat is next:\n";
    if found.has_more {
        text += "  'fleet sync' has more to do: the configuration asks for more than this.\n";
    }
    let _ = write!(
        text,
        "  \
         To change a skill or a text, edit it in {} and run 'fleet sync'.\n  \
         To share a new one, run 'fleet share' again.\n  \
         For another computer, run 'fleet add NAME'.\n  \
         Before that folder goes to Git or to anybody else, look for passwords in it.\n",
        near(config)
    );
    let reply = Reply::new(&found.answer(Some(synced)), text);
    let mut reply = reply.map_err(|e| done.lost.explain(e))?;
    (reply.exit, reply.lost) = (done.exit, done.lost);
    Ok(reply)
}

/// The folder of the configuration.
fn folder(found: &Found) -> &str {
    let parts = found.config.rsplit_once('/');
    parts.map_or(&found.config, |(folder, _)| folder)
}

/// A path in a list for people: the home folder is `~` in there.
fn near(path: &str) -> String {
    let home = var_os("HOME").and_then(|home| home.into_string().ok());
    let below = home.and_then(|home| path.strip_prefix(&*home));
    match below.filter(|below| below.starts_with('/')) {
        Some(below) => quoted(&format!("~{below}")),
        None => quoted(path),
    }
}

/// Everything that the yes is for.
fn list(found: &Found) -> Text {
    let mut text = Text::from(tools(found));
    if !found.skills.is_empty() {
        text += "\nNew skills to share. Each goes to every tool above:\n";
    }
    for skill in &found.skills {
        text += &line(skill);
    }
    if found.old_skill.is_some() {
        text += "\nThe skill that comes with Fleet gets a newer text. You did not edit it.\n";
    }
    if !found.texts.is_empty() {
        text += &instructions(found);
    }
    if !found.waiting.is_empty() {
        text += "\nThe configuration has these already, and they are placed too:\n";
    }
    for one in &found.waiting {
        // The folder of a skill is above. The file of a text is not.
        let at = match one.is_text() {
            true => format!(" {}", near(&one.at)),
            false => String::new(),
        };
        let _ = writeln!(text, "  {} for {}{at}", one.name, one.tool);
        text += &links(&one.link);
    }
    if !found.required.is_empty() {
        let names: Vec<_> = found.required.iter().collect();
        let _ = writeln!(
            text,
            "\nSkills above require these, so they are placed too: {}.",
            and(&names)
        );
    }
    text += &left_alone(found);
    if let Some(run) = &found.halfway {
        let _ = writeln!(
            text,
            "\nAn earlier run stopped halfway: {run}. Fleet first finishes it or puts everything \
             back."
        );
    }
    if !found.others.is_empty() {
        let others = and(&found.others);
        let _ = writeln!(
            text,
            "\nOther computers with the same profile get the new skills too: {others}."
        );
    }
    let _ = writeln!(text, "\nWhat happens:\n  {}", copied(found));
    if !found.repinned.is_empty() {
        let names = and(&found.repinned);
        let _ = writeln!(
            text,
            "  Fleet brings fleet.lock in line with the files of {names}."
        );
    }
    text += "  Every tool gets links to these copies. What was in that place is kept, and\n  \
             'fleet rollback' puts it back. The ID for that comes at the end.\n";
    if found.has_more {
        text += "  'fleet sync' has more to do: the configuration also asks for something that is not\n  \
                 in this list.\n";
    }
    text
}

/// Which tools there are, with their folders.
fn tools(found: &Found) -> String {
    let mut text = String::from("AI tools on this computer:\n");
    let width = found.tools.iter().map(|tool| tool.name.as_str().len());
    let width = width.max().unwrap_or(0);
    for Tool {
        name,
        skills,
        is_missing,
        ..
    } in &found.tools
    {
        let made = if *is_missing {
            " (Fleet makes this folder)"
        } else {
            ""
        };
        let _ = writeln!(text, "  {:width$}  {}{made}", name.as_str(), near(skills));
    }
    text
}

fn line(skill: &Skill) -> String {
    let from = (!skill.had_by.is_empty()).then(|| format!("from {}", and(&skill.had_by)));
    let new = (!skill.new_for.is_empty()).then(|| format!("new for {}", and(&skill.new_for)));
    let both: Vec<_> = from.into_iter().chain(new).collect();
    let what = match skill.from.is_empty() {
        true => ", which comes with Fleet and teaches an agent to use it",
        false => "",
    };
    let line = format!("  {}{what}: {}\n", skill.name, both.join("; "));
    line + &links(&skill.links)
}

/// Where the links lead that make place for one of Fleet.
fn links<'a>(to: impl IntoIterator<Item = &'a String>) -> String {
    let line = |to: &String| {
        format!(
            "    That is a link to {}. Edits there no longer count.\n",
            near(to)
        )
    };
    to.into_iter().map(line).collect()
}

fn and(names: &[impl ToString]) -> String {
    let names: Vec<_> = names.iter().map(ToString::to_string).collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// The texts, and the file of each tool that gets one, but not what they say.
fn instructions(found: &Found) -> String {
    let mut text = String::from("\nGeneral instructions. ");
    text += match found.common_text {
        Common::All => "Every tool gets this text:\n",
        Common::AllButTheEnd => {
            "Only the empty space at the end differs, so each tool keeps\nexactly its own text:\n"
        }
        Common::Unknown => {
            "Another tool has some that Fleet leaves alone, so nobody else\ngets this text:\n"
        }
        Common::Nothing => "The tools do not have the same, so each keeps exactly its own text:\n",
    };
    for NewText { shown, .. } in &found.texts {
        let parts: Vec<_> = shown.parts.iter().map(|part| quoted(part)).collect();
        let _ = writeln!(text, "  {}:", and(&parts));
        for (tool, file) in shown.had_by.iter().zip(&shown.from) {
            let _ = writeln!(text, "    from {tool} {}", near(file));
        }
        text += &links(&shown.links);
        for (tool, file) in shown.new_for.iter().zip(&shown.to) {
            let _ = writeln!(text, "    new for {tool} {}", near(file));
        }
        if shown.has_import && !shown.new_for.is_empty() {
            text += "    It takes in another file with '@'. Not every tool can do that.\n";
        }
    }
    if matches!(found.common_text, Common::AllButTheEnd | Common::Nothing) {
        let _ = writeln!(
            text,
            "  To make one of them later, name the same file under 'parts' for each tool in\n  \
             {}, and run 'fleet sync'.",
            near(&found.config)
        );
    }
    if !found.without_text.is_empty() {
        let _ = writeln!(
            text,
            "  Without a text, as now: {}",
            and(&found.without_text)
        );
    }
    text
}

/// What is written.
fn copied(found: &Found) -> String {
    let new = found.skills.iter().filter(|skill| !skill.is_copied);
    let files = new.flat_map(|skill| &skill.files);
    let (count, bytes) = files.fold((0, 0), |(count, bytes), file| {
        (count + 1, bytes + file.size)
    });
    let new = found.texts.iter().filter(|text| !text.shown.is_copied);
    let (count, bytes) = new.fold((count, bytes), |(count, bytes), text| {
        (count + 1, bytes + text.shown.size)
    });
    let config = near(&found.config);
    let word = if found.is_new { "makes" } else { "adds to" };
    if found.edit == Edit::Nothing {
        return format!("Fleet does not change {config}.");
    }
    if count == 0 {
        return format!("Fleet {word} {config}.");
    }
    let has_some = found.skills.iter().any(|skill| skill.is_copied)
        || found.texts.iter().any(|text| text.shown.is_copied);
    let what = match has_some {
        true => "what is not there yet",
        false => "all this",
    };
    format!(
        "Fleet {word} {config}\n  and puts copies of {what} next to it: {count} {}, {}.",
        if count == 1 { "file" } else { "files" },
        size(bytes)
    )
}

fn left_alone(found: &Found) -> String {
    let mut text = String::new();
    if !found.left_alone.is_empty() {
        text += "\nLeft alone:\n";
    }
    for left in &found.left_alone {
        let what = match left.what.parse::<fleet::model::TargetId>() {
            Ok(name) => name.to_string(),
            Err(_) => quoted(&left.what),
        };
        let _ = writeln!(text, "  {what}: {}", left.reason);
        for path in &left.paths {
            let _ = writeln!(text, "    {}", near(path));
        }
    }
    text
}

/// For when there is nothing to say yes to.
fn nothing(here: &Here, found: &Found) -> Result<String, Error> {
    let mut text = String::new();
    if found.tools.is_empty() && !found.left_alone.is_empty() {
        text += "There is no AI tool here that Fleet can use.\n";
    } else if found.tools.is_empty() {
        text += "There is no AI tool here that Fleet knows. It looked for:\n";
        for (name, folder) in known(here)? {
            let _ = writeln!(text, "  {name}: {}", near(&folder.to_string_lossy()));
        }
    } else {
        text += "There is nothing new to share.\n";
        text += &tools(found);
        if found.left_alone.is_empty() && !found.has_more {
            let _ = writeln!(
                text,
                "A skill is a folder with a SKILL.md, for example {}.",
                near(&format!("{}/my-skill/SKILL.md", found.tools[0].skills))
            );
        }
    }
    text += &left_alone(found);
    if found.has_more {
        text += "'fleet sync' has more to do.\n";
    }
    Ok(text + "Nothing was changed.\n")
}

/// For a configuration that Fleet cannot add to.
fn by_hand(found: &Found, lines: &str) -> String {
    let mut text = format!(
        "Fleet cannot safely add to {}, because of how it is written. Nothing was changed.\n",
        quoted(&found.config)
    );
    let new: Vec<_> = found.skills.iter().filter(|s| !s.is_copied).collect();
    if !new.is_empty() {
        let to = quoted(&format!("{}/skills", folder(found)));
        let _ = writeln!(
            text,
            "\nTo do it yourself, first copy these folders to {to}:"
        );
    }
    for skill in new {
        let _ = writeln!(text, "  {}", quoted(&skill.from[0]));
    }
    for NewText { shown, .. } in found.texts.iter().filter(|text| !text.shown.is_copied) {
        let (from, to) = (quoted(&shown.from[0]), folder(found));
        let to = quoted(&format!("{to}/{}", shown.parts[0]));
        let _ = writeln!(text, "\nCopy {from} to {to}.");
    }
    let _ = write!(
        text,
        "\nThen make sure that these lines are in it, together with what is there:\n{lines}\n\
         Then run 'fleet sync --same'.\n"
    );
    text + &left_alone(found)
}
