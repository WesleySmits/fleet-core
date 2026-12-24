//! What all commands have in common that change something else than a skill. What
//! was named on the command line is what somebody wants. Only for what cannot be
//! undone they have to say it once more, when they see exactly what it is.

use std::env::var_os;
use std::fmt::Write as _;
use std::path::Path;

use fleet::disk::WayBack;
use fleet::error::{Error, ErrorCode, printable, quoted};
use fleet::hands::System;
use fleet::inspect::untold;
use fleet::measure::clock;
use fleet::model::{
    Approval, FolderTask, FormulaChange, Millis, Moved, NamedSnapshot, OPERATION_MS, Operation,
    OperationReport, Outcome, Proposal, Recovery, Refused, RestoreTask, RunId, SaveTask,
    StepRecord, StepState, TargetId, Task, UpdateTask, VolumeAt, Wish, WorktreeTask,
};
use fleet::operate::{self, Answered};
use fleet::remote::{self, LIMIT};
use fleet::store::Store;
use fleet::tools::is_old;
use lexopt::Parser;

use super::look::{Line, Place, Spot, since, size};
use super::text::{Text, Yes};
use super::{Reply, once, plan, terminal, usage};

/// The options `--dry-run` and `--yes`.
#[derive(Default)]
pub struct How {
    is_dry_run: bool,
    yes: Option<Yes>,
}

impl How {
    pub fn dry_run(&mut self) -> Result<(), Error> {
        self.is_dry_run = true;
        self.check()
    }

    pub fn yes(&mut self, args: &mut Parser) -> Result<(), Error> {
        let value = args.value().map_err(usage)?;
        once(&mut self.yes, "--yes", value.to_string_lossy().parse()?)?;
        self.check()
    }

    /// Both have no meaning for a command that only looks.
    pub fn is_given(&self) -> bool {
        self.is_dry_run || self.yes.is_some()
    }

    fn check(&self) -> Result<(), Error> {
        match self.is_dry_run && self.yes.is_some() {
            true => Err(usage("--dry-run changes nothing, so it cannot have --yes")),
            false => Ok(()),
        }
    }
}

/// Plans what is wished for and carries it out. For `--dry-run` it only shows the plan, and
/// also if a part of it is refused, unless the rest can go on without that.
pub fn carry_out(place: Place, wish: &Wish, how: &How, json: bool) -> Result<Reply, Error> {
    place.find(|root, spot, title| carry_out_at(root, &spot, title, wish, how, json))
}

/// The same for a computer that was found already.
pub fn carry_out_at(
    root: &Path,
    spot: &Spot<'_>,
    title: &str,
    wish: &Wish,
    how: &How,
    json: bool,
) -> Result<Reply, Error> {
    let mut line = Line::new(json);
    // Of a wish of which the rest goes on.
    let mut left_out = Vec::new();
    let approve = |proposal: &Proposal, now: &dyn Fn() -> Millis| {
        let Some(operation) = &proposal.operation else {
            return Ok(None);
        };
        if how.is_dry_run || !(proposal.refused.is_empty() || wish.can_be_partial()) {
            return Ok(None);
        }
        left_out.clone_from(&proposal.refused);
        let title = title.to_owned() + &refused(&left_out);
        approve(operation, title, now, how.yes.as_ref()).map(Some)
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
            let reply = reported(&report, title, spot.other());
            let mut reply = reply.map_err(|e| untold(&run, &e))?;
            reply.text += &refused(&left_out);
            if let (0, Some(first)) = (reply.exit, left_out.first()) {
                reply.exit = first.error.code.exit_code();
            }
            Ok(reply)
        }
    }
}

fn here(
    root: &Path,
    wish: &Wish,
    approve: impl FnOnce(&Proposal, &dyn Fn() -> Millis) -> Result<Option<Approval>, Error>,
    line: &mut Line,
) -> Result<Answered, Error> {
    let home = var_os("HOME");
    let hands = System::new(home.as_deref().map(Path::new), root);
    let store = Store::open(root)?;
    let mut heard = line.heard();
    let proposal = operate::propose(&store, &hands, wish, &clock, &mut |progress| {
        heard(progress);
        Ok(())
    })?;
    drop(heard);
    line.clear();
    let Some(approval) = approve(&proposal, &clock)? else {
        return Ok(Answered::Proposal(proposal));
    };
    let report = operate::carry_out(&store, &hands, &approval, &clock, &mut line.heard())?;
    Ok(Answered::Report(report))
}

