use fleet::apply::apply;
use fleet::error::{Error, ErrorCode};
use fleet::measure::clock;
use fleet::model::{Route, RunId};
use fleet::plan::{Answer, Outcome, keep};
use fleet::remote::{self, Finished, LIMIT};
use fleet::rollback::propose;

use super::apply::{ask, tell, there};
use super::{Reply, find, plan};

/// `fleet rollback`. Like `plan` and `apply` in one: it is stored only after
/// somebody typed `yes`.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let (root, store, run) = find(args, "fleet rollback RUN")?;
    if let Some(sent) = remote::sent(&store, &run)? {
        let route = &sent.route;
        return match remote::rollback(&store, &sent, LIMIT, ask(Some(route), false))? {
            Finished::Not(answer) => not_now(&answer, &run, Some(route)),
            Finished::Run(done) => there(*done, route),
        };
    }
    let answer = propose(&store, &root, &run, clock)?;
    let Outcome::Planned(plan) = &answer.outcome else {
        return not_now(&answer, &run, None);
    };
    let grant = ask(None, false)(plan, &clock)?;
    keep(&store, plan)?;
    let applied = apply(&store, &root, &plan.run, &grant, &grant.granted_to, clock);
    let applied = applied.map_err(|e| match e.code {
        ErrorCode::OutcomeUnknown => e,
        _ => {
            let new = &plan.run;
            let message = format!("{e}; nothing was changed. 'fleet apply {new}' tries it again");
            Error::new(e.code, message)
        }
    })?;
    tell(&store, &plan.run, applied)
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
