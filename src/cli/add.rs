use std::collections::{BTreeMap, BTreeSet};
use std::env::{home_dir, var_os};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use fleet::add::{Added, Goods, Pairing, Plan, Rights, Step, Wish, plan};
use fleet::config::{Location, absolute_path, host};
use fleet::error::{Error, ErrorCode, printable, quoted};
use fleet::failure::{Began, Failure};
use fleet::model::{Change, TakeOver};
use fleet::pair::Present;
use fleet::remote::this_computer;
use fleet::store::{Store, state_root};
use fleet::sync::{self, Synced};
use lexopt::{Arg, ValueExt as _};

use super::sync::{Did, Placed, place};
use super::text::Text;
use super::{Reply, config, once, sync as syncing, terminal, usage};

/// `fleet add`. It pairs with another computer, writes it into the configuration and places
/// the skills there. Again, it does what is missing, and nothing if that is nothing.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Failure> {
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
            other => return Err(usage(other.unexpected()).into()),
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
        return Err(Error::new(ErrorCode::MissingFile, message).into());
    }
    let checked = fleet::config::load(&location);
    let Some(desired) = &checked.desired else {
        return Ok(config::reply(&checked)?);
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
    let is_asked = !plan.is_done();
    if is_asked {
        let what = match plan.is_new {
            true => format!("add {}", plan.target),
            false => format!("change this for {}", plan.target),
        };
        let mut text = question(&plan, &location);
        text.bind(&(this_computer(&root)?, plan.whole()))?;
        terminal::approve(&text, &what, yes.as_ref())?;
    }
    // No other sync may see the new target before this one has placed everything.
    let store = Store::open(&root)?;
    let _alone = syncing::alone(&store)?;
    // The same command does what is still to be done.
    let changing = |e| Failure::resumable(e, Began::Unknown);
    if is_asked {
        if plan.installs().is_some() {
            syncing::say(&format!("Putting Fleet on {}", plan.target));
        }
        steps = plan.carry_out(&root, &location).map_err(changing)?;
    }
    finish(plan, steps, (&root, &store), &location).map_err(changing)
}

fn absolute(value: &OsString) -> Result<String, Error> {
    let path = std::path::absolute(value).map_err(usage)?;
    let path = path.to_str().map(absolute_path);
    path.ok_or_else(|| usage("--ssh-config: expected a path of ordinary text"))?
        .map_err(usage)
}

/// Everything that one yes is for: which computer, what comes there and in the
/// configuration, and then what this computer may do there.
fn question(plan: &Plan, location: &Location) -> Text {
    let facts = &plan.seen.facts;
    let mut text = Text::from(format!(
        "\nThe computer behind 'ssh {}' says that it is:\n\
         \x20 name:   {}\n  model:  {}\n  system: {}\n  user:   {}\n",
        plan.route.host,
        quoted(&facts.name),
        quoted(&facts.model),
        quoted(&facts.system),
        quoted(&facts.user)
    ));
    placed(&mut text, plan);
    if let Some(lines) = plan.lines() {
        let path = quoted(&location.path);
        let _ = writeln!(text, "\nNew in {path}:\n");
        for line in lines.lines() {
            // The other computer chose some of the paths.
            let indent = if line.is_empty() { "" } else { "  " };
            let _ = writeln!(text, "{indent}{}", printable(line));
        }
    }
    if let Some(pairing) = &plan.pairing {
        rights(&mut text, plan, pairing);
    }
    text
}

/// What the sync after the yes does.
fn placed(text: &mut Text, plan: &Plan) {
    let Goods {
        skills,
        instructions,
        ..
    } = &plan.goods;
    *text += "\nThis is placed there:\n";
    if let Some(old) = plan.installs() {
        let (path, new) = (quoted(&plan.seen.path), env!("CARGO_PKG_VERSION"));
        let old = old.map_or("as".into(), |old| format!("instead of {} at", quoted(old)));
        let _ = writeln!(text, "  Fleet {new}, a copy of the one here, {old} {path}");
    }
    // Most of the time every tool gets the same.
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (tool, (folder, names)) in skills {
        groups.entry(names).or_default().push((tool, folder));
    }
    for (names, tools) in groups {
        let count = match names.len() {
            0 => "no skill".into(),
            1 => "1 skill".into(),
            count => format!("{count} skills"),
        };
        let mut line = format!("  {count}{}", if names.is_empty() { "" } else { ":" });
        for (name, end) in names.iter().zip((1..names.len()).map(|_| ",").chain([""])) {
            if line.len() + name.as_str().len() > 88 {
                let _ = writeln!(text, "{line}");
                line = "   ".into();
            }
            let _ = write!(line, " {name}{end}");
        }
        let _ = writeln!(text, "{line}");
        for (tool, folder) in tools {
            let _ = writeln!(text, "    for {tool} in {}", quoted(folder));
        }
    }
    if skills.is_empty() {
        *text += "  no skill, because no tool with an AI agent was found there\n";
    }
    if !instructions.is_empty() {
        *text += "  the general instructions, which tell an AI agent what to do\n";
    }
    for (tool, (file, _)) in instructions {
        let _ = writeln!(text, "    for {tool} in {}", quoted(file));
    }
    for (one, other) in &plan.seen.doubles {
        let _ = writeln!(text, "  {one} uses the same folder as {other}");
    }
    *text += "What is there already and exactly the same is taken over, and an older version that \
              Fleet\nplaced is replaced. Anything else stays. fleet.lock here is updated for these \
              skills.\n";
}