/// A yes that somebody gives is always checked, also if the list became one that needs none.
fn approve(
    operation: &Operation,
    title: String,
    now: &dyn Fn() -> Millis,
    yes: Option<&Yes>,
) -> Result<Approval, Error> {
    let is_final = operation.body.recovery == Recovery::Irreversible;
    if is_final || yes.is_some() {
        let mut text = Text::from(title);
        text.append(&describe(operation));
        let what = match is_final {
            true => "do this. It cannot be undone",
            false => "do this",
        };
        // How far another computer was.
        terminal::start_line()?;
        terminal::approve(&text, what, yes)?;
    }
    Ok(match is_final {
        true => Approval::confirmed(operation, now()),
        false => Approval::new(operation, now()),
    })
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
    let hands = System::new(home.as_deref().map(Path::new), store.path());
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
        return reported(&there(&sent)?, &title, Some(&sent.target.id)).map(Some);
    }
    match operate::find(store, run)? {
        Some(_) => reported(&here()?, "", None).map(Some),
        None => Ok(None),
    }
}

/// What would be done, and nothing was.
fn proposed(proposal: &Proposal, title: &str) -> Result<Reply, Error> {
    let mut text = title.to_owned();
    if let Some(operation) = &proposal.operation {
        text += describe(operation).shown();
    }
    text += &refused(&proposal.refused);
    text += "\nNothing was changed.\n";
    let mut reply = Reply::new(proposal, text)?;
    let refused = proposal.refused.first();
    reply.exit = refused.map_or(0, |refused| refused.error.code.exit_code());
    Ok(reply)
}

fn refused(all: &[Refused]) -> String {
    let mut text = String::new();
    for Refused { what, error } in all {
        let _ = writeln!(text, "Not possible: {}", quoted(what));
        let _ = writeln!(text, "  {}: {error}", error.code);
    }
    text
}

fn describe(operation: &Operation) -> Text {
    let mut text = Text::from("This is what Fleet would do:\n");
    for task in &operation.body.steps {
        text.append(&describe_task(task, operation.body.made_at_ms));
    }
    let _ = match operation.body.recovery {
        Recovery::Reversible => writeln!(text, "\nFleet can put this back."),
        Recovery::Compensable => writeln!(text, "\nThis can be made good again."),
        // Again, because the list can be longer than the screen.
        Recovery::Irreversible => writeln!(text, "\nTHIS CANNOT BE UNDONE:"),
    };
    for task in &operation.body.steps {
        if task.recovery() == Recovery::Irreversible {
            let _ = writeln!(text, "  {}", name(task));
            text += &lost(task);
        }
    }
    text
}

/// What it does, in one line, and then exactly what it is about.
fn describe_task(task: &Task, now: Millis) -> Text {
    let mut text = Text::from(format!("  {}\n", name(task)));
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
        Task::DeleteSnapshot(task) => {
            let _ = writeln!(text, "    Name:   {}", quoted(&task.name));
            text += &volume(&task.volume);
            text += "    What it held can no longer be brought back from it. Nobody can tell how \
                     much room this gives.\n";
        }
        Task::ThinSnapshots(task) => {
            let _ = writeln!(text, "    Asked:  {} bytes", task.bytes);
            text += &volume(&task.volume);
            text += "    macOS itself chooses which of the snapshots below go. It can be all of \
                     them, or none.\n";
        }
        Task::CleanFolder(task) => text.append(&describe_folder(task, now)),
        Task::RemoveWorktree(task) => text.append(&describe_worktree(task, now)),
        Task::SaveWorktree(task) => text.append(&describe_save(task)),
        Task::RestoreWorktree(task) => text.append(&describe_restore(task, now)),
        Task::UpdateTool(task) => text.append(&describe_update(task, now)),
    }
    text
}

