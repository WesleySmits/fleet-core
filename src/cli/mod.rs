//! The command line. One file per command; each returns one `Reply`, which is
//! printed as text for people or as one JSON document for programs.

mod add;
mod apply;
mod ask;
mod attention;
mod computer;
mod config;
mod disk;
mod explain;
mod history;
mod inspect;
mod inventory;
mod look;
mod monitor;
mod only;
mod operate;
mod operations;
mod overview;
mod pair;
mod plan;
mod prefer;
mod processes;
mod projects;
mod reconcile;
mod remove;
mod rollback;
mod services;
mod share;
mod snapshots;
mod status;
mod sync;
mod syncs;
mod terminal;
mod text;
mod tools;
mod version;
mod worker;
mod worktrees;

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use fleet::contract::{self, Message};
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::inspect::untold;
use fleet::model::RunId;
use fleet::store::{Store, state_root};
use lexopt::Arg;
use serde::{Deserialize, Serialize};

const USAGE: &str = "\
Usage: fleet <command> [--json]

Commands:
  add HOST [--name ID] [--config PATH] [--ssh-config FILE] [--yes CODE]
                                  Manage another computer from this one: pair with it, write it
                                  into the configuration and place the skills there. HOST is
                                  one that 'ssh' knows, such as alice@laptop.example.com. It
                                  shows everything and asks once. Again, it does what is missing
  apply RUN [--yes CODE]          Show a stored plan, ask for approval and carry it out
  apply --target ID --select skill:NAME [--product ID] [--config PATH] [--yes CODE]
                                  Plan and apply in one, also on a computer behind SSH
  attention [(--all | --target ID) [--config PATH]]
                                  Show what needs a person, the worst first, and what nobody knows:
                                  computers, full disks, services, timers, Docker and Git projects.
                                  It never measures or scans. --all: on every computer
  computer [--target ID [--config PATH]]
                                  Show which computer this is: its system and hardware
  config check [--config PATH]    Check the configuration and its lock file
  config pin [--config PATH]      Bring the lock file in line with the folders of the skills
  disk [--refresh] [--path PATH]... [--target ID [--config PATH]]
                                  Show what takes space on the disks, as it was at the last
                                  scan; --refresh scans first, which can take minutes
  disk clean PATH... [--target ID [--config PATH]] [--dry-run|--review --json|--yes CODE]
                                  Delete these build folders and caches, which cannot be
                                  undone. It shows them and asks first
  explain TARGET skill:NAME [--product ID] [--config PATH]
                                  Say why a skill is or is not there
  inspect RUN                     Say what a run or operation did and what is there now
  inventory --target ID [--config PATH]
                                  Show for each skill and instruction file whether it is on
                                  that computer as the configuration says. It changes nothing
  inventory diff PRODUCT PUBLISHER/NAME --target ID [--config PATH]
                                  Show what the next sync changes in the files of this one
  monitor                         Show whether this computer is measured by itself
  monitor start|stop              Have the system measure it every minute, also while nothing of
                                  Fleet is open, or end that. Nothing keeps running
  monitor once                    One such measurement. The system starts this
  operations                      Show what was started here, also on another computer, and of which
                                  nobody knows how it ended. 'reconcile' finds that out
  pair offer --target ID --owner ID [--product NAME=FOLDER]... [--instructions NAME=FILE]...
             [--allow-changes]
                                  Let another computer manage this one, and show the code for it
  pair accept TARGET [--config PATH]
                                  Use that code on the other computer
  pair revoke                     End what 'pair offer' on this computer began
  plan --target ID --select skill:NAME [--product ID] [--config PATH]
                                  Show and store what installing a skill would change
  processes [--by cpu|memory] [--all] [--target ID [--config PATH]]
                                  Show what runs, and never its arguments
  projects [--refresh] [--all] [--target ID [--config PATH]]
                                  Show the Git projects with their checkouts; --refresh looks
                                  first, --all also shows the hidden ones
  projects park|hide|activate|pin|unpin PROJECT... [--target ID [--config PATH]]
                                  Say what you want to see of a project, by its name or ID
  projects prefer PROJECT [CHECKOUT] [--target ID [--config PATH]]
                                  Choose the checkout, by its ID or path, that stands for it
  projects undo [--target ID [--config PATH]]
                                  Put back the last of these changes
  reconcile RUN                   Finish a run that stopped halfway, or put everything back.
                                  Of an operation it finds out how it ended
  remove PUBLISHER/NAME [--target ID] [--config PATH] [--dry-run]
                                  Take this skill off every computer, after you took it out of
                                  the configuration. 'rollback' puts it back
  rollback RUN [--review | --yes CODE]
                                  Put back what a run or a whole sync changed. --review only
                                  shows it, with the code for a yes to exactly that
  services [--all] [--target ID [--config PATH]]
                                  Show which services and Docker containers run
  services stop NAME... [--target ID [--config PATH]] [--dry-run|--review --json|--yes CODE]
                                  Stop these Docker containers, and no others
  share [--without NAME]... [--review --json|--yes CODE] [--config PATH]
                                  Begin here. Share the skills and general instructions that
                                  your AI tools have already: it writes the configuration and
                                  gives every tool all skills. It shows them and asks first. The
                                  same again for a new skill. --without leaves this skill out,
                                  this time
  snapshots [--target ID [--config PATH]]
                                  Show the snapshots of each volume of a Mac
  snapshots delete UUID... [--target ID [--config PATH]] [--dry-run|--review --json|--yes CODE]
                                  Remove these local snapshots of Time Machine, for good
  snapshots free SIZE [--target ID [--config PATH]] [--dry-run|--review --json|--yes CODE]
                                  Let macOS remove as many of them as it needs to free this,
                                  such as 20GB. It chooses which
  status [--target ID [--config PATH]] [--refresh]
                                  Show processor, memory and disk use; --refresh measures first
  status --history [--target ID [--config PATH]]
                                  Show the average and the highest of the last hour and day
  status --all [--config PATH] [--refresh]
                                  The same for this computer and all targets at once
  sync [--target ID] [--config PATH] [--same] [--take-over] [--dry-run]
                                  Make every computer as the configuration says, without a
                                  question. It gives the ID that 'rollback' undoes it with.
                                  --same also replaces what Fleet did not make, if it is
                                  exactly the same, --take-over does that and replaces every
                                  link, --dry-run only shows what would change
  sync --only TARGET/PRODUCT/PUBLISHER/NAME... [--config PATH] [--review --json|--yes CODE]
                                  Place only these, after it showed what changes and asked.
                                  Give --only once for each
  syncs                           Show earlier syncs, with the ID that 'rollback' needs
  tools [--target ID] [--config PATH]
                                  Show which tools of your configuration Homebrew has, which
                                  are missing or outdated, and what else has the same command
  tools update [NAME...] [--target ID] [--config PATH] [--dry-run|--review --json|--yes CODE]
                                  Let Homebrew install and update these tools, or all that
                                  are missing or outdated. It cannot be undone
  version                         Show the program version, protocol version and platform
  worker                          Answer another Fleet program over standard input and output.
                                  It has no --json: every answer is a document already
  worktrees [--refresh [--pull-requests]] [--target ID [--config PATH]]
                                  Show which worktrees can go and why others stay, with their
                                  size; --refresh looks first, and --pull-requests also asks
                                  GitHub about work that is not merged
  worktrees changes ID [--target ID [--config PATH]]
                                  Show what is in this worktree that no commit has, and never
                                  what is in the files
  worktrees remove ID... [--merged-pull-request|--closed-pull-request|
                   --integrated-pull-request]
                   [--target ID [--config PATH]] [--dry-run|--review --json|--yes CODE]
                                  Remove these worktrees, which cannot be undone; the branches
                                  stay. It looks at them again, shows them and asks first.
                                  With --merged-pull-request only those that GitHub merged and
                                  Git here cannot tell, and with --closed-pull-request only
                                  those that are not merged, and of which GitHub still has the
                                  commit. With --integrated-pull-request only those of a closed
                                  pull request that a merged one lists, if GitHub still has the
                                  commit
  worktrees saved [--target ID [--config PATH]]
                                  Show the backups of such changes, and where they are
  worktrees save ID [--target ID [--config PATH]] [--dry-run|--review --json|--yes CODE]
                                  Move such changes to a backup. The worktree is
                                  then as its last commit
  worktrees restore BACKUP [--target ID [--config PATH]] [--dry-run|--review --json|--yes CODE]
                                  Put such a backup back. It never overwrites anything

