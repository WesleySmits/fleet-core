//! A conversation between two Fleet programs. One asks, the other answers from
//! a closed list and starts nothing. `docs/worker.md` describes the format.

mod client;

use std::io::{self, ErrorKind, Read, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use client::Client;

use crate::contract::{self, MAX_MESSAGE_BYTES, Message, Version};
use crate::error::{Error, ErrorCode, quoted};
use crate::inspect::{RunReport, inspect};
use crate::measure::clock;
use crate::model::{Attempt, Millis, RunId};
use crate::status::{Status, measured};
use crate::store::Store;
use crate::version::{PROTOCOL, ProgramVersion};

const SPOKEN: Version = Version {
    major: PROTOCOL,
    minor: 0,
};

/// Everything that can be asked. None of it names a program, an option or a
/// path, so there is nothing to smuggle one in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// Always the first, and only that.
    Hello {
        protocol: Version,
        /// The version of the program, only to tell people about.
        program: String,
    },
    Observe,
    Inspect {
        run: RunId,
    },
}

impl Message for Request {
    const SCHEMA: &'static str = "fleet.request";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reply {
    Welcome(Welcome),
    Status(Box<Status>),
    RunReport(Box<RunReport>),
    /// The request was refused, or it failed.
    Error(Error),
}

impl Message for Reply {
    const SCHEMA: &'static str = "fleet.reply";
}

/// The texts come from the other side. Quote them before you show them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Welcome {
    pub protocol: Version,
    pub program: String,
    pub platform: String,
    /// The clock of the worker.
    pub now_ms: Millis,
}

/// Answers until the input ends. After an error the conversation is over: the
/// other side was told, if it still listens. `root` is the state folder, which
/// this does not make.
pub fn serve(
    mut input: impl Read,
    mut output: impl Write,
    root: &Path,
    measure: impl Fn() -> Attempt,
) -> Result<(), Error> {
    let mut greeted = false;
    loop {
        let mut end = None;
        let reply = match read_frame(&mut input) {
            Ok(None) => return Ok(()),
            // Nobody can tell any more where the next message begins.
            Err(e) => {
                end = Some(e.clone());
                Err(e)
            }
            Ok(Some(payload)) => match contract::decode(&payload) {
                Ok(Request::Hello { .. }) if greeted => Err(refused("hello was said before")),
                Ok(Request::Hello { protocol, program }) => {
                    match agree(["the worker", "the side that asks"], protocol, &program) {
                        Ok(()) => {
                            greeted = true;
                            Ok(welcome())
                        }
                        Err(e) => {
                            end = Some(e.clone());
                            Err(e)
                        }
                    }
                }
                Ok(_) if !greeted => Err(refused("the first request has to be hello")),
                Ok(Request::Observe) => Ok(Reply::Status(Box::new(measured(&measure, clock)))),
                Ok(Request::Inspect { run }) => report(root, &run),
                Err(e) => Err(e),
            },
        };
        let sent = write_frame(&mut output, &encoded(&reply.unwrap_or_else(Reply::Error))?);
        match (end, sent) {
            (Some(e), _) => return Err(e),
            (None, Ok(())) => {}
            // The other side has gone. That is its right.
            (None, Err(e)) if e.kind() == ErrorKind::BrokenPipe => return Ok(()),
            (None, Err(e)) => return Err(failed("cannot send an answer", e)),
        }
    }
}

fn welcome() -> Reply {
    let this = ProgramVersion::current();
    Reply::Welcome(Welcome {
        protocol: SPOKEN,
        program: this.program,
        platform: this.platform,
        now_ms: clock(),
    })
}

fn report(root: &Path, run: &RunId) -> Result<Reply, Error> {
    let unknown = || {
        let message = format!("there is no plan or journal of a run {run} here");
        Error::new(ErrorCode::UnknownRun, message)
    };
    let store = Store::open_existing(root)?.ok_or_else(unknown)?;
    let (_, report) = inspect(&store, run)?;
    Ok(Reply::RunReport(Box::new(report)))
}

/// An answer that does not fit in one message becomes an error that does.
fn encoded(reply: &Reply) -> Result<Vec<u8>, Error> {
    contract::encode(reply).or_else(|e| contract::encode(&Reply::Error(e)))
}

/// `sides` are the names of this side and the other one.
fn agree(sides: [&str; 2], theirs: Version, program: &str) -> Result<(), Error> {
    if theirs.major == SPOKEN.major {
        return Ok(());
    }
    let message = format!(
        "these two versions of Fleet do not understand each other: {} speaks protocol {}.{} and \
         is version {:?}, {} speaks protocol {}.{} and is version {}",
        sides[0],
        SPOKEN.major,
        SPOKEN.minor,
        env!("CARGO_PKG_VERSION"),
        sides[1],
        theirs.major,
        theirs.minor,
        quoted(program)
    );
    Err(Error::new(ErrorCode::UnsupportedVersion, message))
}

/// The first byte of a message that holds one document.
const DOCUMENT: u8 = b'J';

/// One write, so that nothing can come between the parts.
fn write_frame(output: &mut impl Write, document: &[u8]) -> io::Result<()> {
    let mut frame = vec![DOCUMENT];
    // `contract::encode` gives at most 1 MiB.
    frame.extend((document.len() as u32).to_be_bytes());
    frame.extend(document);
    output.write_all(&frame)?;
    output.flush()
}

/// The next document, or `None` if the input ends where one could begin. Looks
/// at each part before it waits for the next one: the other side may send
/// nothing more.
fn read_frame(input: &mut impl Read) -> Result<Option<Vec<u8>>, Error> {
    let mut kind = [0];
    if fill(input, &mut kind)? == 0 {
        return Ok(None);
    }
    if kind[0] != DOCUMENT {
        let found = kind[0].escape_ascii();
        return Err(refused(&format!(
            "a message begins with J, and this one with {found}"
        )));
    }
    let mut length = [0; 4];
    if fill(input, &mut length)? < length.len() {
        return Err(cut_off());
    }
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_MESSAGE_BYTES {
        let message = format!("a message of {length} bytes, and {MAX_MESSAGE_BYTES} is the most");
        return Err(Error::new(ErrorCode::MessageTooLarge, message));
    }
    let mut document = vec![0; length];
    if fill(input, &mut document)? < length {
        return Err(cut_off());
    }
    Ok(Some(document))
}

/// Reads until the buffer is full or the input ends, and says how far it came.
fn fill(input: &mut impl Read, buffer: &mut [u8]) -> Result<usize, Error> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(failed("cannot read a message", e)),
        }
    }
    Ok(filled)
}

fn cut_off() -> Error {
    refused("the input ended in the middle of a message")
}

fn refused(message: &str) -> Error {
    Error::new(ErrorCode::InvalidMessage, message)
}

fn failed(what: &str, e: io::Error) -> Error {
    Error::new(ErrorCode::Internal, format!("{what}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_that_does_not_fit_becomes_an_error() {
        let fitting = Error::new(ErrorCode::Busy, "later");
        let reply = Reply::Error(fitting);
        assert_eq!(encoded(&reply), contract::encode(&reply));

        let Reply::Welcome(mut large) = welcome() else {
            panic!()
        };
        large.program = "x".repeat(MAX_MESSAGE_BYTES);
        let bytes = encoded(&Reply::Welcome(large)).unwrap();
        assert!(bytes.len() < 1000);
        let Reply::Error(e) = contract::decode(&bytes).unwrap() else {
            panic!()
        };
        assert!(e.to_string().contains("too large"), "{e}");
    }
}
