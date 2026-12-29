use std::collections::BTreeMap;
use std::env::var_os;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, stdin};

use fleet::contract::{MAX_MESSAGE_BYTES, decode};
use fleet::error::{Error, ErrorCode, quoted};
use fleet::failure::{Began, Failure};
use fleet::measure::clock;
use fleet::model::{Change, Code, OFFER_MS, ProductId};
use fleet::pair::{self, Offered};
use fleet::remote::{self, LIMIT};
use fleet::store::state_root;
use lexopt::{Arg, Parser, ValueExt as _};

use super::{Reply, config, no_more, once, terminal, usage};

/// `fleet pair`. Offering and revoking happen on the computer that is managed,
/// accepting on the one that manages it.
pub fn run(mut args: Parser) -> Result<Reply, Failure> {
    let command = match args.next().map_err(usage)? {
        Some(Arg::Value(command)) => command,
        _ => "".into(),
    };
    match command.to_str() {
        Some("offer") => offer(args),
        Some("accept") => accept(args),
        Some("revoke") => revoke(args),
        // Another Fleet reads this. One before 0.5.0 would not understand the rest.
        Some("invite") => invite(args).map_err(|error| Failure {
            error,
            action: None,
        }),
        _ => Err(
            usage("expected 'fleet pair offer', 'fleet pair accept' or 'fleet pair revoke'").into(),
        ),
    }
}

/// Nobody can tell how far it came, and a code works only once.
fn changing(error: Error) -> Failure {
    Failure::during(error, Began::Unknown, false)
}

fn offer(mut args: Parser) -> Result<Reply, Failure> {
    let (mut target, mut owner, mut folders) = (None, None, BTreeMap::new());
    let (mut files, mut changes) = (BTreeMap::new(), &[][..]);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => {
                let value = args.value().map_err(usage)?;
                once(&mut target, "--target", value.parse().map_err(usage)?)?;
            }
            Arg::Long("owner") => {
                let value = args.value().map_err(usage)?;
                once(&mut owner, "--owner", value.parse().map_err(usage)?)?;
            }
            Arg::Long("product") => {
                let value = args.value().map_err(usage)?;
                add(&mut folders, "--product", &value)?;
            }
            Arg::Long("instructions") => {
                let value = args.value().map_err(usage)?;
                add(&mut files, "--instructions", &value)?;
            }
            Arg::Long("allow-changes") => changes = &Change::ALL,
            other => return Err(usage(other.unexpected()).into()),
        }
    }
    let (Some(target), Some(owner)) = (target, owner) else {
        let expected = "fleet pair offer --target ID --owner ID [--product NAME=FOLDER] \
                        [--instructions NAME=FILE] [--allow-changes]";
        return Err(usage(format!("expected '{expected}'")).into());
    };
    let root = state_root(|name| var_os(name))?;
    let enrolment = pair::prepare(&root, &target, &owner, &folders, &files, changes)?;
    let plans = match folders.is_empty() {
        true => String::new(),
        false => format!(
            "  - carry out plans that {owner} approves over there, in exactly these folders. That \
             can also replace a link there that Fleet did not make:\n{}",
            listed(&enrolment.products)
        ),
    };
    let texts = match files.is_empty() {
        true => String::new(),
        false => format!(
            "  - place the general instructions of these products, which tell an AI agent what to \
             do,\n    in exactly these files. That can also replace a link there that Fleet did not \
             make:\n{}",
            listed(&enrolment.instructions)
        ),
    };
    let changes = changes
        .iter()
        .map(|change| format!("  - {}\n", allowed(*change)));
    let changes: String = changes.collect();
    let mut text = format!(
        "This computer is {target}, a {} computer that belongs to {owner}.\n\n\
         Whoever types the code on another computer, and can log in here over SSH, may do this \
         from then on without asking here again:\n\
         \x20 - read what is on this computer and how busy it is, and what runs did\n\
         {plans}{texts}{changes}\n'fleet pair revoke' on this computer ends it.\n",
        enrolment.platform
    );
    if let Some(controller) = pair::controller(&root)? {
        let _ = writeln!(
            text,
            "It is paired with {controller} now. The new pairing replaces that one."
        );
    }
    // It shows a secret after that, so only to a person.
    terminal::ask(&text, "offer this")?;

    let offer = pair::offer(&root, enrolment, clock).map_err(changing)?;
    let minutes = OFFER_MS / 60_000;
    // Only here: standard output can be a file.
    terminal::show(&format!(
        "\nCode: {}\n\nIt works once, in the next {minutes} minutes. Run 'fleet pair accept \
         {target}' on the other computer and type it there. Give it to nobody else.\n",
        offer.code.shown()
    ))
    .map_err(changing)?;
    let offered = Offered {
        enrolment: offer.enrolment,
        expires_at_ms: offer.expires_at_ms,
    };
    let text = "The offer is stored. 'fleet pair revoke' takes it back.\n";
    Reply::new(&offered, text.into()).map_err(changing)
}

