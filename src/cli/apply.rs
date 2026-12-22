use std::collections::BTreeSet;
use std::io::{self, IsTerminal as _, Write as _};

use fleet::apply::{Applied, action, apply, ready};
use fleet::error::{Error, ErrorCode};
use fleet::inspect::report;
use fleet::measure::clock;
use fleet::model::{Actor, ActorKind, Grant, OwnerId, Plan, RunId, RunState};
use fleet::store::Store;
use rustix::termios::{QueueSelector, tcflush};

use super::{Reply, find, inspect, plan, untold};

pub const BEFORE: &str = "This run was finished before. Nothing was changed now.\n";

/// `fleet apply`. It changes a skills folder only after somebody typed `yes`.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let (root, store, run) = find(args, "fleet apply RUN")?;
    let mut applied = Applied::Before;
    if let Some((plan, identity)) = ready(&store, &run, clock())? {
        let grant = ask(&plan, &identity.owner)?;
        applied = apply(&store, &root, &run, &grant, &grant.granted_to, clock)?;
    }
    tell(&store, &run, applied)
}

pub fn tell(store: &Store, run: &RunId, applied: Applied) -> Result<Reply, Error> {
    let is_new = applied == Applied::Now;
    show(store, run, applied).map_err(|e| if is_new { untold(run, &e) } else { e })
}

fn show(store: &Store, run: &RunId, applied: Applied) -> Result<Reply, Error> {
    let (plan, report) = report(store, run)?;
    let mut text = inspect::text(&plan, &report);
    if applied == Applied::Before {
        text.insert_str(0, BEFORE);
    }
    let mut reply = Reply::new(&report, text)?;
    reply.exit = match (report.state, &report.reason) {
        (Some(RunState::Committed), _) => 0,
        (Some(state), _) if !state.is_final() => ErrorCode::OutcomeUnknown.exit_code(),
        (_, Some(reason)) if reason.code.exit_code() == 4 => 4,
        _ => 5,
    };
    reply.run = Some(run.clone());
    Ok(reply)
}

/// Shows the plan and waits for a `yes` in a terminal. Everything goes to
/// standard error, so that `--json` stays one document on standard output.
pub fn ask(plan: &Plan, owner: &OwnerId) -> Result<Grant, Error> {
    let (stdin, mut stderr) = (io::stdin(), io::stderr());
    if !stdin.is_terminal() || !stderr.is_terminal() {
        let message = "a person has to approve this: run it in a terminal, without redirecting \
                       its input or errors";
        return Err(Error::new(ErrorCode::ApprovalRequired, message));
    }
    let failed = |e: io::Error| Error::new(ErrorCode::Internal, format!("the terminal: {e}"));
    writeln!(stderr, "{}", plan::describe(plan)).map_err(failed)?;
    // What was typed or pasted before the question is not an answer to it.
    tcflush(&stdin, QueueSelector::IFlush).map_err(|e| failed(e.into()))?;
    let question = "Type yes to carry out this plan. Anything else changes nothing: ";
    write!(stderr, "{question}").map_err(failed)?;
    let mut answer = String::new();
    stdin.read_line(&mut answer).map_err(failed)?;
    if answer != "yes\n" {
        let message = "the answer was not yes, so nothing was changed";
        return Err(Error::new(ErrorCode::NotApproved, message));
    }
    let now = clock();
    let person = Actor {
        kind: ActorKind::Human,
        id: owner.as_str().parse()?,
    };
    Ok(Grant {
        run: plan.run.clone(),
        plan: plan.digest.clone(),
        owner: owner.clone(),
        target: plan.body.target.clone(),
        actions: BTreeSet::from([action(&plan.body.action)]),
        granted_to: person.clone(),
        granted_by: person,
        granted_at_ms: now,
        expires_at_ms: plan.valid_until(now)?,
    })
}
