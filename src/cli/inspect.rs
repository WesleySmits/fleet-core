use std::fmt::Write as _;

use fleet::error::{Error, ErrorCode, quoted};
use fleet::inspect::{Now, RunReport, inspect};
use fleet::measure::clock;
use fleet::model::{ChangeState, PLAN_MS, Plan, Route, RunState};
use fleet::remote::{self, LIMIT};

use fleet::store::Store;

use super::{Reply, find_with, operate, plan, status};

/// `fleet inspect`. Reads only, and makes nothing.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let (_, store, run) = find_with(args, "fleet inspect RUN", Store::find_run_or_operation)?;
    if let Some(reply) = operate::inspect(&store, &run)? {
        return Ok(reply);
    }
    let sent = remote::sent(&store, &run)?;
    let (plan, report) = match &sent {
        None => inspect(&store, &run)?,
        Some(sent) => (sent.plan.clone(), remote::inspect(&store, sent, LIMIT)?),
    };
    let route = sent.as_ref().map(|sent| &sent.route);
    let mut reply = Reply::new(&report, text(&plan, &report, route))?;
    if report.state.is_some_and(|state| !state.is_final()) {
        reply.exit = ErrorCode::OutcomeUnknown.exit_code();
    }
    Ok(reply)
}

/// `route` leads to the computer that the run is about, if that is another one.
pub fn text(plan: &Plan, report: &RunReport, route: Option<&Route>) -> String {
    let mut text = plan::there(&report.target.id, route);
    let _ = write!(
        text,
        "Run {}, to {}\nOutcome: {}\n",
        report.run,
        plan::purpose(&plan.body),
        outcome(report.state)
    );
    if let Some(reason) = &report.reason {
        let _ = writeln!(text, "Reason: {}: {reason}", reason.code);
    }
    if let Some(at) = report.changed_at_ms {
        let age = clock().checked_sub(at);
        let _ = writeln!(text, "Last step: {}", status::ago(age));
    }
    let _ = writeln!(text, "\nFolder: {}", quoted(&report.folder));
    for link in &report.links {
        let theirs = (link.foreign.as_deref(), link.kept.as_ref());
        let side = |tree| plan::side(plan, &link.name, tree, theirs);
        let _ = writeln!(
            text,
            "  {}\n    before:  {}\n    planned: {}\n    journal: {}",
            link.name,
            side(&link.before),
            side(&link.after),
            change(link.change)
        );
        if let Some(now) = link.now {
            let _ = writeln!(text, "    now:     {}", there(now));
        }
    }
    let left = &report.left_alone;
    if !left.paths.is_empty() {
        text += "\nIn the way, or not put back. Fleet left this alone:\n";
        for path in &left.paths {
            let _ = writeln!(text, "  {}", quoted(path));
        }
    }
    if left.omitted > 0 {
        let _ = writeln!(text, "  and {} more", left.omitted);
    }
    let has_looked = report.links.iter().any(|link| link.now.is_some());
    match report.temporary.as_deref() {
        None if has_looked => {
            text += "\nFleet cannot see whether a temporary name of this run is still used.\n";
        }
        None | Some([]) => {}
        Some(paths) => {
            text += "\nUnder a temporary name of this run now. It can be yours, so look before you \
                     delete it:\n";
            for path in paths {
                let _ = writeln!(text, "  {}", quoted(path));
            }
        }
    }
    if report.state.is_none() && route.is_some() {
        let _ = writeln!(
            text,
            "\nIf you approved it, it can still begin until the plan expires, {} minutes after it \
             was made.\nTo take the plan back: fleet reconcile {}",
            PLAN_MS / 60_000,
            report.run
        );
    }
    if report.state.is_some_and(|state| !state.is_final()) {
        let _ = writeln!(text, "\nTo finish this run: fleet reconcile {}", report.run);
    }
    let _ = writeln!(text, "\nDigest: {}", report.plan);
    text
}

fn outcome(state: Option<RunState>) -> &'static str {
    match state {
        None => {
            "there is no journal of this run on the computer that it is for. So there is no \
             evidence that the plan was carried out"
        }
        Some(RunState::Committed) => "committed. Every link was changed and read back",
        Some(RunState::Abandoned) => "abandoned. This run changed no link",
        Some(RunState::RolledBack) => "rolled back. Every link that was changed was put back",
        Some(RunState::Conflict) => {
            "conflict. Something is not as this run left it. That was left alone, and the rest was \
             put back"
        }
        Some(RunState::Unknown) => {
            "unknown. A link could not be put back. This run is not finished"
        }
        Some(RunState::Authorized | RunState::Prepared) => {
            "not finished. No link was changed yet. It still runs, or it stopped"
        }
        Some(RunState::Switching | RunState::Verifying) => {
            "not finished. Links can be old or new. It still runs, or it stopped"
        }
    }
}

fn change(state: ChangeState) -> &'static str {
    match state {
        ChangeState::NotStarted => "not started",
        ChangeState::Intended => "announced, but not confirmed",
        ChangeState::Done => "changed",
        ChangeState::UndoIntended => "changed, and putting it back was not confirmed",
        ChangeState::Undone => "changed and put back",
    }
}

fn there(now: Now) -> &'static str {
    match now {
        Now::AsBefore => "as before",
        Now::AsAfter => "as planned",
        Now::Modified => "a link of Fleet, but the files that it leads to were changed",
        Now::Nothing => "nothing",
        Now::SomethingElse => "something else",
        Now::Unreadable => "cannot be read",
    }
}
