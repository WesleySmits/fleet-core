use std::env::{home_dir, var_os};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use fleet::add::{Added, Plan, Step, Wish, plan};
use fleet::config::{Location, absolute_path, host};
use fleet::error::{Error, ErrorCode, quoted};
use fleet::model::TakeOver;
use fleet::pair::Present;
use fleet::remote::this_computer;
use fleet::store::state_root;
use fleet::sync::{self, Synced};
use lexopt::{Arg, ValueExt as _};

use super::sync::{Did, Placed, place};
use super::text::Text;
use super::{Reply, config, once, pair, sync as syncing, terminal, usage};

/// `fleet add`. It pairs with another computer, writes it into the configuration and places
/// the skills there. Again, it does what is missing, and nothing if that is nothing.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Error> {
    let (mut to, mut name, mut option) = (None, None, None);
    let (mut ssh_config, mut yes) = (None, None);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("name") => {
                let value = args.value().map_err(usage)?;
                once(&mut name, "--name", value.parse().map_err(usage)?)?;
            }
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            Arg::Long("ssh-config") => {
                let value = args.value().map_err(usage)?;
                once(&mut ssh_config, "--ssh-config", absolute(&value)?)?;
            }
            Arg::Long("yes") => {
                let value = args.value().map_err(usage)?;
                once(&mut yes, "--yes", value.parse().map_err(usage)?)?;
            }
            Arg::Value(value) if to.is_none() => {
                to = Some(host(&value.string().map_err(usage)?).map_err(usage)?);
            }
            other => return Err(usage(other.unexpected())),
        }
    }
    let expected = "expected 'fleet add HOST', with a host that 'ssh' knows, such as \
                    alice@laptop.example.com";
    let to = to.ok_or_else(|| usage(expected))?;
    let location = config::locate(option)?;
    if !Path::new(&location.path).exists() {
        let message = format!(
            "there is no configuration at {} yet; run 'fleet share' first, which makes it from \
             the skills on this computer",
            location.path
        );
        return Err(Error::new(ErrorCode::MissingFile, message));
    }
    let checked = fleet::config::load(&location);
    let Some(desired) = &checked.desired else {
        return config::reply(&checked);
    };
    let root = state_root(|name| var_os(name))?;
    let home = home_dir().ok_or_else(|| usage("HOME is not set"))?;
    let wish = Wish {
        host: &to,
        name: name.as_ref(),
        ssh_config: ssh_config.as_deref(),
    };
    syncing::say(&format!("Looking at {to}"));
    let plan = plan(&root, &home, &location, desired, wish, syncing::say)?;
    let mut steps = Vec::new();
    if !plan.is_done() {
        let what = match plan.is_new {
            true => format!("add {}", plan.target),
            false => format!("change this for {}", plan.target),
        };
        let mut text = question(&plan, &location);
        text.bind(&(this_computer(&root)?, plan.whole()))?;
        terminal::approve(&text, &what, yes.as_ref())?;
        steps = plan.carry_out(&root)?;
    }
    finish(plan, steps, &location)
}

fn absolute(value: &OsString) -> Result<String, Error> {
    let path = std::path::absolute(value).map_err(usage)?;
    let path = path.to_str().map(absolute_path);
    path.ok_or_else(|| usage("--ssh-config: expected a path of ordinary text"))?
        .map_err(usage)
}

