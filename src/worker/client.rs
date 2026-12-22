//! The side that asks. It trusts the answers as little as the worker trusts the
//! questions: whatever starts a worker can print something else first.

use std::io::{Read, Write};

use super::{
    Opening, Reply, Request, SPOKEN, Welcome, disagree, exchange, failed, no_agreement, read_frame,
    refused, write_frame,
};
use crate::contract;
use crate::error::{Error, ErrorCode};
use crate::inspect::RunReport;
use crate::model::{Agreement, Code, Exchange, Nonce, Paired, Purpose, RunId, TargetId};
use crate::plan::random;
use crate::status::Status;

/// A conversation in which the worker has said welcome. If an answer is missing
/// or wrong, it is over, because the next one could be about an older request.
pub struct Client<R, W> {
    input: R,
    output: W,
    is_over: bool,
}

impl<R: Read, W: Write> Client<R, W> {
    /// Says hello to a worker that this computer is not paired with (yet).
    pub fn connect(input: R, output: W) -> Result<(Self, Welcome), Error> {
        Self::hello(input, output, None)
    }

    /// Says hello to the worker of a pairing. Returns only if both sides proved
    /// that they are the ones that were paired.
    pub fn open(input: R, output: W, known: &Paired) -> Result<(Self, Welcome), Error> {
        let nonce = Nonce::from_random(random()?);
        let session = Opening {
            pairing: known.enrolment.pairing.clone(),
            nonce: nonce.clone(),
        };
        let (mut client, welcome) = Self::hello(input, output, Some(session))?;
        let refuse = |code, message| Err(Error::new(code, message));
        let Some(theirs) = &welcome.paired else {
            let message = "the computer there does not know this pairing (any more)";
            return refuse(ErrorCode::NotPaired, message);
        };
        // What it says about itself is only worth something after its proof.
        let pairing = known.enrolment.pairing.clone();
        let exchange = exchange(nonce, &welcome, pairing, theirs.target.clone())?;
        if !exchange.proves(&known.secret, Purpose::Welcome, &theirs.proof) {
            let message = "the computer there cannot prove that it is the one that was paired";
            return refuse(ErrorCode::NotPaired, message);
        }
        if theirs.target != known.enrolment.target || welcome.platform != known.enrolment.platform {
            let message = "the computer there is another installation of Fleet than the one that \
                           was paired";
            return refuse(ErrorCode::WrongTarget, message);
        }
        let proof = exchange.seal(&known.secret, Purpose::Authenticate);
        let request = Request::Authenticate { proof };
        client.ask(&request, |reply| {
            matches!(reply, Reply::Authenticated).then_some(())
        })??;
        Ok((client, welcome))
    }

    fn hello(input: R, output: W, session: Option<Opening>) -> Result<(Self, Welcome), Error> {
        let mut client = Self {
            input,
            output,
            is_over: false,
        };
        let hello = Request::Hello {
            protocol: SPOKEN,
            program: env!("CARGO_PKG_VERSION").into(),
            session,
        };
        let answer = client.ask(&hello, |reply| match reply {
            Reply::Welcome(welcome) => Some(welcome),
            _ => None,
        });
        // The outer error, because the inner one is something that a worker said.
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
        if disagree(welcome.protocol) {
            let sides = ["this program", "the worker"];
            return Err(no_agreement(sides, welcome.protocol, &welcome.program));
        }
        Ok((client, welcome))
    }

    /// Accepts the offer that this code belongs to. `welcome` is the answer to
    /// the hello of this conversation. The code itself is not sent.
    pub fn pair(
        &mut self,
        welcome: &Welcome,
        controller: &TargetId,
        code: &Code,
    ) -> Result<Paired, Error> {
        let nonce = Nonce::from_random(random()?);
        let exchange = |enrolment| {
            let agreement = Agreement {
                controller: controller.clone(),
                enrolment,
            };
            Ok::<_, Error>(Exchange {
                controller: nonce.clone(),
                target: welcome.nonce.clone(),
                agreed: contract::digest(&agreement)?,
            })
        };
        let request = Request::Pair {
            controller: controller.clone(),
            nonce: nonce.clone(),
            proof: exchange(None)?.seal(code, Purpose::Accept),
        };
        let answer = self.ask(&request, |reply| match reply {
            Reply::Paired { enrolment, proof } => Some((enrolment, proof)),
            _ => None,
        });
        let (enrolment, proof) = answer.map_err(|e| {
            let message = format!(
                "nobody can tell whether the other computer took the code: {e}. Nothing was \
                 stored here; make a new offer there, which replaces whatever it did"
            );
            Error::new(ErrorCode::OutcomeUnknown, message)
        })??;
        let exchange = exchange(Some(enrolment.clone()))?;
        if !exchange.proves(code, Purpose::Enrol, &proof) {
            let message = "the computer there cannot prove that it knows the code, so nothing \
                           that it says about itself was stored";
            return Err(Error::new(ErrorCode::NotPaired, message));
        }
        let secret = exchange.secret(code);
        Ok(Paired { enrolment, secret })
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
