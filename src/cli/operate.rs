//! What all commands have in common that change something else than a skill. What
//! was named on the command line is what somebody wants. Only for what cannot be
//! undone they have to say it once more, when they see exactly what it is.

use std::env::var_os;
use std::fmt::Write as _;
use std::path::Path;

use fleet::error::{Error, ErrorCode, printable, quoted};
use fleet::hands::System;
use fleet::inspect::untold;
use fleet::measure::clock;
use fleet::model::{
    Approval, Millis, OPERATION_MS, Operation, OperationReport, Outcome, Proposal, Recovery, RunId,
    StepState, Task, Wish,
};
use fleet::operate::{self, Answered};
use fleet::remote::{self, LIMIT};
use fleet::store::Store;

use super::look::{Line, Place, Spot};
use super::{Reply, plan, terminal};

/// Plans what is wished for and carries it out. If any part of it is refused, or for
/// `--dry-run`, it only shows the plan.
pub fn carry_out(place: Place, wish: &Wish, is_dry_run: bool, json: bool) -> Result<Reply, Error> {
    place.find(|root, spot, title| {
        let mut line = Line::new(json);
        let approve = |proposal: &Proposal, now: &dyn Fn() -> Millis| {
            let Some(operation) = &proposal.operation else {
                return Ok(None);
            };
            if is_dry_run || !proposal.refused.is_empty() {
                return Ok(None);
            }
            approve(operation, title, now).map(Some)
        };
        let answered = match spot {
            Spot::Here(_) => here(root, wish, approve, &mut line),
            Spot::There(desired, target, _) => {
                let heard = line.heard();
                remote::operate(root, desired, target, wish, LIMIT, approve, heard)
            }
        };
        line.clear();
        match answered? {
            Answered::Proposal(proposal) => proposed(&proposal, title),
            Answered::Report(report) => {
                let run = report.operation.run.clone();
                reported(&report, title).map_err(|e| untold(&run, &e))
            }
        }
    })
}

fn here(
    root: &Path,
    wish: &Wish,
    approve: impl FnOnce(&Proposal, &dyn Fn() -> Millis) -> Result<Option<Approval>, Error>,
    line: &mut Line,
) -> Result<Answered, Error> {
    let home = var_os("HOME");
    let hands = System {
        home: home.as_deref().map(Path::new),
    };
    let store = Store::open(root)?;
    let proposal = operate::propose(&store, &hands, wish, &clock)?;
    let Some(approval) = approve(&proposal, &clock)? else {
        return Ok(Answered::Proposal(proposal));
    };
    let report = operate::carry_out(&store, &hands, &approval, &clock, &mut line.heard())?;
    Ok(Answered::Report(report))
}

fn approve(
    operation: &Operation,
    title: &str,
    now: &dyn Fn() -> Millis,
) -> Result<Approval, Error> {
    if operation.body.recovery != Recovery::Irreversible {
        return Ok(Approval::new(operation, now()));
    }
    let text = title.to_owned() + &describe(operation);
    terminal::approve(&text, "do this. It cannot be undone")?;
    Ok(Approval::confirmed(operation, now()))
}

/// `fleet inspect` for an operation. `None` if this is not the ID of one.
pub fn inspect(store: &Store, run: &RunId) -> Result<Option<Reply>, Error> {
    find(
        store,
        run,
        || operate::report(store, run),
        |sent| remote::inspect_operation(store, sent, LIMIT),
    )
}

/// `fleet reconcile` for an operation.
pub fn reconcile(store: &Store, run: &RunId) -> Result<Option<Reply>, Error> {
    let home = var_os("HOME");
    let hands = System {
        home: home.as_deref().map(Path::new),
    };
    find(
        store,
        run,
        || operate::settle(store, &hands, run, &clock),
        |sent| remote::settle_operation(store, sent, LIMIT),
    )
}

fn find(
    store: &Store,
    run: &RunId,
    here: impl FnOnce() -> Result<OperationReport, Error>,
    there: impl FnOnce(&fleet::model::SentOperation) -> Result<OperationReport, Error>,
) -> Result<Option<Reply>, Error> {
    if let Some(sent) = remote::sent_operation(store, run)? {
        let title = plan::there(&sent.target.id, Some(&sent.route));
        return reported(&there(&sent)?, &title).map(Some);
    }
    match operate::find(store, run)? {
        Some(_) => reported(&here()?, "").map(Some),
        None => Ok(None),
    }
}

/// What would be done, and nothing was.
fn proposed(proposal: &Proposal, title: &str) -> Result<Reply, Error> {
    let mut text = title.to_owned();
    if let Some(operation) = &proposal.operation {
        text += &describe(operation);
    }
    for refused in &proposal.refused {
        let _ = writeln!(
            text,
            "Not possible: {}\n  {}: {}",
            quoted(&refused.what),
            refused.error.code,
            refused.error
        );
    }
    text += "\nNothing was changed.\n";
    let mut reply = Reply::new(proposal, text)?;
    let refused = proposal.refused.first();
    reply.exit = refused.map_or(0, |refused| refused.error.code.exit_code());
    Ok(reply)
}

