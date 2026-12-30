//! A conversation between two Fleet programs. One asks, the other answers from
//! a closed list. `docs/worker.md` describes the format.

mod client;
mod work;

use std::io::{self, ErrorKind, Read, Write};
use std::mem;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use client::Client;

use crate::apply::Applied;
use crate::contract::{self, MAX_MESSAGE_BYTES, Message, Version};
use crate::error::{Error, ErrorCode, quoted};
use crate::inspect::{RunReport, inspect};
use crate::look::{self, Here, Progress, Question, Seen, paced};
use crate::measure::clock;
use crate::model::{
    Approval, Attempt, Digest, Enrolment, Exchange, Grant, Millis, Nonce, OperationReport,
    PairingId, Proposal, Purpose, RunId, Seal, Secret, Session, Target, TargetId, Wanted, Wish,
};
use crate::operate;
use crate::pair;
use crate::placed::Places;
use crate::plan::{Answer, Ask, random, read_identity};
use crate::status::{Status, measured};
use crate::store::Store;
use crate::version::{PROTOCOL, ProgramVersion};
use work::Work;

const SPOKEN: Version = Version {
    major: PROTOCOL,
    minor: 0,
};

/// Everything that can be asked. None of it names a program or an option, or says
/// where something goes on this computer: the pairing knows that. A package has
/// paths, but only of what is inside it, and where it was on the other computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// Always the first, and only that.
    Hello {
        protocol: Version,
        /// The version of the program, only to tell people about.
        program: String,
        /// `None` from a controller that is not paired yet.
        session: Option<Opening>,
    },
    /// Shows that the controller knows the code of an offer.
    Pair {
        /// How the controller calls itself, for people.
        controller: TargetId,
        nonce: Nonce,
        proof: Seal,
    },
    /// Shows that the controller is the one that was paired. The requests below
    /// need this.
    Authenticate {
        proof: Seal,
    },
    Observe,
    /// Looks at something else than how busy this computer is.
    Look {
        question: Question,
    },
    Inspect {
        run: RunId,
    },
    /// Makes and stores a plan for one skill.
    Propose {
        ask: Ask,
        desired: Box<Wanted>,
    },
    /// Makes and stores a plan that puts back what this run changed.
    ProposeRollback {
        run: RunId,
    },
    /// Which contents this computer needs before it can carry out this run.
    Missing {
        run: RunId,
    },
    /// The contents themselves follow, in this order. The only request that is
    /// followed by something else than a request.
    Objects {
        run: RunId,
        list: Vec<Digest>,
    },
    /// Carries out a stored plan. A run that was finished before stays as it is.
    Apply {
        run: RunId,
        grant: Box<Grant>,
    },
    Reconcile {
        run: RunId,
    },
    /// Looks up what this means here and stores a plan for it.
    ProposeOperation {
        wish: Box<Wish>,
    },
    /// Carries out the plan that this is about. One that was carried out before stays
    /// as it is.
    Operate {
        approval: Approval,
    },
    InspectOperation {
        run: RunId,
    },
    /// Finds out how it ended, or takes it back if it did not begin.
    SettleOperation {
        run: RunId,
    },
}

impl Request {
    /// After an error on one of these, nobody can be sure what is on disk or what
    /// comes next, so it is the last answer.
    fn is_last_after_error(&self) -> bool {
        !matches!(
            self,
            Self::Hello { .. }
                | Self::Pair { .. }
                | Self::Authenticate { .. }
                | Self::Observe
                | Self::Look { .. }
                | Self::Inspect { .. }
                | Self::InspectOperation { .. }
        )
    }
}

/// Which pairing a conversation is about, and what makes it a new one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opening {
    pub pairing: PairingId,
    pub nonce: Nonce,
}