/// Everything that one yes is for.
fn question(plan: &Plan, location: &Location) -> Text {
    let (id, facts) = (&plan.target, &plan.seen.facts);
    let mut text = Text::from(format!(
        "\nThe computer behind 'ssh {}' says that it is:\n\
         \x20 name:   {}\n  model:  {}\n  system: {}\n  user:   {}\n",
        plan.route.host,
        quoted(&facts.name),
        quoted(&facts.model),
        quoted(&facts.system),
        quoted(&facts.user)
    ));
    if let Some(pairing) = &plan.pairing {
        let new = &pairing.new;
        text += match pairing.is_again {
            true => "\nIt is paired with this computer already. New is that this computer may:\n",
            false => {
                "\nFrom then on this computer may do this there, and nobody has to allow it there \
                 again.\nWhat cannot be undone still asks here each time:\n  \
                 - read what is on that computer and how busy it is, and what runs did\n"
            }
        };
        if !new.products.is_empty() {
            let _ = write!(
                text,
                "  - place, change and remove skills in exactly these folders:\n{}",
                pair::listed(&new.products)
            );
        }
        if !new.instructions.is_empty() {
            let _ = write!(
                text,
                "  - place the general instructions of these products, which tell an AI agent \
                 what to do,\n    in exactly these files, as soon as your configuration has \
                 them:\n{}",
                pair::listed(&new.instructions)
            );
        }
        for change in &new.changes {
            let _ = writeln!(text, "  - {}", pair::allowed(*change, ["here", "there"]));
        }
        if new.products.is_empty() && new.instructions.is_empty() && new.changes.is_empty() {
            text +=
                "  - nothing new. Its pairing is made again, because it does not fit any more\n";
        }
        text += "'fleet pair revoke' on that computer ends it.\n";
        if !pairing.is_again && plan.seen.present != Present::Nothing {
            let controller = plan.seen.controller.as_ref();
            let controller = controller.map_or("another computer", |name| name.as_str());
            let _ = writeln!(
                text,
                "\nIt is paired with {controller} now. That ends: the new pairing replaces it."
            );
        }
    }
    if plan.is_new || !plan.products.is_empty() || !plan.instructions.is_empty() {
        let _ = writeln!(
            text,
            "\nNew in the configuration {}, at its end:",
            quoted(&location.path)
        );
        if plan.is_new || !plan.products.is_empty() {
            let _ = write!(
                text,
                "  - {id} with these tools:\n{}",
                pair::listed(&plan.products)
            );
        }
        if plan.is_new && plan.products.is_empty() {
            text += "      none was found, so no skill goes there\n";
        }
        if !plan.instructions.is_empty() {
            let _ = write!(
                text,
                "  - the general instructions of these tools, with the same parts as on this \
                 computer:\n{}",
                pair::listed(&plan.instructions)
            );
        }
        for (one, other) in &plan.seen.doubles {
            let _ = writeln!(text, "      {one} uses the same folder as {other}");
        }
        text += "After that, what the configuration has for it is placed there. What is there\n\
                 already and is exactly the same is taken over, and anything else stays.\n";
    }
    text
}

/// Places the skills, also if nothing had to be added: the last time can have stopped
/// before that.
fn finish(plan: Plan, steps: Vec<Step>, location: &Location) -> Result<Reply, Error> {
    let id = plan.target;
    let mut text = match (plan.is_new, steps.is_empty()) {
        (true, _) => format!("{id} was added.\n"),
        (false, false) => format!("{id} was changed.\n"),
        (false, true) => format!("{id} was added before, and nothing is missing.\n"),
    };
    let wish = sync::Wish {
        only: Some(&id),
        take_over: TakeOver::Same,
        is_dry_run: false,
        remove: None,
    };
    let unplaced = |e: Error| {
        let message = format!(
            "{e}. {id} is paired and in the configuration, but its skills are not certain to be \
             there. To go on, run the same command again"
        );
        Error::new(e.code, message)
    };
    let synced: Synced = match place(location, wish).map_err(unplaced)? {
        Placed::Synced(synced) => synced,
        Placed::Nothing(_) => {
            let message = "the configuration has a problem, which 'fleet config check' shows";
            return Err(unplaced(Error::new(ErrorCode::InvalidValue, message)));
        }
    };
    let placed = syncing::reply(&synced, Did::Place)?;
    text += &placed.text;
    let added = Added {
        target: id,
        ssh: plan.route.host,
        computer: plan.seen.facts,
        steps,
        sync: synced,
    };
    let reply = Reply::new(&added, text).map_err(|e| placed.lost.explain(e))?;
    Ok(Reply {
        exit: placed.exit,
        lost: placed.lost,
        ..reply
    })
}