--yes CODE is for an agent that has no terminal. Without it, a command that needs a yes shows
what it would do on standard error, changes nothing and gives the code. Show that to the person,
and only if they say yes to it, run the same command again with the code.
";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Help {
    usage: String,
}

impl Message for Help {
    const SCHEMA: &'static str = "fleet.help";
}

/// The complete result of one command.
struct Reply {
    text: String,
    json: String,
    /// Not 0 when the command worked but its answer is not a success.
    exit: u8,
    lost: Lost,
}

/// What was carried out, now or before. Not being able to print a reply must not
/// look as if it was not.
#[derive(Default)]
struct Lost {
    run: Option<RunId>,
    /// Comes before a run, because it covers all of them.
    sync: Option<RunId>,
}

impl Lost {
    fn explain(&self, e: Error) -> Error {
        match (&self.sync, &self.run) {
            (Some(id), _) => sync::untold(id, &e),
            (None, Some(run)) => untold(run, &e),
            (None, None) => e,
        }
    }
}

impl Reply {
    fn new<T: Message>(data: &T, text: String) -> Result<Self, Error> {
        let json = String::from_utf8(contract::encode(data)?)
            .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
        Ok(Self {
            text,
            json: json + "\n",
            exit: 0,
            lost: Lost::default(),
        })
    }
}