/// What the pairing allows, or what is new in it.
fn rights(text: &mut Text, plan: &Plan, pairing: &Pairing) {
    let Rights {
        products,
        instructions,
        changes,
    } = &pairing.new;
    *text += match pairing.is_again {
        true => "\nIt is paired with this computer already. New is that this computer may:\n",
        false => {
            "\nFrom then on this computer may do this there, without a question there:\n  \
             - see what is on it, how busy it is and what Fleet did there\n"
        }
    };
    if !products.is_empty() || !instructions.is_empty() {
        *text += "  - place, change and remove skills and general instructions, only here:\n";
    }
    for tool in products
        .keys()
        .chain(instructions.keys())
        .collect::<BTreeSet<_>>()
    {
        let paths = [products.get(tool), instructions.get(tool)];
        let paths: Vec<_> = paths
            .into_iter()
            .flatten()
            .map(|path| quoted(path))
            .collect();
        let _ = writeln!(text, "      {tool}: {}", paths.join(" and "));
    }
    let (finals, others): (Vec<_>, Vec<_>) = changes
        .iter()
        .map(|change| allowed(*change))
        .partition(|(_, is_final)| *is_final);
    for (title, list) in [
        ("", others),
        (
            "  - this, which CANNOT BE UNDONE and asks you here each time:\n",
            finals,
        ),
    ] {
        let start = if title.is_empty() { "  - " } else { "      " };
        if !list.is_empty() {
            *text += title;
        }
        for (what, _) in list {
            let _ = writeln!(text, "{start}{what}");
        }
    }
    if products.is_empty() && instructions.is_empty() && changes.is_empty() {
        *text += "  - nothing new. Its pairing is made again, because it does not fit any more\n";
    }
    *text += "'fleet pair revoke' on that computer ends it.\n";
    if !pairing.is_again && plan.seen.present != Present::Nothing {
        let controller = plan.seen.controller.as_ref();
        let controller = controller.map_or("another computer", |name| name.as_str());
        let _ = writeln!(
            text,
            "\nIt is paired with {controller} now. That ends: the new pairing replaces it."
        );
    }
}

/// The same as in the question of `fleet pair offer`, in fewer words. Also whether it
/// cannot be undone.
fn allowed(change: Change) -> (&'static str, bool) {
    match change {
        Change::StopContainers => (
            "stop Docker containers that you name. One made to be removed when it stops is gone\n    \
             then, which CANNOT BE UNDONE and asks you here first",
            false,
        ),
        Change::DeleteSnapshots => ("remove local Time Machine snapshots that you name", true),
        Change::ThinSnapshots => (
            "let macOS remove such snapshots to make room. macOS chooses which",
            true,
        ),
        Change::CleanFolders => (
            "delete build folders and caches that you name, if Fleet there finds that they can\n      \
             be made or downloaded again",
            true,
        ),
        Change::RemoveWorktrees => (
            "remove Git worktrees that you name, if Fleet there finds that nothing in them is\n      \
             lost. The branches stay",
            true,
        ),
        Change::SaveWorktrees => (
            "move changes that no commit has from a Git worktree to a backup there",
            false,
        ),
        Change::RestoreWorktrees => (
            "put such a backup back, which never overwrites anything",
            false,
        ),
        Change::UpdateTools => (
            "let Homebrew install and update tools that you name, with what those need, but not\n      \
             what a database or service there uses",
            true,
        ),
    }
}

/// Places the skills, also if nothing had to be added: the last time can have stopped
/// before that.
fn finish(
    plan: Plan,
    steps: Vec<Step>,
    at: (&Path, &Store),
    location: &Location,
) -> Result<Reply, Error> {
    let id = &plan.target;
    let mut text = match (plan.is_new, steps.is_empty()) {
        (true, _) => format!("{id} was added.\n"),
        (false, false) => format!("{id} was changed.\n"),
        (false, true) => format!("{id} was added before, and nothing is missing.\n"),
    };
    let wish = sync::Wish {
        only: Some(id),
        take_over: TakeOver::Same,
        ..sync::Wish::default()
    };
    let unplaced = |Failure { error: e, .. }: Failure| {
        let message = format!(
            "{e}. {id} is paired and in the configuration, but its skills are not certain to be \
             there. To go on, run the same command again"
        );
        Error::new(e.code, message)
    };
    let synced: Synced =
        match place(at, location, wish, |location| plan.pin(location)).map_err(unplaced)? {
            Placed::Synced(synced) => synced,
            Placed::Nothing(_) => {
                let message = "the configuration has a problem, which 'fleet config check' shows";
                return Err(unplaced(
                    Error::new(ErrorCode::InvalidValue, message).into(),
                ));
            }
        };
    let placed = syncing::reply(&synced, Did::Place).map_err(|failure| failure.error)?;
    text += &placed.text;
    let added = Added {
        target: plan.target,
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
