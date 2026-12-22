//! The side that asks. It trusts the answers as little as the worker trusts the
//! questions: whatever starts a worker can print something else first.

use std::io::{Read, Write};

use super::{Reply, Request, SPOKEN, Welcome, agree, failed, read_frame, refused, write_frame};
use crate::contract;
use crate::error::{Error, ErrorCode};
use crate::inspect::RunReport;
use crate::model::RunId;
use crate::status::Status;

/// A conversation in which the worker has said welcome. If an answer is missing
/// or wrong, it is over, because the next one could be about an older request.
pub struct Client<R, W> {
    input: R,
    output: W,
    is_over: bool,
}

impl<R: Read, W: Write> Client<R, W> {
    pub fn connect(input: R, output: W) -> Result<(Self, Welcome), Error> {
        let mut client = Self {
            input,
            output,
            is_over: false,
        };
        let hello = Request::Hello {
            protocol: SPOKEN,
            program: env!("CARGO_PKG_VERSION").into(),
        };
        let answer = client.ask(&hello, |reply| match reply {
            Reply::Welcome(welcome) => Some(welcome),
            _ => None,
        });
        let welcome = answer.map_err(|e| {
            let message = match e.code {
                ErrorCode::UnsupportedVersion => {
                    format!("the worker there is another version of Fleet: {e}")
                }
                _ => format!(
                    "no Fleet worker answered: {e}. If something prints a text when it starts, \
                     such as a login script, that is in the way"
                ),
            };
            Error::new(e.code, message)
        })??;
        agree(
            ["this program", "the worker"],
            welcome.protocol,
            &welcome.program,
        )?;
        Ok((client, welcome))
    }

    /// Measures the computer of the worker, which takes about a second. Nothing
    /// is stored there.
    pub fn observe(&mut self) -> Result<Status, Error> {
        self.ask(&Request::Observe, |reply| match reply {
            Reply::Status(status) => Some(*status),
            _ => None,
        })?
    }

    pub fn inspect(&mut self, run: &RunId) -> Result<RunReport, Error> {
        self.ask(
            &Request::Inspect { run: run.clone() },
            |reply| match reply {
                Reply::RunReport(report) if report.run == *run => Some(*report),
                _ => None,
            },
        )?
    }

    /// The outer error means that nobody knows what the worker did, and the inner
    /// one is what it said. `wanted` picks the answer that belongs to the request.
    fn ask<T>(
        &mut self,
        request: &Request,
        wanted: impl FnOnce(Reply) -> Option<T>,
    ) -> Result<Result<T, Error>, Error> {
        let request = contract::encode(request)?;
        if self.is_over {
            return Err(refused("this conversation is over, start a new one"));
        }
        self.is_over = true;
        write_frame(&mut self.output, &request).map_err(|e| failed("cannot send a request", e))?;
        let answer = read_frame(&mut self.input)?;
        let answer = answer.ok_or_else(|| refused("the other side ended without an answer"))?;
        let answer = match contract::decode(&answer)? {
            Reply::Error(e) => Err(Error::new(e.code, format!("the worker says: {e}"))),
            reply => Ok(wanted(reply)
                .ok_or_else(|| refused("the worker answered something else than was asked"))?),
        };
        self.is_over = false;
        Ok(answer)
    }
}
