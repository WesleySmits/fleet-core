//! The command line. One file per command; each returns one `Reply`, which is
//! printed as text for people or as one JSON document for programs.

mod version;

use std::ffi::OsString;
use std::io::Write;
use std::process::ExitCode;

use fleet::contract::{self, Message};
use fleet::error::{Error, ErrorCode};
use serde::{Deserialize, Serialize};

const USAGE: &str = "\
Usage: fleet <command> [--json]

Commands:
  version    Show the program version, protocol version and platform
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
}

impl Reply {
    fn new<T: Message>(data: &T, text: String) -> Result<Self, Error> {
        let json = String::from_utf8(contract::encode(data)?)
            .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
        Ok(Self {
            text,
            json: json + "\n",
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

    let result = run(args).and_then(|reply| print(if json { &reply.json } else { &reply.text }));
    finish(result, json)
}

fn run(mut args: Vec<OsString>) -> Result<Reply, Error> {
    let command = if args.is_empty() {
        "help".into()
    } else {
        args.remove(0)
    };
    let args = lexopt::Parser::from_args(args);
    match command.to_str() {
        Some("help" | "--help" | "-h") => {
            no_more(args)?;
            let help = Help {
                usage: USAGE.into(),
            };
            Reply::new(&help, USAGE.into())
        }
        Some("version") => version::run(args),
        _ => Err(usage(format!(
            "unknown command {:?}",
            command.to_string_lossy()
        ))),
    }
}

/// Refuses whatever a command did not take from its arguments.
fn no_more(mut args: lexopt::Parser) -> Result<(), Error> {
    match args.next().map_err(usage)? {
        None => Ok(()),
        Some(arg) => Err(usage(arg.unexpected())),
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

fn finish(result: Result<(), Error>, json: bool) -> ExitCode {
    let Err(error) = result else {
        return ExitCode::SUCCESS;
    };
    match Reply::new(&error, String::new()) {
        Ok(reply) if json => drop(print(&reply.json)),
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