impl Message for Request {
    const SCHEMA: &'static str = "fleet.request";
    /// 1.1: `look`, and four about operations. 1.2: the question `tools`, and `take_over`
    /// and `remove` in a question, which can be about instructions too. 1.3: `same` in a
    /// question. 1.4: the question `placed`. 1.5: the question `history`.
    /// 1.6: `pull_requests` in the question `worktrees`, and `proof` in the wish
    /// `remove-worktrees`. 1.7: the proof `integrated`.
    const VERSION: Version = Version { major: 1, minor: 7 };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reply {
    Welcome(Welcome),
    Paired {
        enrolment: Enrolment,
        proof: Seal,
    },
    Authenticated,
    Status(Box<Status>),
    /// Comes any number of times before the answer to `look`, `propose-operation` or
    /// `operate`.
    Progress(Progress),
    Seen(Box<Seen>),
    RunReport(Box<RunReport>),
    PlanAnswer(Box<Answer>),
    Missing(Vec<Digest>),
    /// Every object of the list.
    Stored,
    /// What `apply` and `reconcile` did.
    Ended {
        applied: Applied,
        report: Box<RunReport>,
    },
    Proposed(Box<Proposal>),
    /// What is known about an operation.
    Operation(Box<OperationReport>),
    /// The request was refused, or it failed.
    Error(Error),
}

impl Message for Reply {
    const SCHEMA: &'static str = "fleet.reply";
    /// 1.1: `progress`, `seen`, `proposed` and `operation`, and two error codes. 1.2:
    /// the answer `tools`, and `foreign`, the action `remove` and instructions in a plan
    /// and a report. 1.3: `kept` and `still_kept` in those. 1.4: `timers` in the answer
    /// `services`. 1.5: the answer `placed`. 1.6: `conflicted_files` in the answer
    /// `projects`. 1.7: the answer `history`. 1.8: `gaps` in that. 1.9: `since_scan` and
    /// `changes_since_scan` in the answers `projects`, `disk` and `worktrees`. 1.10:
    /// `pull_request` in the facts of a worktree and in the task `remove-worktree`, and
    /// `docker` and `integration` in those facts. 1.11: `integrated` in `pull_request`.
    const VERSION: Version = Version {
        major: 1,
        minor: 11,
    };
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
    /// Never used before, and only in this conversation.
    pub nonce: Nonce,
    /// `None` without a pairing that both know.
    pub paired: Option<Known>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Known {
    pub target: Target,
    pub proof: Seal,
}

/// How far a conversation has come. Only the worker knows its own nonce and what
/// was agreed with it, and forgets both at the first attempt to use them.
enum Stage {
    New,
    /// The controller can only pair.
    Met(Nonce),
    /// The controller said who it is, and has to prove it.
    Named(PairingId, Secret, Box<Exchange>),
    Paired(PairingId),
    /// The attempt was wrong.
    Over,
}

/// Answers until the input ends. After an error the conversation is over: the
/// other side was told, if it still listens. This does not make the state folder.
pub fn serve(
    mut input: impl Read,
    mut output: impl Write,
    here: &Here<'_>,
    measure: impl Fn() -> Attempt,
) -> Result<(), Error> {
    let mut stage = Stage::New;
    loop {
        let (mut end, mut is_last) = (None, false);
        let reply = match read_frame(&mut input) {
            Ok(None) => return Ok(()),
            // Nobody can tell any more where the next message begins.
            Err(e) => {
                end = Some(e.clone());
                Err(e)
            }
            Ok(Some(payload)) => match contract::decode(&payload) {
                Ok(Request::Hello {
                    protocol, program, ..
                }) if disagree(protocol) => {
                    let e = no_agreement(["the worker", "the side that asks"], protocol, &program);
                    end = Some(e.clone());
                    Err(e)
                }
                Ok(request) => {
                    is_last = request.is_last_after_error();
                    let reply =
                        answer(request, &mut stage, here, &measure, &mut input, &mut output);
                    is_last &= reply.is_err();
                    reply
                }
                Err(e) => Err(e),
            },
        };
        let sent = write_frame(
            &mut output,
            DOCUMENT,
            &encoded(&reply.unwrap_or_else(Reply::Error))?,
        );
        match (end, sent) {
            (Some(e), _) => return Err(e),
            (None, Ok(())) if is_last => return Ok(()),
            (None, Ok(())) => {}
            // The other side has gone. That is its right.
            (None, Err(e)) if e.kind() == ErrorKind::BrokenPipe => return Ok(()),
            (None, Err(e)) => return Err(failed("cannot send an answer", e)),
        }
    }
}

fn answer(
    request: Request,
    stage: &mut Stage,
    here: &Here<'_>,
    measure: impl Fn() -> Attempt,
    input: &mut impl Read,
    output: &mut impl Write,
) -> Result<Reply, Error> {
    let root = here.root;
    match (request, &*stage) {
        (Request::Hello { session, .. }, Stage::New) => {
            let (welcome, next) = welcome(root, session)?;
            *stage = next;
            Ok(Reply::Welcome(welcome))
        }
        (Request::Hello { .. }, _) => Err(refused("hello was said before")),
        (_, Stage::New) => Err(refused("the first request has to be hello")),
        (
            Request::Pair {
                controller,
                nonce,
                proof,
            },
            _,
        ) => {
            let Stage::Met(ours) = mem::replace(stage, Stage::Over) else {
                return Err(refused("this conversation cannot be used to pair"));
            };
            let attempt = pair::Attempt {
                controller: &controller,
                theirs: &nonce,
                ours: &ours,
                proof: &proof,
            };
            let (enrolment, proof) = pair::enrol(root, &attempt, clock)?;
            Ok(Reply::Paired { enrolment, proof })
        }
        (Request::Authenticate { proof }, _) => {
            let Stage::Named(id, secret, exchange) = mem::replace(stage, Stage::Over) else {
                return Err(refused("there is nothing to prove in this conversation"));
            };
            if !exchange.proves(&secret, Purpose::Authenticate, &proof) {
                let message = "the side that asks is not the controller that was paired";
                return Err(Error::new(ErrorCode::NotPaired, message));
            }
            *stage = Stage::Paired(id);
            Ok(Reply::Authenticated)
        }
        (request, Stage::Paired(pairing)) => {
            let work = Work { root, pairing };
            let home = here.home;
            match request {
                Request::Look { question } => while_paired(root, pairing, || {
                    let mut tell = telling(root, pairing, output);
                    let places = match &question {
                        Question::Placed { .. } => Some(places(root, pairing)?),
                        _ => None,
                    };
                    let here = Here {
                        places: places.as_ref(),
                        ..*here
                    };
                    let seen = look::answer(&question, &here, &mut tell)?;
                    Ok(Reply::Seen(Box::new(seen)))
                }),
                Request::Inspect { run } => while_paired(root, pairing, || report(root, &run)),
                Request::Propose { ask, desired } => work.propose(ask, *desired),
                Request::ProposeRollback { run } => work.propose_rollback(&run),
                Request::Missing { run } => work.missing(&run),
                Request::Objects { run, list } => work.receive(&run, list, input),
                Request::Apply { run, grant } => work.apply(&run, &grant),
                Request::Reconcile { run } => work.reconcile(&run),
                Request::ProposeOperation { wish } => {
                    work.propose_operation(home, &wish, &mut telling(root, pairing, output))
                }
                Request::Operate { approval } => {
                    let mut tell = telling(root, pairing, output);
                    work.operate(home, &approval, &mut |progress| {
                        // It goes on, whether or not anybody listens.
                        let _ = tell(progress);
                    })
                }
                Request::InspectOperation { run } => while_paired(root, pairing, || {
                    let unknown = || operate::unknown(&run);
                    let store = Store::open_existing(root)?.ok_or_else(unknown)?;
                    let report = operate::report(&store, &run)?;
                    Ok(Reply::Operation(Box::new(report)))
                }),
                Request::SettleOperation { run } => work.settle_operation(home, &run),
                // The others were handled above.
                _ => while_paired(root, pairing, || {
                    Ok(Reply::Status(Box::new(measured(measure, clock))))
                }),
            }
        }
        _ => Err(not_paired()),
    }
}

/// For what only reads. The pairing is looked up each time, so that taking it back
/// also ends the conversations that are going on.
fn while_paired(
    root: &Path,
    pairing: &PairingId,
    work: impl FnOnce() -> Result<Reply, Error>,
) -> Result<Reply, Error> {
    let is_paired = || pair::find(root, pairing)?.ok_or_else(not_paired);
    is_paired()?;
    let reply = work();
    // And it can have been taken back during the work.
    is_paired()?;
    reply
}

/// Where the owner of this computer let the controller of this pairing place something.
fn places(root: &Path, pairing: &PairingId) -> Result<Places, Error> {
    let (known, _) = pair::find(root, pairing)?.ok_or_else(not_paired)?;
    let identity = Store::open_existing(root)?.map(|store| read_identity(&store));
    let identity = identity.transpose()?.flatten().ok_or_else(not_paired)?;
    Ok(Places::agreed(known, identity))
}

/// Passes on how far a reader is, and gives an error if it has to stop: nobody
/// listens any more, or the one that listens may not.
pub fn telling(
    root: &Path,
    pairing: &PairingId,
    output: &mut impl Write,
) -> impl FnMut(Progress) -> Result<(), Error> {
    paced(move |progress| {
        pair::find(root, pairing)?.ok_or_else(not_paired)?;
        let progress = encoded(&Reply::Progress(progress))?;
        write_frame(output, DOCUMENT, &progress).map_err(|e| failed("cannot tell how far it is", e))
    })
}

fn not_paired() -> Error {
    let message = "this is only for a controller that is paired with this computer";
    Error::new(ErrorCode::NotPaired, message)
}

fn welcome(root: &Path, session: Option<Opening>) -> Result<(Welcome, Stage), Error> {
    let this = ProgramVersion::current();
    let nonce = Nonce::from_random(random()?);
    let mut welcome = Welcome {
        protocol: SPOKEN,
        program: this.program,
        platform: this.platform,
        now_ms: clock(),
        nonce: nonce.clone(),
        paired: None,
    };
    let Some(Opening {
        pairing,
        nonce: theirs,
    }) = session
    else {
        return Ok((welcome, Stage::Met(nonce)));
    };
    let Some((known, target)) = pair::find(root, &pairing)? else {
        return Ok((welcome, Stage::Over));
    };
    let exchange = exchange(theirs, &welcome, known.id.clone(), target.clone())?;
    let proof = exchange.seal(&known.secret, Purpose::Welcome);
    welcome.paired = Some(Known { target, proof });
    let stage = Stage::Named(known.id, known.secret, Box::new(exchange));
    Ok((welcome, stage))
}

/// What both sides of a paired conversation prove something about.
fn exchange(
    controller: Nonce,
    welcome: &Welcome,
    pairing: PairingId,
    target: Target,
) -> Result<Exchange, Error> {
    let session = Session {
        pairing,
        target,
        platform: welcome.platform.clone(),
        now_ms: welcome.now_ms,
    };
    Ok(Exchange {
        controller,
        target: welcome.nonce.clone(),
        agreed: contract::digest(&session)?,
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

fn disagree(theirs: Version) -> bool {
    theirs.major != SPOKEN.major
}

/// `sides` are the names of this side and the other one.
fn no_agreement(sides: [&str; 2], theirs: Version, program: &str) -> Error {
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
    Error::new(ErrorCode::UnsupportedVersion, message)
}

/// The first byte of a message that holds one document.
const DOCUMENT: u8 = b'J';
/// And of one that holds a part of a file.
const BYTES: u8 = b'B';

/// One write, so that nothing can come between the parts.
fn write_frame(output: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut frame = vec![kind];
    // `contract::encode` gives at most 1 MiB, and so do the parts of a file.
    frame.extend((payload.len() as u32).to_be_bytes());
    frame.extend(payload);
    output.write_all(&frame)?;
    output.flush()
}

/// The next document, or `None` if the input ends where one could begin. Looks
/// at each part before it waits for the next one: the other side may send
/// nothing more.
fn read_frame(input: &mut impl Read) -> Result<Option<Vec<u8>>, Error> {
    let Some(length) = read_length(input, DOCUMENT, MAX_MESSAGE_BYTES)? else {
        return Ok(None);
    };
    let mut document = vec![0; length];
    if fill(input, &mut document)? < length {
        return Err(cut_off());
    }
    Ok(Some(document))
}

/// How long the next message is, which has to be of this kind.
fn read_length(input: &mut impl Read, kind: u8, most: usize) -> Result<Option<usize>, Error> {
    let mut found = [0];
    if fill(input, &mut found)? == 0 {
        return Ok(None);
    }
    if found[0] != kind {
        let (kind, found) = (kind.escape_ascii(), found[0].escape_ascii());
        return Err(refused(&format!(
            "a message begins with {kind}, and this one with {found}"
        )));
    }
    let mut length = [0; 4];
    if fill(input, &mut length)? < length.len() {
        return Err(cut_off());
    }
    let length = u32::from_be_bytes(length) as usize;
    if length > most {
        let message = format!("a message of {length} bytes, and {most} is the most");
        return Err(Error::new(ErrorCode::MessageTooLarge, message));
    }
    Ok(Some(length))
}

/// One file, in as many parts as the other side likes. `size` is what the plan
/// says, and nothing is kept free for bytes that did not come yet.
fn read_contents(input: &mut impl Read, size: u64) -> Result<Vec<u8>, Error> {
    let mut contents = Vec::new();
    while (contents.len() as u64) < size {
        let left = size - contents.len() as u64;
        let most = left.min(MAX_MESSAGE_BYTES as u64) as usize;
        let length = read_length(input, BYTES, most)?.ok_or_else(cut_off)?;
        if length == 0 {
            return Err(refused("a part of a file is never empty"));
        }
        let start = contents.len();
        contents.resize(start + length, 0);
        if fill(input, &mut contents[start..])? < length {
            return Err(cut_off());
        }
    }
    Ok(contents)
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

        let (mut large, _) = welcome(Path::new("/nowhere"), None).unwrap();
        large.program = "x".repeat(MAX_MESSAGE_BYTES);
        let bytes = encoded(&Reply::Welcome(large)).unwrap();
        assert!(bytes.len() < 1000);
        let Reply::Error(e) = contract::decode(&bytes).unwrap() else {
            panic!()
        };
        assert!(e.to_string().contains("too large"), "{e}");
    }
}
