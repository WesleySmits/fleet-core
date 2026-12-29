use std::path::Path;
use std::thread::sleep;

use fleet::apply::{carry_out, granted};
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::measure::clock;
use fleet::model::{Route, RunId};
use fleet::plan::{Answer, Outcome};
use fleet::remote::{self, Finished, LIMIT, MOMENT};
use fleet::rollback::propose;
use fleet::store::Store;
use fleet::sync::{News, made, patiently, undo};

use super::apply::there;
use super::{Reply, find_with, plan, sync};

/// `fleet rollback`. Like `plan` and `apply` in one, and it asks nothing: whoever
/// gives this command wants to go back.
pub fn run(args: lexopt::Parser) -> Result<Reply, Failure> {
    let (root, store, run) = find_with(args, "fleet rollback RUN", Store::find_run_or_sync)?;
    if made(&store, &run)?.is_some() {
        let _alone = sync::alone(&store)?;
        // It can have been going on until now. One that started nothing is gone.
        let made = made(&store, &run)?.unwrap_or_default();
        let again = format!(
            "If this stops halfway, give the same command again: fleet rollback {}",
            sync::short(&run)
        );
        let tell = |news: News| match news {
            News::Starts(_) => sync::say(&again),
            News::Done(..) => sync::started(news),
        };
        return sync::reply(&undo(&root, &store, &run, made, &tell)?, sync::Did::Undo);
    }
    one(&root, &store, &run).map_err(Failure::told)
}

/// `fleet rollback` of one run.
fn one(root: &Path, store: &Store, run: &RunId) -> Result<Reply, Error> {
    let sent = remote::sent(store, run)?;
    let route = sent.as_ref().map(|sent| &sent.route);
    let finished = match &sent {
        Some(sent) => {
            let go = || remote::rollback(store, sent, LIMIT, |plan, clock| granted(plan, clock()));
            go().or_else(|e| match e.code {
                // Something else can be in the middle of that run.
                ErrorCode::UnsettledRun => {
                    sleep(MOMENT);
                    go()
                }
                _ => Err(e),
            })?
        }
        None => here(root, store, run)?,
    };
    match finished {
        Finished::Not(answer) => not_now(&answer, run, route),
        Finished::Run(done) => there(*done, route),
    }
}

fn here(root: &Path, store: &Store, run: &RunId) -> Result<Finished, Error> {
    let answer = patiently(store, || propose(store, root, run, clock))?;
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