fn name(task: &Task) -> String {
    match task {
        Task::StopContainer(task) => format!("Stop the container {}", quoted(&task.name)),
        Task::DeleteSnapshot(task) => match &task.moment {
            Some(moment) => format!("Remove the Time Machine snapshot of {}", printable(moment)),
            None => format!("Remove the Time Machine snapshot {}", quoted(&task.name)),
        },
        Task::ThinSnapshots(task) => format!(
            "Let macOS remove Time Machine snapshots to free {}",
            size(task.bytes)
        ),
        Task::CleanFolder(task) => format!("Delete the folder {}", quoted(&task.path)),
        Task::RemoveWorktree(task) => format!("Remove the worktree {}", quoted(&task.path)),
        Task::SaveWorktree(task) => {
            format!("Move what is in no commit out of {}", quoted(&task.path))
        }
        Task::RestoreWorktree(task) => format!("Put a backup back in {}", quoted(&task.path)),
        Task::UpdateTool(task) => {
            let is_new = task.own().is_ok_and(|own| own.from.is_none());
            let verb = if is_new { "Install" } else { "Update" };
            format!("{verb} {} with Homebrew", task.formula)
        }
    }
}

fn volume(volume: &VolumeAt) -> String {
    format!(
        "    Volume: {} ({}), {}\n",
        printable(&volume.uuid),
        printable(&volume.device),
        quoted(&volume.mount_point)
    )
}

/// Exactly what is gone then, or can be, if the name of the step does not say it.
fn lost(task: &Task) -> String {
    let id = |id: &str| format!("    ID:    {}\n", printable(id));
    match task {
        Task::StopContainer(task) => id(&task.id),
        Task::DeleteSnapshot(task) => id(&task.uuid),
        Task::ThinSnapshots(task) => {
            let mut text = "    Each of these can be gone then:\n".to_owned();
            task.snapshots.iter().for_each(|one| text += &listed(one));
            text
        }
        Task::CleanFolder(_)
        | Task::RemoveWorktree(_)
        | Task::SaveWorktree(_)
        | Task::RestoreWorktree(_)
        | Task::UpdateTool(_) => String::new(),
    }
}

fn changed(one: &FormulaChange) -> String {
    match &one.from {
        Some(from) => format!("      {} {from} -> {}\n", one.formula, one.to),
        None => format!("      {} {}, which is new\n", one.formula, one.to),
    }
}

fn listed(one: &NamedSnapshot) -> String {
    format!("      {}  {}\n", printable(&one.uuid), quoted(&one.name))
}

/// What macOS chose, as far as anybody can tell.
fn chosen(task: &Task, step: &StepRecord) -> String {
    let Task::ThinSnapshots(task) = task else {
        let said = step.said.as_ref();
        return said.map_or(String::new(), |said| format!("    {}\n", printable(said)));
    };
    let mut text = String::new();
    if let Some(said) = &step.said {
        let _ = writeln!(text, "    tmutil said: {}", quoted(said));
    }
    if step.said.is_some() || !step.gone.is_empty() {
        let (gone, all) = (step.gone.len(), task.snapshots.len());
        let _ = writeln!(text, "    Gone when Fleet looked: {gone} of {all}");
    }
    let all = task.snapshots.iter();
    all.filter(|one| step.gone.contains(&one.uuid))
        .for_each(|one| text += &listed(one));
    if step.said.is_some() && step.gone.len() < task.snapshots.len() {
        text += "    macOS can still be removing more. Look again with 'fleet snapshots'.\n";
    }
    text
}

/// `now` is the clock of the computer that has the folder.
fn describe_folder(task: &FolderTask, now: Millis) -> Text {
    let back = match task.way_back {
        WayBack::Download => "download it again",
        _ => "build it again",
    };
    let mut lines = vec![
        ("What", task.category.why().into()),
        ("Size", measured(task.disk_bytes, task.files, task.folders)),
        ("Frees", freed(task.at_least_freed_bytes, task.snapshots)),
        ("Changed", Text::passing(since(now, task.changed_at_ms))),
        ("Back", back.into()),
        ("Git", "no repository around it keeps a file in it".into()),
    ];
    if task.asked != task.path {
        lines.push(("Named", quoted(&task.asked).into()));
    }
    table(&lines)
}

fn table(lines: &[(&str, Text)]) -> Text {
    let mut text = Text::default();
    for (name, value) in lines {
        let _ = write!(text, "    {:<8} ", format!("{name}:"));
        text.append(value);
        text += "\n";
    }
    text
}

