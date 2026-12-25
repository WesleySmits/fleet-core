//! Puts a copy of the running program on another computer, in one step at its end. So there
//! is the old one, or the whole new one, and never a part of it.

use std::fs;
use std::io::{Read, Write};

use serde::{Serialize, Serializer};

use super::look::{SCRIPT as LOOK, Seen, word};
use crate::contract::encode;
use crate::error::{Error, ErrorCode, quoted};
use crate::model::{Digest, Nonce};
use crate::plan::random;
use crate::remote::LIMIT;
use crate::ssh::{self, Way};
use crate::version::ProgramVersion;

const SCRIPT: &str = include_str!("put.sh");

/// So much at a time, and after each part the time starts again.
const PART: usize = 256 * 1024;

/// The most that a login script and the answer may print.
const MAX_ANSWER: usize = 64 * 1024;

/// The running program, and what it replaces there.
pub struct Copy {
    bytes: Vec<u8>,
    sum: Digest,
    /// What the Fleet that is there says about its version. Empty if there is none.
    old: String,
}

impl Serialize for Copy {
    fn serialize<S: Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        (&self.sum, &self.old).serialize(to)
    }
}

impl Copy {
    pub fn of_this(old: String) -> Result<Self, Error> {
        let read = std::env::current_exe().and_then(fs::read);
        let bytes = read.map_err(|e| {
            let message = format!("cannot read the program that runs now, to copy it: {e}");
            Error::new(ErrorCode::Internal, message)
        })?;
        let sum = Digest::of(&bytes);
        Ok(Self { bytes, sum, old })
    }

    /// Only to the computer that was seen.
    pub fn put(&self, way: Way<'_>, seen: &Seen) -> Result<(), Error> {
        let (path, machine) = (&*seen.path, &seen.machine);
        let marker = String::from(Nonce::from_random(random()?));
        let version = encode(&ProgramVersion::current())?;
        let id = machine.installation.clone().map(String::from);
        let start = format!(
            "marker={marker} fleet={} size={} sum={} new={} old={} was_boot={} was_id={}\n{LOOK}{SCRIPT}put; exit\n",
            word(path),
            self.bytes.len(),
            self.sum.hex(),
            word(&String::from_utf8_lossy(&version)),
            word(&self.old),
            word(&machine.boot),
            id.unwrap_or_default()
        );
        ssh::shell(way, "/bin/sh", LIMIT, |mut connection| {
            let mut answer = Answer::new(&marker);
            let sent = connection.write_all(start.as_bytes());
            let mut said = answer.next(connection)?;
            sent.map_err(failed)?;
            if said == "ready" {
                let mut parts = self.bytes.chunks(PART);
                // If this goes wrong, the script can say why.
                let sent = parts.try_for_each(|part| {
                    connection.write_all(part)?;
                    connection.time_to_arrive();
                    Ok(())
                });
                said = answer.next(connection)?;
                sent.map_err(failed)?;
            }
            finished(&said, path)
        })
    }
}

fn failed(e: std::io::Error) -> Error {
    let message = format!("cannot use the connection: {e}");
    Error::new(ErrorCode::Internal, message)
}

fn finished(said: &str, path: &str) -> Result<(), Error> {
    let path = quoted(path);
    let (code, message) = match said {
        "done" => return Ok(()),
        "other" => (
            ErrorCode::WrongTarget,
            "this is another computer than the one that somebody said yes to, or it started again \
             since then"
                .into(),
        ),
        "open" => (
            ErrorCode::Busy,
            format!("somebody else on that computer can write in the folder of {path} now"),
        ),
        "folder" => (
            ErrorCode::NotInstalled,
            format!("the folder of {path} cannot be written on that computer"),
        ),
        "damaged" => (
            ErrorCode::ContentMismatch,
            "the copy of Fleet did not arrive as it was sent, so it was thrown away. The disk \
             there can be full"
                .into(),
        ),
        "start" => (
            ErrorCode::NotInstalled,
            "the copy of Fleet does not start on that computer, so it was thrown away. Its system \
             can be too old for it"
                .into(),
        ),
        "changed" => (
            ErrorCode::Busy,
            format!("{path} on that computer was changed in the meantime"),
        ),
        _ => (
            ErrorCode::InvalidMessage,
            "that computer did not say whether Fleet is there now".into(),
        ),
    };
    Err(Error::new(code, message))
}

/// The words of the script, between what else that computer prints.
struct Answer {
    start: Vec<u8>,
    rest: Vec<u8>,
}

impl Answer {
    fn new(marker: &str) -> Self {
        Self {
            start: format!("\n{marker}\n").into(),
            rest: Vec::new(),
        }
    }

    /// The next word, or nothing if there is none any more.
    fn next(&mut self, from: impl Read) -> Result<String, Error> {
        let mut from = from.take(MAX_ANSWER as u64);
        let mut part = [0; 1024];
        loop {
            if let Some(word) = self.word() {
                return Ok(word);
            }
            match from.read(&mut part).map_err(failed)? {
                0 => return Ok(String::new()),
                count => self.rest.extend(&part[..count]),
            }
        }
    }

    fn word(&mut self) -> Option<String> {
        let mut parts = self.rest.windows(self.start.len());
        let at = parts.position(|part| part == self.start)? + self.start.len();
        let length = self.rest[at..].iter().position(|b| *b == b'\n')?;
        let word = String::from_utf8_lossy(&self.rest[at..at + length]).into_owned();
        self.rest.drain(..at + length);
        Some(word)
    }
}
