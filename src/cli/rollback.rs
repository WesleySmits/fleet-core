use std::path::Path;

use fleet::apply::{carry_out, granted};
use fleet::error::{Error, ErrorCode};
use fleet::measure::clock;
use fleet::model::{Route, RunId};
use fleet::plan::{Answer, Outcome};
use fleet::remote::{self, Finished, LIMIT};
use fleet::rollback::propose;
use fleet::store::Store;
use fleet::sync::{made, undo};

use super::apply::there;
use super::{Reply, find_with, plan, sync};

/// `fleet rollback`. Like `plan` and `apply` in one, and it asks nothing: whoever
/// gives this command wants to go back.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let (root, store, run) = find_with(args, "fleet rollback RUN", Store::find_run_or_sync)?;
    if let Some(made) = made(&store, &run)? {
        return sync::reply(&undo(&root, &store, made)?, true);
    }
    let sent = remote::sent(&store, &run)?;
    let route = sent.as_ref().map(|sent| &sent.route);
    let finished = match &sent {
        Some(sent) => remote::rollback(&store, sent, LIMIT, |plan, clock| granted(plan, clock()))?,
        None => here(&root, &store, &run)?,
    };
    match finished {
        Finished::Not(answer) => not_now(&answer, &run, route),
        Finished::Run(done) => there(*done, route),
    }
}

fn here(root: &Path, store: &Store, run: &RunId) -> Result<Finished, Error> {
    let answer = propose(store, root, run, clock)?;
    carry_out(store, root, answer).map_err(|e| match e.code {
        ErrorCode::OutcomeUnknown => e,
        code => {
            let message =
                format!("{e}; nothing was changed. 'fleet rollback {run}' tries it again");
            Error::new(code, message)
        }
    })
}

fn not_now(answer: &Answer, run: &RunId, route: Option<&Route>) -> Result<Reply, Error> {
    let there = plan::there(&answer.target, route);
    let Outcome::Refused(refusals) = &answer.outcome else {
        let text = format!(
            "{there}Nothing to change: every link is as it was before run {run}.\nNo plan was stored.\n"
        );
        return Reply::new(answer, text);
    };
    let text = there + &plan::refused(&format!("Run {run} cannot be rolled back"), refusals);
    let mut reply = Reply::new(answer, text)?;
    reply.exit = ErrorCode::NotManaged.exit_code();
    Ok(reply)
}