pub fn main(mut args: Vec<OsString>) -> ExitCode {
    // Known before anything else, so that every error can be a document too.
    let end = args
        .iter()
        .position(|arg| arg == "--")
        .unwrap_or(args.len());
    let json = args[..end].iter().position(|arg| arg == "--json");
    let json = json.map(|at| args.remove(at)).is_some();
    // Before the command itself, so whoever asks for help never starts anything.
    let end = end - usize::from(json);
    if args[..end].iter().any(|arg| arg == "--help" || arg == "-h") {
        args = vec!["help".into()];
    }

    if args.first().is_some_and(|command| command == "worker") {
        let args = lexopt::Parser::from_args(args.drain(1..));
        return match worker::run(args, json) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => fail(&error.into(), false),
        };
    }
    let reply = match run(args, json) {
        Ok(reply) => reply,
        Err(error) => return fail(&error, json),
    };
    match print(if json { &reply.json } else { &reply.text }) {
        Ok(()) => ExitCode::from(reply.exit),
        // Standard output does not work, so this cannot go there either.
        Err(e) => fail(&reply.lost.explain(e).into(), false),
    }
}

/// `json` is only for a command that shows a part of its text before its end.
fn run(mut args: Vec<OsString>, json: bool) -> Result<Reply, Failure> {
    let command = if args.is_empty() {
        "help".into()
    } else {
        args.remove(0)
    };
    if command == "apply" {
        return apply::run(args).map_err(Failure::told);
    }
    let args = lexopt::Parser::from_args(args);
    match command.to_str() {
        Some("help") => {
            no_more(args)?;
            let help = Help {
                usage: USAGE.into(),
            };
            Ok(Reply::new(&help, USAGE.into())?)
        }
        Some("add") => add::run(args),
        Some("attention") => attention::run(args).map_err(Failure::told),
        Some("computer") => computer::run(args, json).map_err(Failure::told),
        Some("config") => config::run(args),
        Some("disk") => disk::run(args, json).map_err(Failure::told),
        Some("explain") => explain::run(args).map_err(Failure::told),
        Some("inspect") => inspect::run(args).map_err(Failure::told),
        Some("inventory") => inventory::run(args, json).map_err(Failure::told),
        Some("monitor") => monitor::run(args),
        Some("operations") => operations::run(args).map_err(Failure::told),
        Some("pair") => pair::run(args),
        Some("plan") => plan::run(args).map_err(Failure::told),
        Some("processes") => processes::run(args, json).map_err(Failure::told),
        Some("projects") => projects::run(args, json),
        Some("reconcile") => reconcile::run(args),
        Some("remove") => remove::run(args),
        Some("rollback") => rollback::run(args),
        Some("services") => services::run(args, json).map_err(Failure::told),
        Some("share") => share::run(args, json),
        Some("snapshots") => snapshots::run(args, json).map_err(Failure::told),
        Some("status") => status::run(args, json).map_err(Failure::told),
        Some("sync") => sync::run(args, json),
        Some("syncs") => syncs::run(args).map_err(Failure::told),
        Some("tools") => tools::run(args, json).map_err(Failure::told),
        Some("version") => version::run(args).map_err(Failure::told),
        Some("worktrees") => worktrees::run(args, json).map_err(Failure::told),
        _ => Err(usage(format!("unknown command {:?}", command.to_string_lossy())).into()),
    }
}

