use std::fmt::Write as _;

use fleet::error::{Error, ErrorCode, quoted};
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::{DevTool, Wish};
use fleet::tools::{Manager, Program, State, ToolState, Tools};
use lexopt::{Arg, ValueExt as _};

use super::look::{Place, look, since, state};
use super::operate::{How, carry_out_at};
use super::{Reply, usage};

/// `fleet tools`, and `fleet tools update`. When it only looks, the exit code is 1 if
/// Homebrew is there and could not be asked.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut how, mut words) = (Place::default(), How::default(), Vec::new());
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Long("dry-run") => how.dry_run()?,
            Arg::Long("review") => how.review(json)?,
            Arg::Long("yes") => how.yes(&mut args)?,
            Arg::Value(word) => words.push(word.string().map_err(usage)?),
            other => return Err(usage(other.unexpected())),
        }
    }
    let is_update = words.first().is_some_and(|word| word == "update");
    if !is_update && (how.is_given() || !words.is_empty()) {
        return Err(usage(
            "expected 'fleet tools' or 'fleet tools update [NAME...]'",
        ));
    }
    place.find_with_config(|root, spot, title, desired| {
        if desired.tools.is_empty() {
            let message = "the configuration names no tools. Add one, such as [tools.gh]";
            return Err(Error::new(ErrorCode::MissingField, message));
        }
        if is_update {
            let wish = wish(&desired.tools, &words[1..])?;
            return carry_out_at(root, &spot, title, &wish, &how, json);
        }
        let tools = desired.tools.clone();
        let seen = look(root, &spot, |_| Question::Tools { tools }, json)?;
        let Seen::Tools(all) = seen else {
            return Err(mixed_up());
        };
        let mut reply = Reply::new(&all, title.to_owned() + &text(&all))?;
        reply.exit = u8::from(all.has_failed());
        Ok(reply)
    })
}

/// The tools with these names, or all of them.
fn wish(all: &[DevTool], names: &[String]) -> Result<Wish, Error> {
    let is_known = |name: &&String| all.iter().any(|tool| tool.name.as_str() == *name);
    if let Some(name) = names.iter().find(|name| !is_known(name)) {
        let message = format!("the configuration names no tool {}", quoted(name));
        return Err(Error::new(ErrorCode::InvalidValue, message));
    }
    let is_asked = |tool: &&DevTool| names.iter().any(|name| name == tool.name.as_str());
    let asked = all.iter().filter(|tool| names.is_empty() || is_asked(tool));
    Ok(Wish::UpdateTools {
        tools: asked.cloned().collect(),
        is_all: names.is_empty(),
    })
}

fn text(all: &Tools) -> String {
    let mut text = String::new();
    for tool in all.tools.data().into_iter().flatten() {
        let _ = writeln!(
            text,
            "{:<16} {:<10} {}",
            tool.name.as_str(),
            tool.state.to_string(),
            versions(tool)
        );
        let _ = writeln!(text, "  {}", command(tool));
    }
    if let Some(homebrew) = all.homebrew.data() {
        let when = since(all.now_ms, homebrew.updated_at_ms);
        let _ = writeln!(text, "Homebrew got its list of versions {when}");
        if all.is_old() {
            text += "  That is old, so there can be newer ones. 'brew update' gets a new list\n";
        }
    }
    text + &state("Homebrew", &all.homebrew) + &state("Tools", &all.tools)
}

fn versions(tool: &ToolState) -> String {
    let newest = tool.newest.as_deref().map(quoted);
    let Some(installed) = &tool.installed else {
        return match newest {
            Some(newest) => format!("not from Homebrew, which has {newest}"),
            None => "nothing known from Homebrew".into(),
        };
    };
    let mut text = quoted(&installed.version);
    if installed.is_outdated {
        let _ = write!(
            text,
            ", newest {}",
            newest.unwrap_or_else(|| "unknown".into())
        );
    }
    if installed.is_pinned {
        text += ", pinned";
    }
    text
}

fn command(tool: &ToolState) -> String {
    let command = &tool.command;
    let Some(Program {
        path,
        real_path,
        manager,
    }) = &tool.found
    else {
        return format!("no {command} was found in the folders that Fleet looks in");
    };
    if tool.state != State::Elsewhere {
        return format!("{command} is {}", quoted(path));
    }
    let by = match manager {
        Manager::Homebrew { formula } => format!("the formula {}", quoted(formula)),
        Manager::Corepack => "corepack".into(),
        Manager::Rustup => "rustup".into(),
        Manager::Pipx => "pipx".into(),
        Manager::Mise => "mise".into(),
        Manager::Volta => "Volta".into(),
        Manager::Nvm => "nvm".into(),
        Manager::System => "the system".into(),
        Manager::App { name } => format!("the app {}", quoted(name)),
        Manager::Unknown => "something that Fleet does not know".into(),
    };
    let real = match path == real_path {
        true => String::new(),
        false => format!(", which is {}", quoted(real_path)),
    };
    format!("{command} comes from {by}: {}{real}", quoted(path))
}