/// For another Fleet that is logged in here, so the usage does not name it. It gets what
/// it wants as one line of input, and the answer has the code of the offer. That is only
/// in the document, which `--json` asks for, and never in a text for people.
fn invite(args: Parser) -> Result<Reply, Error> {
    no_more(args)?;
    let mut line = Vec::new();
    // The other side does not close its end, so this cannot wait for that.
    BufReader::new(stdin().take(MAX_MESSAGE_BYTES as u64 + 1))
        .read_until(b'\n', &mut line)
        .map_err(|e| Error::new(ErrorCode::Internal, format!("cannot read the input: {e}")))?;
    let root = state_root(|name| var_os(name))?;
    let invited = pair::invite(&root, &decode(&line)?, clock)?;
    let text = "The offer is stored. 'fleet pair revoke' takes it back.\n";
    Reply::new(&invited, text.into())
}

/// What the controller may do then, for the person who has to allow it.
fn allowed(change: Change) -> &'static str {
    match change {
        Change::StopContainers => {
            "stop the Docker containers that are named over there. One that was made to be \
             removed when it stops is gone then, and that CANNOT BE UNDONE"
        }
        Change::DeleteSnapshots => {
            "remove the local snapshots of Time Machine that are named over there. That CANNOT BE \
             UNDONE"
        }
        Change::ThinSnapshots => {
            "let macOS remove local snapshots of Time Machine to make room. macOS chooses which \
             ones, and that CANNOT BE UNDONE"
        }
        Change::CleanFolders => {
            "delete the build folders and caches that are named over there, if Fleet here finds \
             that they can be made or downloaded again. That CANNOT BE UNDONE"
        }
        Change::RemoveWorktrees => {
            "remove the Git worktrees that are named over there, if Fleet here finds that nothing \
             in them is lost. The branches stay. That CANNOT BE UNDONE"
        }
        Change::SaveWorktrees => {
            "move the changes that no commit has from a Git worktree to a backup on this \
             computer. That can be put back"
        }
        Change::RestoreWorktrees => {
            "put such a backup back in its worktree. That never overwrites anything"
        }
        Change::UpdateTools => {
            "let Homebrew install and update the development tools that are named over there, with \
             what those need. Not what a database or a service here uses. That CANNOT BE UNDONE"
        }
    }
}

/// Reads `NAME=PATH`.
fn add(paths: &mut BTreeMap<ProductId, String>, option: &str, value: &OsStr) -> Result<(), Error> {
    let expected = || {
        usage(format!(
            "{option}: expected a product and a path like codex=/path"
        ))
    };
    let text = value.to_str().ok_or_else(expected)?;
    let (name, path) = text.split_once('=').ok_or_else(expected)?;
    let name: ProductId = name.parse().map_err(usage)?;
    match paths.insert(name.clone(), path.to_owned()) {
        None => Ok(()),
        Some(_) => Err(usage(format!("{option} {name} was given twice"))),
    }
}

fn listed(paths: &BTreeMap<ProductId, String>) -> String {
    let line = |(name, path): (&ProductId, &String)| format!("      {name}: {}\n", quoted(path));
    paths.iter().map(line).collect()
}

fn accept(mut args: Parser) -> Result<Reply, Failure> {
    let (mut target, mut option) = (None, None);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            Arg::Value(id) if target.is_none() => target = Some(id.parse().map_err(usage)?),
            other => return Err(usage(other.unexpected()).into()),
        }
    }
    let target = target.ok_or_else(|| usage("expected 'fleet pair accept TARGET'"))?;
    let checked = config::load(option)?;
    let Some(desired) = &checked.desired else {
        return Ok(config::reply(&checked)?);
    };
    let root = state_root(|name| var_os(name))?;
    remote::can_accept(&root, desired, &target)?;
    let question = format!("The code that 'fleet pair offer' shows on {target} (stays hidden): ");
    let code: Code = terminal::hidden(&question)?.parse()?;
    let enrolment = remote::accept(&root, desired, &target, &code, LIMIT).map_err(changing)?;
    let files = match enrolment.instructions.is_empty() {
        true => String::new(),
        false => format!(
            "Its instruction files:\n{}",
            listed(&enrolment.instructions)
        ),
    };
    let text = format!(
        "Paired with {target}, a {} computer that belongs to {}. Its skills folders:\n{}{files}\
         'fleet status --target {target} --refresh' measures it.\n",
        quoted(&enrolment.platform),
        enrolment.owner,
        listed(&enrolment.products)
    );
    Reply::new(&enrolment, text).map_err(changing)
}

fn revoke(args: Parser) -> Result<Reply, Failure> {
    no_more(args)?;
    let root = state_root(|name| var_os(name))?;
    // Again, it removes what is still there.
    let removing = |e| Failure::resumable(e, Began::Unknown);
    let revoked = pair::revoke(&root).map_err(removing)?;
    let mut text = match (&revoked.controller, revoked.pairing) {
        (Some(name), _) => format!("{name} cannot use this computer any more.\n"),
        (None, true) => "The pairing is gone. It was damaged.\n".into(),
        (None, false) => "This computer was not paired.\n".into(),
    };
    if revoked.offer {
        text += "The offer is gone too.\n";
    }
    Reply::new(&revoked, text).map_err(removing)
}
