use std::fmt::Write as _;

use fleet::error::{Error, ErrorCode, quoted};
use fleet::inspect::{Now, RunReport, inspect};
use fleet::measure::clock;
use fleet::model::{ChangeState, Plan, RunState};

use super::{Reply, find, plan, status};

/// `fleet inspect`. Reads only, and makes nothing.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let (_, store, run) = find(args, "fleet inspect RUN")?;
    let (plan, report) = inspect(&store, &run)?;
    let mut reply = Reply::new(&report, text(&plan, &report))?;
    if report.state.is_some_and(|state| !state.is_final()) {
        reply.exit = ErrorCode::OutcomeUnknown.exit_code();
    }
    Ok(reply)
}

pub fn text(plan: &Plan, report: &RunReport) -> String {
    let mut text = format!(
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
    let _ = writeln!(text, "\nSkills folder: {}", quoted(&report.folder));
    for link in &report.links {
        let side = |tree| plan::side(&plan.body, &link.name, tree);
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
    if report.state.is_some_and(|state| !state.is_final()) {
        let _ = writeln!(text, "\nTo finish this run: fleet reconcile {}", report.run);
    }
    let _ = writeln!(text, "\nDigest: {}", report.plan);
    text
}

fn outcome(state: Option<RunState>) -> &'static str {
    match state {
        None => {
            "there is no journal of this run here. So there is no evidence here that the plan was \
             carried out"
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