/// The same files can take another number of bytes on the disk later.
fn measured(disk_bytes: u64, files: u64, folders: u64) -> Text {
    let mut text = Text::passing(size(disk_bytes));
    let _ = write!(text, " in {files} files and {folders} folders");
    text
}

/// The snapshots and the other files of the disk decide it, not this folder.
fn freed(at_least_bytes: Option<u64>, snapshots: Option<u64>) -> Text {
    Text::passing(match (at_least_bytes, snapshots) {
        (None, _) | (_, None) => "nobody can tell how much".into(),
        (Some(bytes), Some(0)) => format!("at least {}", size(bytes)),
        (Some(bytes), Some(snapshots)) => format!(
            "at least {}, but not before {snapshots} snapshots of this disk are gone. macOS \
             removes its own, mostly within a day",
            size(bytes)
        ),
    })
}

/// `now` is the clock of the computer that has the worktree.
fn describe_worktree(task: &WorktreeTask, now: Millis) -> Text {
    let branch = match &task.branch {
        Some(branch) => format!("{}. It stays, with all its commits", quoted(branch)),
        None => "none. Its commit is also somewhere else, and stays".into(),
    };
    let lines = [
        ("ID", task.worktree.to_string().into()),
        ("Project", quoted(&task.project_name).into()),
        ("Branch", branch.into()),
        ("Commit", printable(&task.head).into()),
        ("Size", measured(task.disk_bytes, task.files, task.folders)),
        ("Frees", freed(task.at_least_freed_bytes, task.snapshots)),
        ("Changed", Text::passing(since(now, task.last_change_ms))),
    ];
    let mut text = table(&lines);
    text += "    Everything in it goes: also what Git ignores, such as packages and builds, and what\n    \
             a commit does not keep of a file, such as tags and other extra attributes.\n    \
             What Git keeps for this worktree alone goes too: its log, its own settings, and a\n    \
             commit message that is not finished.\n";
    if !task.has_other_users {
        text += "    Fleet cannot see whether a program of another user works in it.\n";
    }
    text
}

/// `now` is the clock of the computer that has this Homebrew.
fn describe_update(task: &UpdateTask, now: Millis) -> Text {
    let mut text = Text::from("    All that changes:\n");
    for one in &task.changes {
        text += &changed(one);
    }
    let names = |all: &[String]| {
        let all: Vec<_> = all.iter().map(|name| printable(name)).collect();
        all.join(", ")
    };
    if !task.can_break.is_empty() {
        let _ = writeln!(
            text,
            "    These can stop working. They use some of it, and are not known to be up to date: {}.\n    \
             'brew upgrade NAME' gets a version that fits.",
            names(&task.can_break)
        );
    }
    if !task.stay.is_empty() {
        let _ = writeln!(
            text,
            "    These use some of it too, and stay as they are: {}.",
            names(&task.stay)
        );
    }
    if is_old(now, task.listed_at_ms) {
        // The versions above are what matters, and they are in the yes.
        text.append(&Text::passing(format!(
            "    Homebrew got its list of versions {}, so there can be newer ones. 'brew update'\n    \
             gets a new list.\n",
            since(now, task.listed_at_ms)
        )));
    }
    text
}

fn describe_save(task: &SaveTask) -> Text {
    let commit = task.head.as_deref().unwrap_or("no commit yet");
    let commit = printable(commit.get(..12).unwrap_or(commit));
    let branch = match &task.branch {
        Some(branch) => format!("{}, at {commit}", printable(branch)),
        None => format!("none, at {commit}"),
    };
    let mut text = Text::from(format!(
        "    Branch: {branch}\n    To:     a backup in {}\n{}",
        quoted(&task.git_dir),
        moved(&task.moved)
    ));
    text += "    The worktree gets the versions of the last commit back.\n";
    if task.staged > 0 {
        let _ = writeln!(
            text,
            "    {} of these are staged. Putting them back does not stage them again.",
            task.staged
        );
    }
    text
}

/// `now` is the clock of the computer that has the backup.
fn describe_restore(task: &RestoreTask, now: Millis) -> Text {
    let text = format!(
        "    Backup: {}, saved {}\n    From:   {}\n{}    Nothing is staged again.\n",
        task.backup,
        since(now, task.saved_at_ms),
        quoted(&task.folder),
        moved(&task.moved)
    );
    text.into()
}