/// The state folder and the run in it that the only argument names.
fn find(args: lexopt::Parser, expected: &str) -> Result<(PathBuf, Store, RunId), Error> {
    find_with(args, expected, Store::find_run)
}

fn find_with(
    mut args: lexopt::Parser,
    expected: &str,
    look: fn(&Store, &str) -> Result<RunId, Error>,
) -> Result<(PathBuf, Store, RunId), Error> {
    let Some(Arg::Value(prefix)) = args.next().map_err(usage)? else {
        return Err(usage(format!("expected '{expected}'")));
    };
    no_more(args)?;
    let prefix = prefix.to_string_lossy();
    let root = state_root(|name| std::env::var_os(name))?;
    let Some(store) = Store::open_existing(&root)? else {
        let message = format!("there is no plan or journal of a run {prefix} here");
        return Err(Error::new(ErrorCode::UnknownRun, message));
    };
    let run = look(&store, &prefix)?;
    Ok((root, store, run))
}

/// Refuses whatever a command did not take from its arguments.
fn no_more(mut args: lexopt::Parser) -> Result<(), Error> {
    match args.next().map_err(usage)? {
        None => Ok(()),
        Some(arg) => Err(usage(arg.unexpected())),
    }
}

/// Keeps the value of an option and refuses a second one.
fn once<T>(kept: &mut Option<T>, option: &str, value: T) -> Result<(), Error> {
    match kept.replace(value) {
        None => Ok(()),
        Some(_) => Err(usage(format!("{option} was given twice"))),
    }
}

fn usage(reason: impl ToString) -> Error {
    Error::new(ErrorCode::Usage, reason.to_string())
}

/// Reports a failed write instead of panicking when the reader has gone.
fn print(text: &str) -> Result<(), Error> {
    let mut out = std::io::stdout().lock();
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(|e| Error::new(ErrorCode::Internal, format!("cannot write output: {e}")))
}

fn fail(failure: &Failure, json: bool) -> ExitCode {
    let error = &failure.error;
    match Reply::new(failure, String::new()) {
        Ok(reply) if json && print(&reply.json).is_ok() => {}
        _ => {
            let hint = match error.code {
                ErrorCode::Usage => "\nRun 'fleet help' for the commands.",
                _ => "",
            };
            let _ = writeln!(std::io::stderr(), "fleet: {error}{hint}");
        }
    }
    ExitCode::from(error.code.exit_code())
}
