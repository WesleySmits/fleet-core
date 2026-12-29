use std::path::Path;

use fleet::apply::reconcile;
use fleet::error::{Error, ErrorCode};
use fleet::failure::{Action, Failure};
use fleet::inspect::{RunReport, inspect};
use fleet::measure::clock;
use fleet::model::{RunId, RunState};
use fleet::remote::{self, LIMIT};

use fleet::store::Store;

use super::{Reply, apply::show, find_with, operate};

/// `fleet reconcile`. Needs no terminal: it only finishes or puts back what was
/// approved before.
pub fn run(args: lexopt::Parser) -> Result<Reply, Failure> {
    let expected = "fleet reconcile RUN";
    let (root, store, run) = find_with(args, expected, Store::find_run_or_operation)?;
    finish(&root, &store, &run).map_err(|error| {
        // All of this is made to be done again until it works.
        let Action { began, .. } = Action::after(error.code);
        Failure::during(error, began, true)
    })
}

fn finish(root: &Path, store: &Store, run: &RunId) -> Result<Reply, Error> {
    if let Some(reply) = operate::reconcile(store, run)? {
        return Ok(reply);
    }
    if let Some(sent) = remote::sent(store, run)? {
        let done = remote::reconcile(store, &sent, LIMIT)?;
        let found = Ok((done.plan, done.report));
        return show(run, done.applied, found, Some(&sent.route), exit);
    }
    let applied = reconcile(store, root, run, clock)?;
    show(run, applied, inspect(store, run), None, exit)
}

fn exit(report: &RunReport) -> u8 {
    match report.state {
        Some(RunState::Committed | RunState::RolledBack | RunState::Abandoned) => 0,
        Some(RunState::Conflict) => ErrorCode::NotManaged.exit_code(),
        _ => ErrorCode::OutcomeUnknown.exit_code(),
    }
}
