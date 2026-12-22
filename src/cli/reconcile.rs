use fleet::apply::{Applied, reconcile};
use fleet::error::{Error, ErrorCode};
use fleet::inspect::{inspect, untold};
use fleet::measure::clock;
use fleet::model::{RunId, RunState};
use fleet::store::Store;

use super::{Reply, apply::BEFORE, find, inspect::text};

/// `fleet reconcile`. Needs no terminal: it only finishes or puts back what was
/// approved before.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let (root, store, run) = find(args, "fleet reconcile RUN")?;
    let applied = reconcile(&store, &root, &run, clock)?;
    tell(&store, &run, applied).map_err(|e| match applied {
        Applied::Now => untold(&run, &e),
        Applied::Before => e,
    })
}

fn tell(store: &Store, run: &RunId, applied: Applied) -> Result<Reply, Error> {
    let (plan, report) = inspect(store, run)?;
    let mut text = text(&plan, &report);
    if applied == Applied::Before {
        text.insert_str(0, BEFORE);
    }
    let mut reply = Reply::new(&report, text)?;
    reply.exit = match report.state {
        Some(RunState::Committed | RunState::RolledBack | RunState::Abandoned) => 0,
        Some(RunState::Conflict) => ErrorCode::NotManaged.exit_code(),
        _ => ErrorCode::OutcomeUnknown.exit_code(),
    };
    reply.run = Some(run.clone());
    Ok(reply)
}