fn describe(operation: &Operation) -> String {
    let mut text = String::from("This is what Fleet would do:\n");
    for task in &operation.body.steps {
        text += &describe_task(task);
    }
    let _ = match operation.body.recovery {
        Recovery::Reversible => writeln!(text, "\nFleet can put this back."),
        Recovery::Compensable => writeln!(text, "\nThis can be made good again."),
        // Again, because the list can be longer than the screen.
        Recovery::Irreversible => writeln!(text, "\nTHIS CANNOT BE UNDONE:"),
    };
    for task in &operation.body.steps {
        if task.recovery() == Recovery::Irreversible {
            let _ = writeln!(text, "  {}\n    ID:    {}", name(task), printable(id(task)));
        }
    }
    text
}

/// What it does, in one line, and then exactly what it is about.
fn describe_task(task: &Task) -> String {
    let mut text = format!("  {}\n", name(task));
    match task {
        Task::StopContainer(task) => {
            let _ = writeln!(text, "    ID:    {}", printable(&task.id));
            let _ = writeln!(text, "    Image: {}", quoted(&task.image));
            let _ = writeln!(text, "    Docker: {}", printable(&task.endpoint));
            let _ = writeln!(
                text,
                "    It gets {} seconds to stop, and is ended by force after that.",
                task.patience_s
            );
            if task.is_removed {
                text += "    Docker removes it when it stops, with all data inside it and in its \
                         volumes without a name.\n";
            }
            if task.comes_back() {
                text += "    Docker starts it again when Docker itself starts.\n";
            }
        }
    }
    text
}

fn name(task: &Task) -> String {
    match task {
        Task::StopContainer(task) => format!("Stop the container {}", quoted(&task.name)),
    }
}

/// What tells it apart from another one with the same name.
fn id(task: &Task) -> &str {
    match task {
        Task::StopContainer(task) => &task.id,
    }
}

/// How to make good what was done, if that is one command.
fn remedy(task: &Task) -> Option<String> {
    match task {
        Task::StopContainer(task) if !task.is_removed => {
            Some(format!("docker start {}", task.id.get(..12)?))
        }
        Task::StopContainer(_) => None,
    }
}

fn reported(report: &OperationReport, title: &str) -> Result<Reply, Error> {
    let operation = &report.operation;
    let mut text = format!(
        "{title}Operation {}\nOutcome: {}\n\n",
        operation.run,
        match report.outcome {
            Outcome::NotStarted => "it did not begin",
            Outcome::Unfinished => "not finished. It still goes on, or it was stopped",
            Outcome::Done => "done, and read back",
            Outcome::Partly => "done in part",
            Outcome::NotDone => "not done",
            Outcome::Unknown => "unknown. Of at least one step nobody can tell yet what it did",
        }
    );
    let states = report.course.iter().flat_map(|course| &course.steps);
    let mut states = states.map(|step| (step.state, step.error.as_ref()));
    let mut remedies = Vec::new();
    for task in &operation.body.steps {
        let (state, error) = states.next().unwrap_or((StepState::Waiting, None));
        let _ = writeln!(text, "  {}: {}", name(task), told(state));
        if let Some(error) = error {
            let _ = writeln!(text, "    {}: {error}", error.code);
        }
        if state == StepState::Done {
            remedies.extend(remedy(task));
        }
    }
    if !remedies.is_empty() {
        let _ = writeln!(text, "\nTo start again:");
        for remedy in remedies {
            let _ = writeln!(text, "  {remedy}");
        }
    }
    match report.outcome {
        Outcome::NotStarted => {
            let _ = writeln!(
                text,
                "\nIf it was approved, it can still begin until {} minutes after it was planned.\n\
                 To take it back: fleet reconcile {}",
                OPERATION_MS / 60_000,
                operation.run
            );
        }
        Outcome::Unfinished | Outcome::Unknown => {
            let _ = writeln!(text, "\nTo look again: fleet reconcile {}", operation.run);
        }
        _ => {}
    }
    if let Some(unsettled) = report.course.as_ref().and_then(|c| c.unsettled.as_ref()) {
        let run = unsettled.run.as_ref();
        let which = run.map_or("An earlier operation".into(), |run| {
            format!("Operation {run}")
        });
        let _ = writeln!(
            text,
            "\n{which} was stopped halfway, and Fleet cannot tell how it ended:\n  {}",
            unsettled.error
        );
    }
    let mut reply = Reply::new(report, text)?;
    reply.exit = match report.outcome {
        Outcome::Done | Outcome::NotStarted => 0,
        Outcome::Unfinished | Outcome::Unknown => ErrorCode::OutcomeUnknown.exit_code(),
        Outcome::Partly | Outcome::NotDone => match report.error() {
            Some(error) => error.code.exit_code(),
            None => ErrorCode::Interrupted.exit_code(),
        },
    };
    reply.lost.run = report.course.as_ref().map(|_| operation.run.clone());
    Ok(reply)
}

fn told(state: StepState) -> &'static str {
    match state {
        StepState::Waiting => "not begun",
        StepState::Started => "going on, or stopped halfway",
        StepState::Done => "done",
        StepState::Already => "it was so already",
        StepState::Blocked => "blocked, so nothing was done",
        StepState::Failed => "failed",
        StepState::Unknown => "unknown",
    }
}
