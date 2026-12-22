use fleet::apply::reconcile;
use fleet::error::{Error, ErrorCode};
use fleet::inspect::{RunReport, inspect};
use fleet::measure::clock;
use fleet::model::RunState;
use fleet::remote::{self, LIMIT};

use super::{Reply, apply::show, find};

/// `fleet reconcile`. Needs no terminal: it only finishes or puts back what was
/// approved before.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let (root, store, run) = find(args, "fleet reconcile RUN")?;
    if let Some(sent) = remote::sent(&store, &run)? {
        let done = remote::reconcile(&store, &sent, LIMIT)?;
        let found = Ok((done.plan, done.report));
        return show(&run, done.applied, found, Some(&sent.route), exit);
    }
    let applied = reconcile(&store, &root, &run, clock)?;
    show(&run, applied, inspect(&store, &run), None, exit)
}

fn exit(report: &RunReport) -> u8 {
    match report.state {
        Some(RunState::Committed | RunState::RolledBack | RunState::Abandoned) => 0,
        Some(RunState::Conflict) => ErrorCode::NotManaged.exit_code(),
        _ => ErrorCode::OutcomeUnknown.exit_code(),
    }
}
