use fleet::apply::apply;
use fleet::error::{Error, ErrorCode};
use fleet::measure::clock;
use fleet::model::RunId;
use fleet::plan::{Answer, Outcome, keep};
use fleet::rollback::propose;

use super::apply::{ask, tell};
use super::{Reply, find, plan};

/// `fleet rollback`. Like `plan` and `apply` in one: it is stored only after
/// somebody typed `yes`.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let (root, store, run) = find(args, "fleet rollback RUN")?;
    let answer = propose(&store, &root, &run, clock)?;
    let Outcome::Planned(plan) = &answer.outcome else {
        return not_now(&answer, &run);
    };
    let grant = ask(plan, &plan.body.owner)?;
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

fn not_now(answer: &Answer, run: &RunId) -> Result<Reply, Error> {
    let Outcome::Refused(refusals) = &answer.outcome else {
        let text = format!(
            "Nothing to change: every link is as it was before run {run}.\nNo plan was stored.\n"
        );
        return Reply::new(answer, text);
    };
    let text = plan::refused(&format!("Run {run} cannot be rolled back"), refusals);
    let mut reply = Reply::new(answer, text)?;
    reply.exit = ErrorCode::NotManaged.exit_code();
    Ok(reply)
}