fn moved(moved: &Moved) -> String {
    let counts = [
        (moved.changed, "changed"),
        (moved.deleted, "deleted"),
        (moved.new, "new"),
        (moved.ignored, "ignored"),
    ];
    let counts = counts.iter().filter(|(count, _)| *count > 0);
    let counts: Vec<_> = counts
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
    let mut text = format!(
        "    What:   {}, {}\n",
        counts.join(", "),
        size(moved.disk_bytes)
    );
    for path in &moved.first {
        let _ = writeln!(text, "      {}", quoted(path));
    }
    let more = moved.count() as usize - moved.first.len();
    if more > 0 {
        let _ = writeln!(text, "      and {more} more");
    }
    text
}

/// How to make good what was done, if that is one command.
fn remedy(task: &Task, run: &RunId, other: Option<&TargetId>) -> Option<String> {
    match task {
        Task::SaveWorktree(_) => {
            let there = other.map_or(String::new(), |id| format!(" --target {id}"));
            Some(format!("fleet worktrees restore {run}{there}"))
        }
        Task::StopContainer(task) if !task.is_removed => {
            Some(format!("docker start {}", task.id.get(..12)?))
        }
        Task::StopContainer(_)
        | Task::DeleteSnapshot(_)
        | Task::ThinSnapshots(_)
        | Task::CleanFolder(_)
        | Task::RemoveWorktree(_)
        | Task::RestoreWorktree(_)
        | Task::UpdateTool(_) => None,
    }
}

/// These go file by file, and what went before it stopped does not come back.
fn can_have_lost(task: &Task, step: &StepRecord) -> bool {
    matches!(task, Task::CleanFolder(_) | Task::RemoveWorktree(_))
        && step.state == StepState::Failed
}

