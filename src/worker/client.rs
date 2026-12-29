//! The side that asks. It trusts the answers as little as the worker trusts the
//! questions: whatever starts a worker can print something else first.

use std::io::{Read, Write};

use super::{
    BYTES, DOCUMENT, Opening, Reply, Request, SPOKEN, Welcome, disagree, exchange, failed,
    no_agreement, read_frame, refused, write_frame,
};
use crate::apply::Applied;
use crate::contract::{self, MAX_MESSAGE_BYTES};
use crate::error::{Error, ErrorCode};
use crate::inspect::{RunReport, untold};
use crate::look::{Progress, Question, Seen};
use crate::model::{
    Agreement, Approval, Code, Digest, Exchange, Grant, Nonce, OperationReport, Paired, Proposal,
    Purpose, RunId, TargetId, Wanted, Wish,
};
use crate::operate;
use crate::plan::{Answer, Ask, random};
use crate::status::Status;

/// A conversation in which the worker has said welcome. If an answer is missing
/// or wrong, it is over, because the next one could be about an older request.
pub struct Client<R, W> {
    input: R,
    output: W,
    is_over: bool,
    /// What the worker speaks, once it said welcome.
    spoken: Option<contract::Version>,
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
            spoken: None,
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
        client.spoken = Some(welcome.protocol);
        Ok((client, welcome))
    }

    /// Whether `UnknownRun` about an operation means that nothing of it is left there.
    pub(crate) fn tells_what_began(&self) -> bool {
        self.spoken
            .is_some_and(|spoken| (spoken.major, spoken.minor) >= (1, 1))
    }

    /// Whether an answer was missing or wrong. After an error that the worker gave
    /// as its answer this is `false`.
    pub(crate) fn is_over(&self) -> bool {
        self.is_over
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

    /// Lets the worker look at something. `heard` is called each time that it says
    /// how far it is, and otherwise only the stream can tell that it is still there.
    pub fn look(
        &mut self,
        question: &Question,
        heard: impl FnMut(Progress),
    ) -> Result<Seen, Error> {
        let request = Request::Look {
            question: question.clone(),
        };
        self.request(&request)?;
        self.hear(heard, |reply| match reply {
            Reply::Seen(seen) if seen.answers(question) => Some(*seen),
            _ => None,
        })?
    }

    /// The answer to a request that can take long, after any number of progress.
    fn hear<T>(
        &mut self,
        mut heard: impl FnMut(Progress),
        wanted: impl Fn(Reply) -> Option<T>,
    ) -> Result<Result<T, Error>, Error> {
        loop {
            let answer = self.answer(|reply| match reply {
                Reply::Progress(progress) => Some(Err(progress)),
                reply => wanted(reply).map(Ok),
            })?;
            let answer = match answer {
                Ok(answer) => answer,
                Err(e) => return Ok(Err(e)),
            };
            match answer {
                Ok(answer) => return Ok(Ok(answer)),
                Err(progress) => {
                    // The answer itself is still to come.
                    self.is_over = true;
                    heard(progress);
                }
            }
        }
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

    /// Lets the worker make and store a plan. The caller has to check the answer.
    pub fn propose(&mut self, ask: Ask, desired: Wanted) -> Result<Answer, Error> {
        let desired = Box::new(desired);
        self.planned(&Request::Propose { ask, desired })
    }

    /// The same for a plan that undoes this run.
    pub fn propose_rollback(&mut self, run: &RunId) -> Result<Answer, Error> {
        self.planned(&Request::ProposeRollback { run: run.clone() })
    }

    fn planned(&mut self, request: &Request) -> Result<Answer, Error> {
        self.ask(request, |reply| match reply {
            Reply::PlanAnswer(answer) => Some(*answer),
            _ => None,
        })?
    }

    /// Which contents the worker needs before it can carry out this run.
    pub fn missing(&mut self, run: &RunId) -> Result<Vec<Digest>, Error> {
        self.ask(
            &Request::Missing { run: run.clone() },
            |reply| match reply {
                Reply::Missing(missing) => Some(missing),
                _ => None,
            },
        )?
    }

    /// Sends the contents behind these digests. `read` gives the ones of one of
    /// them, and `sent` is called after each part.
    pub fn send(
        &mut self,
        run: &RunId,
        list: Vec<Digest>,
        mut read: impl FnMut(&Digest) -> Result<Vec<u8>, Error>,
        mut sent: impl FnMut(),
    ) -> Result<(), Error> {
        let request = Request::Objects {
            run: run.clone(),
            list: list.clone(),
        };
        self.request(&request)?;
        for digest in &list {
            for part in read(digest)?.chunks(MAX_MESSAGE_BYTES) {
                // A worker that refused something has stopped reading, and its
                // answer says why.
                if let Err(e) = write_frame(&mut self.output, BYTES, part) {
                    let lost = failed("cannot send a file", e);
                    match self.answer(|_| None::<()>) {
                        Ok(refusal) => return refusal,
                        Err(_) => return Err(lost),
                    }
                }
                sent();
            }
        }
        self.answer(|reply| matches!(reply, Reply::Stored).then_some(()))?
    }

    /// Lets the worker carry out a run. `OutcomeUnknown` means that nobody here
    /// knows what it did, and after any other error the run was not started.
    pub fn apply(&mut self, run: &RunId, grant: &Grant) -> Result<(Applied, RunReport), Error> {
        let request = Request::Apply {
            run: run.clone(),
            grant: Box::new(grant.clone()),
        };
        self.end(run, &request)
    }

    /// Lets the worker finish this run or put everything back. The errors mean the
    /// same as those of `apply`.
    pub fn reconcile(&mut self, run: &RunId) -> Result<(Applied, RunReport), Error> {
        self.end(run, &Request::Reconcile { run: run.clone() })
    }

    fn end(&mut self, run: &RunId, request: &Request) -> Result<(Applied, RunReport), Error> {
        // The worker does nothing with a part of a request.
        self.request(request)?;
        let answer = self.answer(|reply| match reply {
            Reply::Ended { applied, report } => Some((applied, *report)),
            _ => None,
        });
        answer.map_err(|e| untold(run, &e))?
    }

    /// Lets the worker look up what this means there and make a plan for it. The caller
    /// has to check the answer. `heard` is called while it looks.
    pub fn propose_operation(
        &mut self,
        wish: &Wish,
        heard: impl FnMut(Progress),
    ) -> Result<Proposal, Error> {
        let wish = Box::new(wish.clone());
        self.request(&Request::ProposeOperation { wish })?;
        self.hear(heard, |reply| match reply {
            Reply::Proposed(proposal) => Some(*proposal),
            _ => None,
        })?
    }

    /// Lets the worker carry out what this allows. The errors mean the same as those
    /// of `apply`. `heard` is called while it goes on.
    pub fn operate(
        &mut self,
        approval: &Approval,
        heard: impl FnMut(Progress),
    ) -> Result<OperationReport, Error> {
        let approval = approval.clone();
        let run = approval.run.clone();
        self.request(&Request::Operate { approval })?;
        let answer = self.hear(heard, |reply| match reply {
            Reply::Operation(report) if report.operation.run == run => Some(*report),
            _ => None,
        });
        answer.map_err(|e| operate::untold(&run, &e))?
    }

    pub fn inspect_operation(&mut self, run: &RunId) -> Result<OperationReport, Error> {
        self.operation(run, &Request::InspectOperation { run: run.clone() })?
    }

    pub fn settle_operation(&mut self, run: &RunId) -> Result<OperationReport, Error> {
        let answer = self.operation(run, &Request::SettleOperation { run: run.clone() });
        // It can have been taken back there before the answer was lost.
        answer.map_err(|e| operate::untold(run, &e))?
    }

    fn operation(
        &mut self,
        run: &RunId,
        request: &Request,
    ) -> Result<Result<OperationReport, Error>, Error> {
        self.ask(request, |reply| match reply {
            Reply::Operation(report) if report.operation.run == *run => Some(*report),
            _ => None,
        })
    }

    /// The outer error means that nobody knows what the worker did, and the inner
    /// one is what it said. `wanted` picks the answer that belongs to the request.
    fn ask<T>(
        &mut self,
        request: &Request,
        wanted: impl FnOnce(Reply) -> Option<T>,
    ) -> Result<Result<T, Error>, Error> {
        self.request(request)?;
        self.answer(wanted)
    }

    /// An error means that the worker did not get the whole request.
    fn request(&mut self, request: &Request) -> Result<(), Error> {
        let request = contract::encode(request)?;
        if self.is_over {
            return Err(refused("this conversation is over, start a new one"));
        }
        self.is_over = true;
        write_frame(&mut self.output, DOCUMENT, &request)
            .map_err(|e| failed("cannot send a request", e))
    }

    fn answer<T>(
        &mut self,
        wanted: impl FnOnce(Reply) -> Option<T>,
    ) -> Result<Result<T, Error>, Error> {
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
