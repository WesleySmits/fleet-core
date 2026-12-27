use std::env::var_os;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use fleet::error::{Error, quoted};
use fleet::inventory::{
    Comparison, Contents, Entry, Inventory, Side, State, Subject, compare, difference, find, wanted,
};
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::{Desired, PackageName, ProductId, TargetId};
use fleet::placed::{One, Placed, Places};
use fleet::plan;
use fleet::store::state_root;
use lexopt::{Arg, ValueExt as _};

use super::look::{Spot, look_in, size};
use super::{Reply, config, once, usage};

/// `fleet inventory`, and `fleet inventory diff`. Neither writes anything, also not the
/// lock file, and neither needs a state folder.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut target, mut option, mut words) = (None, None::<OsString>, Vec::new());
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => {
                let value = args.value().map_err(usage)?;
                once(&mut target, "--target", value.parse().map_err(usage)?)?;
            }
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            Arg::Value(word) => words.push(word.string().map_err(usage)?),
            other => return Err(usage(other.unexpected())),
        }
    }
    let one: Option<(ProductId, PackageName)> = match &words[..] {
        [] => None,
        [word, product, skill] if word == "diff" => Some((
            product.parse().map_err(usage)?,
            skill.parse().map_err(usage)?,
        )),
        _ => {
            return Err(usage(
                "expected 'fleet inventory --target ID' or 'fleet inventory diff PRODUCT \
                 PUBLISHER/NAME --target ID'",
            ));
        }
    };
    let target: TargetId = target.ok_or_else(|| usage("--target is missing"))?;
    let root = state_root(|name| var_os(name))?;
    let pinned = wanted(&config::locate(option)?)?;
    let Some(desired) = &pinned.checked.desired else {
        return config::reply(&pinned.checked);
    };
    let Some((product, skill)) = &one else {
        let placed = placed(&root, desired, &target, None, json)?;
        let inventory = compare(desired, &pinned.packages, &target, placed)?;
        return Reply::new(&inventory, text(&inventory));
    };
    let subject = Subject {
        target: &target,
        product,
        skill,
    };
    let name = find(desired, &subject)?;
    let one = One {
        product: product.clone(),
        name,
    };
    let placed = placed(&root, desired, &target, Some(one), json)?;
    let found = difference(&root, &pinned.checked.folder, desired, &subject, placed)?;
    Reply::new(&found, changes(&found))
}

/// What is on this computer, or on another one that this one is paired with.
pub fn placed(
    root: &Path,
    desired: &Desired,
    id: &TargetId,
    one: Option<One>,
    json: bool,
) -> Result<Placed, Error> {
    let about = plan::target(desired, id)?;
    let question = |_: Option<&_>| Question::Placed { one };
    let seen = match about.route {
        Some(_) => look_in(root, &Spot::There(desired, id, about), None, question, json)?,
        None => {
            let places = Places::of(root, desired, id)?;
            look_in(
                root,
                &Spot::Here(Some(about)),
                Some(&places),
                question,
                json,
            )?
        }
    };
    match seen {
        Seen::Placed(placed) => Ok(placed),
        _ => Err(mixed_up()),
    }
}

/// How a state is told to a person.
pub fn word(state: State) -> &'static str {
    match state {
        State::Current => "right already",
        State::Different => "will change",
        State::Missing => "missing",
        State::Edited => "edited there",
        State::Foreign => "not made by Fleet",
        State::Blocked => "cannot be placed",
        State::Unused => "not asked for any more",
        State::External => "not from this configuration",
    }
}

fn text(all: &Inventory) -> String {
    let mut text = format!("Target: {}\n", all.target);
    if let Some(why) = &all.unsettled {
        let _ = writeln!(text, "Nothing can be placed now: {}: {why}", why.code);
    }
    for package in &all.unpinned {
        let word = config::word(package.change);
        let _ = writeln!(text, "Not in fleet.lock yet: {} ({word})", package.name);
    }
    for folder in &all.folders {
        let _ = writeln!(text, "{}: {}", folder.product, quoted(&folder.path));
        if let Some(why) = &folder.error {
            let _ = writeln!(text, "  {}: {why}", why.code);
        }
        let kind = |entry: &&Entry| {
            let is_text = entry.kind == fleet::model::ResourceKind::Instructions;
            entry.product == folder.product && is_text == folder.is_instructions
        };
        for entry in all.items.iter().filter(kind) {
            let name = match &entry.skill {
                Some(skill) => skill.to_string(),
                None => quoted(&entry.name),
            };
            let _ = writeln!(text, "  {name}: {}", word(entry.state));
            if let Some(why) = entry.reason.as_ref().filter(|_| folder.error.is_none()) {
                let _ = writeln!(text, "    {}: {why}", why.code);
            }
        }
    }
    text
}

fn changes(found: &Comparison) -> String {
    let Comparison {
        target,
        product,
        skill,
        state,
        files,
        omitted,
    } = found;
    let mut text = format!("{skill} for {product} on {target}: {}\n", word(*state));
    if files.is_empty() {
        text += "No file differs.\n";
    }
    for file in files {
        let _ = writeln!(text, "\n{}", file.path);
        for (sign, side) in [('-', &file.before), ('+', &file.after)] {
            match side {
                None => {
                    let _ = writeln!(text, "{sign} (no such file)");
                }
                Some(side) => text += &lines(sign, side),
            }
        }
    }
    if *omitted > 0 {
        let _ = writeln!(text, "\nand {omitted} more files");
    }
    text
}

fn lines(sign: char, side: &Side) -> String {
    let why = match &side.contents {
        Contents::Text(text) => {
            // It can hold anything that would change a terminal.
            let line = |line: &str| format!("{sign} {}\n", fleet::error::printable(line));
            return text.lines().map(line).collect();
        }
        Contents::Binary => "not a text",
        Contents::TooLarge => "too large to show",
        Contents::Elsewhere => "only on that computer",
    };
    format!("{sign} ({why}, {})\n", size(side.size))
}