/// `other` is the computer that it is about, if that is not this one.
fn reported(
    report: &OperationReport,
    title: &str,
    other: Option<&TargetId>,
) -> Result<Reply, Error> {
    let operation = &report.operation;
    let steps = || {
        let steps = report.course.iter().flat_map(|course| &course.steps);
        operation.body.steps.iter().zip(steps)
    };
    let mut text = format!(
        "{title}Operation {}\nOutcome: {}\n\n",
        operation.run,
        match report.outcome {
            Outcome::NotStarted => "it did not begin",
            Outcome::Unfinished => "not finished. It still goes on, or it was stopped",
            Outcome::Done if steps().any(|(task, step)| is_only_told(task, step)) => ENDED,
            Outcome::Done => "done, and read back",
            Outcome::Partly => "done in part",
            Outcome::NotDone if steps().any(|(task, step)| can_have_lost(task, step)) => {
                "not done, or only in part"
            }
            Outcome::NotDone => "not done",
            Outcome::Unknown => "unknown. Of at least one step nobody can tell yet what it did",
        }
    );
    let mut steps = steps().map(|(_, step)| step);
    let mut remedies = Vec::new();
    for task in &operation.body.steps {
        let step = steps.next();
        let told = step.map_or(told(StepState::Waiting), |step| match step.state {
            StepState::Done if is_only_told(task, step) => ENDED,
            state => told(state),
        });
        let _ = writeln!(text, "  {}: {told}", name(task));
        if let Some(error) = step.and_then(|step| step.error.as_ref()) {
            let _ = writeln!(text, "    {}: {error}", error.code);
        }
        text += &step.map_or(String::new(), |step| chosen(task, step));
        // Of a save that failed, a part can be in the backup.
        let has_part = |step: &StepRecord| {
            matches!(task, Task::SaveWorktree(_))
                && step.state == StepState::Failed
                && step.said.is_some()
        };
        if step.is_some_and(|step| step.state == StepState::Done || has_part(step)) {
            remedies.extend(remedy(task, &operation.run, other));
        }
    }
    if !remedies.is_empty() {
        let is_save = |task: &Task| matches!(task, Task::SaveWorktree(_));
        text += match operation.body.steps.iter().any(is_save) {
            true => "\nTo put it back:\n",
            false => "\nTo start again:\n",
        };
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

/// Nobody can read back whether macOS did as much as it was asked.
const ENDED: &str = "macOS ended this without an error";

fn is_only_told(task: &Task, step: &StepRecord) -> bool {
    matches!(task, Task::ThinSnapshots(_)) && step.said.is_some()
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

#[cfg(test)]
mod tests {
    use fleet::model::{
        CheckoutId, Course, Digest, OperationBody, SnapshotTask, ThinTask, UnsavedKind,
    };

    use super::*;

    const UUID: &str = "00000000-0000-4000-8000-00000000000A";
    const NAME: &str = "com.apple.TimeMachine.2026-01-05-143012.local";

    fn asked(run: u8, at: Millis, task: Task) -> Text {
        let run = RunId::from_random([run; 16]);
        describe(&Operation::new(run, OperationBody::new(at, vec![task])).unwrap())
    }

    fn question(task: Task) -> String {
        asked(1, 1, task).shown().to_owned()
    }

    /// What was measured and how long ago something was says nothing about what is lost.
    #[test]
    fn a_yes_holds_while_only_time_goes_by() {
        const DAY: Millis = 24 * 60 * 60 * 1000;
        let now = 100 * DAY;
        let folder = FolderTask {
            path: "/a/target".into(),
            asked: "/a/target".into(),
            category: fleet::disk::Category::RustTarget,
            way_back: WayBack::Rebuild,
            volume: UUID.into(),
            device: 1,
            inode: 2,
            disk_bytes: 4096,
            at_least_freed_bytes: Some(4096),
            snapshots: Some(0),
            changed_at_ms: now - DAY,
            files: 3,
            folders: 1,
            contents: Digest::of(b""),
        };
        let yes = |at, task: &FolderTask| {
            let text = asked(at as u8, at, Task::CleanFolder(task.clone()));
            text.yes("do this")
        };
        let mut later = folder.clone();
        (later.disk_bytes, later.at_least_freed_bytes) = (8192, None);
        later.snapshots = Some(2);
        assert_eq!(yes(now, &folder), yes(now + DAY, &later));
        (later.files, later.contents) = (4, Digest::of(b"a"));
        assert_ne!(yes(now, &folder), yes(now, &later));

        let change = |to: &str| FormulaChange {
            formula: "jq".parse().unwrap(),
            from: Some("1".parse().unwrap()),
            to: to.parse().unwrap(),
        };
        let update = UpdateTask {
            formula: "jq".parse().unwrap(),
            command: "jq".parse().unwrap(),
            changes: vec![change("2")],
            can_break: vec![],
            stay: vec![],
            listed_at_ms: now,
        };
        let yes = |at, task: &UpdateTask| {
            let text = asked(1, at, Task::UpdateTool(task.clone()));
            (text.yes("do this"), text.shown().contains("brew update"))
        };
        let (first, is_old) = yes(now, &update);
        assert!(!is_old);
        // The list got old, and that alone is only good to know.
        assert_eq!(yes(now + 30 * DAY, &update), (first.clone(), true));
        for change in [
            UpdateTask {
                changes: vec![change("3")],
                ..update.clone()
            },
            UpdateTask {
                can_break: vec!["php".into()],
                ..update.clone()
            },
            UpdateTask {
                stay: vec!["php".into()],
                ..update.clone()
            },
        ] {
            assert_ne!(yes(now, &change).0, first, "{change:?}");
        }
    }

    /// A person says yes to this text, and nothing brings a snapshot back.
    #[test]
    fn the_question_names_every_snapshot_that_can_go() {
        let volume = VolumeAt {
            uuid: "00000000-0000-4000-8000-000000000005".into(),
            mount_point: "/System/Volumes/Data".into(),
            device: "disk3s5".into(),
        };
        let (uuid, name) = (UUID.to_owned(), NAME.to_owned());
        let thin = Task::ThinSnapshots(ThinTask {
            volume: volume.clone(),
            bytes: 20_000_000_000,
            snapshots: vec![NamedSnapshot {
                uuid: uuid.clone(),
                name: name.clone(),
            }],
        });
        let text = question(thin.clone());
        let (_, last) = text.split_once("THIS CANNOT BE UNDONE").unwrap();
        assert!(last.contains(UUID) && last.contains(NAME), "{text}");
        for part in ["macOS itself chooses", "20000000000 bytes", "disk3s5"] {
            assert!(text.contains(part), "{text}");
        }
        assert!(!text.contains("tmutil said"));

        let text = question(Task::DeleteSnapshot(SnapshotTask {
            volume,
            uuid,
            name,
            moment: Some("2026-01-05 14:30:12".into()),
        }));
        let (_, last) = text.split_once("THIS CANNOT BE UNDONE").unwrap();
        assert!(last.contains(UUID) && last.contains("14:30:12"), "{text}");
        assert!(text.contains(NAME) && text.contains("disk3s5"), "{text}");
    }

    /// The command has to work on the computer where somebody reads it.
    #[test]
    fn a_save_that_failed_shows_how_to_put_back_what_moved() {
        let path = "/home/example/side";
        let mut moved = Moved::default();
        moved.add("new", UnsavedKind::New, Some(4096));
        let task = Task::SaveWorktree(SaveTask {
            worktree: CheckoutId::of(path),
            path: path.into(),
            git_dir: "/home/example/shop/.git".into(),
            branch: None,
            head: None,
            moved,
            staged: 0,
            contents: Digest::of(b""),
        });
        let run = RunId::from_random([1; 16]);
        let operation = Operation::new(run.clone(), OperationBody::new(1, vec![task])).unwrap();
        let laptop: TargetId = "laptop".parse().unwrap();
        let text = |said: Option<&str>, other| {
            let mut course = Course::new(&operation, &Approval::confirmed(&operation, 1), 1);
            let error = Error::new(ErrorCode::NotPermitted, "a folder is locked");
            let step = StepRecord::new(StepState::Failed, 1, Some(error));
            course.steps = vec![step.with_said(said.map(str::to_owned))];
            course.ended_at_ms = Some(1);
            let report = OperationReport::new(operation.clone(), Some(course)).unwrap();
            reported(&report, "", other).unwrap().text
        };
        let back = format!("fleet worktrees restore {run}");
        let part = Some("1 of 2 changes are in the backup now");
        assert!(text(part, None).contains(&format!("{back}\n")));
        let there = text(part, Some(&laptop));
        assert!(
            there.contains(&format!("{back} --target laptop\n")),
            "{there}"
        );
        assert!(there.contains("1 of 2 changes"), "{there}");
        // Nothing moved, so there is nothing to put back.
        assert!(!text(None, None).contains("restore"));
    }

    /// `tmutil` says "fine", and nobody can check that it did what it was asked.
    #[test]
    fn only_what_was_read_back_is_told_as_that() {
        let named = |last: char| NamedSnapshot {
            uuid: format!("{}{last}", &UUID[..35]),
            name: NAME.into(),
        };
        let body = OperationBody::new(
            1,
            vec![Task::ThinSnapshots(ThinTask {
                volume: VolumeAt {
                    uuid: "00000000-0000-4000-8000-000000000005".into(),
                    mount_point: "/System/Volumes/Data".into(),
                    device: "disk3s5".into(),
                },
                bytes: 1,
                snapshots: vec![named('A'), named('B')],
            })],
        );
        let operation = Operation::new(RunId::from_random([1; 16]), body).unwrap();
        let text = |said: Option<&str>, gone: &[char]| {
            let mut course = Course::new(&operation, &Approval::confirmed(&operation, 1), 1);
            let gone = gone.iter().map(|last| named(*last).uuid).collect();
            let step = StepRecord::new(StepState::Done, 1, None);
            course.steps = vec![step.with_said(said.map(str::to_owned)).with_gone(gone)];
            course.ended_at_ms = Some(1);
            let report = OperationReport::new(operation.clone(), Some(course)).unwrap();
            reported(&report, "", None).unwrap().text
        };
        for gone in [&[][..], &['A']] {
            let text = text(Some("\u{1b}[2JThinned"), gone);
            assert!(
                !text.contains("read back") && !text.contains('\u{1b}'),
                "{text}"
            );
            let count = format!("looked: {} of 2", gone.len());
            for part in ["without an error", "Thinned", &count, "'fleet snapshots'"] {
                assert!(text.contains(part), "{text}");
            }
        }
        // Nobody saw how it ended, but all of them are gone.
        assert!(text(None, &['A', 'B']).contains("read back"));
    }
}
