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
use fleet::model::worktree::PullRequest;
use fleet::model::{
    Approval, FolderTask, FormulaChange, Millis, Moved, NamedSnapshot, OPERATION_MS, Operation,
    OperationReport, Outcome, Proposal, Recovery, Refused, RestoreTask, RunId, SaveTask,
    StepRecord, StepState, Target, TargetId, Task, UpdateTask, VolumeAt, Wish, WorktreeTask,
};
use fleet::operate::{self, Answered};
use fleet::remote::{self, LIMIT};
use fleet::store::Store;
use fleet::tools::is_old;
use lexopt::Parser;

use super::look::{Line, Place, Spot, since, size};
use super::text::{Text, Yes};
use super::{Reply, once, plan, terminal, usage};

/// The options `--dry-run`, `--review` and `--yes`.
#[derive(Default)]
pub struct How {
    is_dry_run: bool,
    review: bool,
    yes: Option<Yes>,
}

impl How {
    pub fn review(&mut self, json: bool) -> Result<(), Error> {
        if !json || self.review {
            return Err(usage("use --review once with --json"));
        }
        self.review = true;
        self.check()
    }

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
        self.review || self.is_dry_run || self.yes.is_some()
    }

    fn check(&self) -> Result<(), Error> {
        if self.review && (self.is_dry_run || self.yes.is_some()) {
            return Err(usage("--review cannot have --dry-run or --yes"));
        }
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
    let mut review = None;
    let mut approve = |proposal: &Proposal, on: &On<'_>, now: &dyn Fn() -> Millis| {
        let Some(operation) = &proposal.operation else {
            return Ok(None);
        };
        if how.is_dry_run || !(proposal.refused.is_empty() || wish.can_be_partial()) {
            return Ok(None);
        }
        left_out.clone_from(&proposal.refused);
        // Only if there is a question. What needs no yes goes on without a name and an ID.
        let text = || {
            let (title, id) = on()?;
            question(operation, &left_out, (&title, &id))
        };
        if how.review {
            let question = text()?;
            let code = question.yes(action(operation));
            review = Some((question.shown().to_owned(), code.to_string()));
            return Ok(None);
        }
        approve(operation, text, now, how.yes.as_ref()).map(Some)
    };
    let answered = match spot {
        Spot::Here(_) => {
            let on = || {
                let (name, id) = remote::this_computer(root)?;
                Ok(match title {
                    "" => (format!("Computer: {name}, which is this one\n"), id),
                    title => (title.to_owned(), id),
                })
            };
            let approve =
                |proposal: &Proposal, now: &dyn Fn() -> Millis| approve(proposal, &on, now);
            here(root, wish, approve, &mut line)
        }
        Spot::There(desired, target, _) => {
            let heard = line.heard();
            let approve = |proposal: &Proposal, there: &Target, now: &dyn Fn() -> Millis| {
                let on = || Ok((title.to_owned(), there.instance.to_string()));
                approve(proposal, &on, now)
            };
            remote::operate(root, desired, target, wish, LIMIT, approve, heard)
        }
    };
    line.clear();
    match answered? {
        Answered::Proposal(proposal) if how.review => {
            let (question, approval_code) = review.unzip();
            let exit = proposal
                .refused
                .first()
                .map_or(0, |r| r.error.code.exit_code());
            let review = Review {
                proposal,
                question,
                approval_code,
            };
            let mut reply = Reply::new(&review, String::new())?;
            reply.exit = exit;
            Ok(reply)
        }
        Answered::Proposal(proposal) => proposed(&proposal, title),
        Answered::Report(report) => {
            let run = report.operation.run.clone();
            let reply = reported(&report, title, spot.other());
            let mut reply = reply.map_err(|e| untold(&run, &e))?;
            reply.text += refused(&left_out).shown();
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

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    proposal: Proposal,
    question: Option<String>,
    approval_code: Option<String>,
}

impl fleet::contract::Message for Review {
    const SCHEMA: &'static str = "fleet.operation-review";
    /// 1.1: `pull_request` in the task `remove-worktree`. 1.2: `integrated` in that.
    const VERSION: fleet::contract::Version = fleet::contract::Version { major: 1, minor: 2 };
}

fn action(operation: &Operation) -> &'static str {
    match operation.body.recovery {
        Recovery::Irreversible => "do this. It cannot be undone",
        _ => "do this",
    }
}

/// A yes that somebody gives is always checked, also if the list became one that needs none.
fn approve(
    operation: &Operation,
    text: impl FnOnce() -> Result<Text, Error>,
    now: &dyn Fn() -> Millis,
    yes: Option<&Yes>,
) -> Result<Approval, Error> {
    let is_final = operation.body.recovery == Recovery::Irreversible;
    if is_final || yes.is_some() {
        let what = action(operation);
        let text = text()?;
        // How far another computer was.
        terminal::start_line()?;
        terminal::approve(&text, what, yes)?;
    }
    Ok(match is_final {
        true => Approval::confirmed(operation, now()),
        false => Approval::new(operation, now()),
    })
}

/// The top of the text about one computer, and the ID of that.
type On<'a> = dyn Fn() -> Result<(String, String), Error> + 'a;

/// What somebody says yes to. It is about one computer: how it is called at the top of the
/// text, and its ID, because a name can move to another one.
fn question(
    operation: &Operation,
    left_out: &[Refused],
    (title, computer): (&str, &str),
) -> Result<Text, Error> {
    let mut text = Text::from(title);
    text.append(&refused(left_out));
    text.append(&describe(operation));
    let left_out: Vec<_> = left_out.iter().map(|r| (&r.what, r.error.code)).collect();
    let steps: Vec<_> = operation.body.steps.iter().map(lasting).collect();
    text.bind(&(computer, left_out, steps))?;
    Ok(text)
}

/// A task without what changes by itself while the task stays the same. A yes is bound to
/// all the rest, also to what the text does not show, such as which files there are.
fn lasting(task: &Task) -> Task {
    let mut task = task.clone();
    match &mut task {
        Task::CleanFolder(task) => {
            // The disk has an ID, and another number each time that it is connected.
            (task.device, task.disk_bytes) = (0, 0);
            (task.at_least_freed_bytes, task.snapshots) = (None, None);
        }
        Task::RemoveWorktree(task) => {
            (task.device, task.disk_bytes) = (0, 0);
            (task.at_least_freed_bytes, task.snapshots) = (None, None);
        }
        Task::UpdateTool(task) => task.listed_at_ms = 0,
        Task::StopContainer(_)
        | Task::DeleteSnapshot(_)
        | Task::ThinSnapshots(_)
        | Task::SaveWorktree(_)
        | Task::RestoreWorktree(_) => {}
    }
    task
}

/// `fleet inspect` for an operation. `None` if this is not the ID of one.
pub fn inspect(store: &Store, run: &RunId) -> Result<Option<Reply>, Error> {
    find(
        store,
        run,
        || operate::report(store, run),
        |sent| remote::inspect_operation(store, sent, LIMIT),
        |e| e,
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
        // It is written down how it ended, and only cannot be shown.
        |e| untold(run, &e),
    )
}

fn find(
    store: &Store,
    run: &RunId,
    here: impl FnOnce() -> Result<OperationReport, Error>,
    there: impl FnOnce(&fleet::model::SentOperation) -> Result<OperationReport, Error>,
    unshown: impl Fn(Error) -> Error,
) -> Result<Option<Reply>, Error> {
    if let Some(sent) = remote::sent_operation(store, run)? {
        let title = plan::there(&sent.target.id, Some(&sent.route));
        let reply = reported(&there(&sent)?, &title, Some(&sent.target.id));
        return reply.map(Some).map_err(unshown);
    }
    match operate::report(store, run) {
        Err(e) if e.code == ErrorCode::UnknownRun => Ok(None),
        // Also one without its plan: it began, so it is not something that nobody knows.
        _ => reported(&here()?, "", None).map(Some).map_err(unshown),
    }
}

/// What would be done, and nothing was.
fn proposed(proposal: &Proposal, title: &str) -> Result<Reply, Error> {
    let mut text = title.to_owned();
    if let Some(operation) = &proposal.operation {
        text += describe(operation).shown();
    }
    text += refused(&proposal.refused).shown();
    text += "\nNothing was changed.\n";
    let mut reply = Reply::new(proposal, text)?;
    let refused = proposal.refused.first();
    reply.exit = refused.map_or(0, |refused| refused.error.code.exit_code());
    Ok(reply)
}

/// The reason can have what another program said, such as how long it waited.
fn refused(all: &[Refused]) -> Text {
    let mut text = Text::default();
    for Refused { what, error } in all {
        let _ = write!(text, "Not possible: {}\n  {}: ", quoted(what), error.code);
        text.append(&Text::passing(format!("{error}\n")));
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

pub fn name(task: &Task) -> String {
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
        (
            "Frees",
            freed(task.disk_bytes, task.at_least_freed_bytes, task.snapshots),
        ),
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
fn freed(disk_bytes: u64, at_least_bytes: Option<u64>, snapshots: Option<u64>) -> Text {
    let Some(bytes) = at_least_bytes else {
        return Text::passing("nobody can tell how much");
    };
    let mut text = format!("at least {}", size(bytes));
    let rest = disk_bytes.saturating_sub(bytes);
    if rest > 0 {
        let _ = write!(
            text,
            ". Files somewhere else can share the other {}",
            size(rest)
        );
    }
    match snapshots {
        Some(0) => {}
        Some(count) => {
            let _ = write!(
                text,
                ". Snapshots on this disk ({count}) may delay some or all of this saving"
            );
        }
        None => text += ". Snapshot count unknown. Snapshots may delay this saving",
    }
    Text::passing(text)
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
        (
            "Frees",
            freed(task.disk_bytes, task.at_least_freed_bytes, task.snapshots),
        ),
        ("Changed", Text::passing(since(now, task.last_change_ms))),
    ];
    let mut text = table(&lines);
    let _ = match &task.pull_request {
        None => Ok(()),
        Some(PullRequest::Merged {
            repository,
            number,
            into,
            commit,
        }) => writeln!(
            text,
            "    Git here does not find this work in the default branch. GitHub says that pull\n    \
             request #{number} in {}, with exactly this commit, was merged into {} as\n    {}.",
            quoted(repository),
            quoted(into),
            quoted(commit)
        ),
        Some(PullRequest::Closed { repository, number }) => writeln!(
            text,
            "    THIS WORK IS NOT MERGED. Its pull request #{number} in {} was closed without that.\n    \
             The branch {} there still has this commit.",
            quoted(repository),
            quoted(task.branch.as_deref().unwrap_or_default())
        ),
        Some(PullRequest::Integrated { integration, tip }) => writeln!(
            text,
            "    THIS COMMIT IS NOT MERGED ITSELF.\n    {integration}.\n    \
             The repository is {}, and the merge commit {}.\n    \
             GitHub still has this commit in refs/pull/{}/head, which is at {}.",
            quoted(&integration.repository),
            quoted(&integration.commit),
            integration.source,
            quoted(tip)
        ),
    };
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
    let mut text = Text::from(format!("    Backup: {}, saved ", task.backup));
    text.append(&Text::passing(since(now, task.saved_at_ms)));
    let _ = write!(
        text,
        "\n    From:   {}\n{}    Nothing is staged again.\n",
        quoted(&task.folder),
        moved(&task.moved)
    );
    text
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
            Outcome::NotDone if steps().any(|(task, step)| task.can_be_partial(step)) => {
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
    let mut reply = Reply::new(&report.clone().judged(), text)?;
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

pub fn told(state: StepState) -> &'static str {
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
    use std::collections::{BTreeMap, BTreeSet};

    use fleet::disk::Category;
    use fleet::model::worktree::{Integration, Revision};
    use fleet::model::{
        CheckoutId, ContainerTask, Course, Digest, OperationBody, SnapshotTask, ThinTask,
        UnsavedKind,
    };
    use serde::Serialize;
    use serde_json::Value;

    use super::*;

    const UUID: &str = "00000000-0000-4000-8000-00000000000A";
    const NAME: &str = "com.apple.TimeMachine.2026-01-05-143012.local";

    fn asked(run: u8, at: Millis, task: Task) -> Text {
        let run = RunId::from_random([run; 16]);
        describe(&Operation::new(run, OperationBody::new(at, vec![task])).unwrap())
    }

    fn question_of(task: Task) -> String {
        asked(1, 1, task).shown().to_owned()
    }

    fn yes(at: Millis, task: Task, left_out: &[Refused], computer: (&str, &str)) -> Yes {
        let operation = Operation {
            run: RunId::from_random([at as u8; 16]),
            digest: Digest::of(b""),
            body: OperationBody::new(at, vec![task]),
        };
        let text = question(&operation, left_out, computer).unwrap();
        text.yes("do this")
    }

    /// Each value in a document, with the place where it is.
    fn values(at: &str, value: &Value, all: &mut BTreeMap<String, String>) {
        let mut go_on = |name: &str, value| values(&format!("{at}/{name}"), value, all);
        match value {
            Value::Object(fields) => fields.iter().for_each(|(name, value)| go_on(name, value)),
            Value::Array(list) if !list.is_empty() => {
                let list = list.iter().enumerate();
                list.for_each(|(index, value)| go_on(&index.to_string(), value));
            }
            value => drop(all.insert(at.into(), value.to_string())),
        }
    }

    type Changes<'a, T> = &'a [fn(&mut T)];

    /// A yes holds after each of the changes that go by themselves, and after none of the
    /// others. Together they have to be about every field that there is.
    fn check<T: Clone + Serialize>(
        task: T,
        step: fn(T) -> Task,
        [others, passing]: [Changes<'_, T>; 2],
    ) {
        let yes = |task: &T| yes(1, step(task.clone()), &[], ("", ""));
        let fields = |task: &T| {
            let mut all = BTreeMap::new();
            values("", &serde_json::to_value(task).unwrap(), &mut all);
            all
        };
        let (first, before) = (yes(&task), fields(&task));
        let mut left: BTreeSet<_> = before.keys().collect();
        let others = others.iter().map(|change| (change, false));
        for (change, holds) in others.chain(passing.iter().map(|change| (change, true))) {
            let mut now = task.clone();
            change(&mut now);
            let after = fields(&now);
            let changed: Vec<_> = before
                .keys()
                .filter(|at| after.get(*at) != before.get(*at))
                .collect();
            assert!(!changed.is_empty());
            assert_eq!(yes(&now) == first, holds, "{changed:?}");
            changed.iter().for_each(|at| _ = left.remove(at));
        }
        assert!(left.is_empty(), "does a yes hold after these? {left:?}");
    }

    #[test]
    fn what_is_shared_held_or_unknown_is_told_apart() {
        let told = |at_least, snapshots| freed(4096, at_least, snapshots).shown().to_owned();
        assert_eq!(told(Some(4096), Some(0)), "at least 4.0 KiB");
        let shared = told(Some(0), Some(0));
        assert!(shared.contains("can share the other 4.0 KiB"), "{shared}");
        assert!(!shared.contains("napshot"), "{shared}");
        // A snapshot can hold something, and nobody knows that it does.
        let held = told(Some(4096), Some(12));
        assert!(
            held.contains("Snapshots on this disk (12) may delay"),
            "{held}"
        );
        assert!(
            !held.contains("share") && !held.contains("not before"),
            "{held}"
        );
        let unknown = told(Some(4096), None);
        assert!(
            unknown.starts_with("at least 4.0 KiB. Snapshot count unknown"),
            "{unknown}"
        );
        assert_eq!(told(None, Some(12)), "nobody can tell how much");
    }

    fn other() -> Digest {
        Digest::of(b"other")
    }

    fn merged(into: &str, commit: &str) -> Option<PullRequest> {
        Some(PullRequest::Merged {
            repository: "shop/web".into(),
            number: 7,
            into: into.into(),
            commit: commit.into(),
        })
    }

    fn closed(repository: &str, number: u64) -> Option<PullRequest> {
        Some(PullRequest::Closed {
            repository: repository.into(),
            number,
        })
    }

    fn integrated(aggregate: u64, tip: &str) -> Option<PullRequest> {
        Some(PullRequest::Integrated {
            integration: Box::new(Integration {
                repository: "shop/web".into(),
                source: 7,
                revision: Revision::Earlier,
                aggregate,
                into: "main".into(),
                commit: "c".into(),
            }),
            tip: tip.into(),
        })
    }

    fn folder() -> FolderTask {
        FolderTask {
            path: "/a/target".into(),
            asked: "/a/target".into(),
            category: Category::RustTarget,
            way_back: WayBack::Rebuild,
            volume: UUID.into(),
            device: 1,
            inode: 2,
            disk_bytes: 4096,
            at_least_freed_bytes: Some(4096),
            snapshots: Some(0),
            changed_at_ms: 5,
            files: 3,
            folders: 1,
            contents: Digest::of(b""),
        }
    }

    #[test]
    fn a_yes_to_deleting_is_for_exactly_the_files_that_were_there() {
        let others: Changes<'_, FolderTask> = &[
            |one| one.path = "/b/target".into(),
            |one| one.asked = "/b/target".into(),
            |one| one.category = Category::NodeModules,
            |one| one.way_back = WayBack::Download,
            |one| one.volume = "other".into(),
            |one| one.inode = 9,
            |one| one.changed_at_ms = 9,
            |one| one.files = 9,
            |one| one.folders = 9,
            // The same counts, and other files.
            |one| one.contents = other(),
        ];
        let passing: Changes<'_, FolderTask> = &[
            |one| one.device = 9,
            |one| one.disk_bytes = 9,
            |one| one.at_least_freed_bytes = None,
            |one| one.snapshots = Some(9),
        ];
        check(folder(), Task::CleanFolder, [others, passing]);

        let worktree = WorktreeTask {
            worktree: CheckoutId::of("/a/pay"),
            path: "/a/pay".into(),
            project_name: "shop".into(),
            branch: Some("pay".into()),
            head: "a".repeat(40),
            git_dir: "/shop/.git".into(),
            own_dir: "/shop/.git/worktrees/pay".into(),
            own_inode: 1,
            git_changed_at_ms: 2,
            volume: UUID.into(),
            device: 3,
            inode: 4,
            files: 5,
            folders: 6,
            disk_bytes: 7,
            at_least_freed_bytes: Some(7),
            snapshots: Some(0),
            last_change_ms: 8,
            contents: Digest::of(b""),
            has_other_users: true,
            pull_request: closed("shop/web", 7),
        };
        let others: Changes<'_, WorktreeTask> = &[
            |one| one.worktree = CheckoutId::of("/b/pay"),
            |one| one.path = "/b/pay".into(),
            |one| one.project_name = "other".into(),
            |one| one.branch = None,
            |one| one.head = "b".repeat(40),
            |one| one.git_dir = "/other/.git".into(),
            |one| one.own_dir = "/shop/.git/worktrees/other".into(),
            |one| one.own_inode = 9,
            |one| one.git_changed_at_ms = 9,
            |one| one.volume = "other".into(),
            |one| one.inode = 9,
            |one| one.files = 9,
            |one| one.folders = 9,
            |one| one.last_change_ms = 9,
            |one| one.contents = other(),
            |one| one.has_other_users = false,
            |one| one.pull_request = None,
            |one| one.pull_request = closed("shop/other", 7),
            |one| one.pull_request = closed("shop/web", 8),
            |one| one.pull_request = merged("main", "c"),
            |one| one.pull_request = merged("next", "c"),
            |one| one.pull_request = merged("main", "d"),
            |one| one.pull_request = integrated(30, "e"),
            |one| one.pull_request = integrated(31, "e"),
            |one| one.pull_request = integrated(30, "f"),
        ];
        let passing: Changes<'_, WorktreeTask> = &[
            |one| one.device = 9,
            |one| one.disk_bytes = 9,
            |one| one.at_least_freed_bytes = None,
            |one| one.snapshots = Some(9),
        ];
        check(worktree, Task::RemoveWorktree, [others, passing]);
    }

    #[test]
    fn a_yes_to_moving_work_is_for_exactly_that_work() {
        let mut moved = Moved::default();
        moved.add("a", UnsavedKind::New, Some(1));
        let save = SaveTask {
            worktree: CheckoutId::of("/a/pay"),
            path: "/a/pay".into(),
            git_dir: "/shop/.git".into(),
            branch: Some("pay".into()),
            head: Some("a".repeat(40)),
            moved: moved.clone(),
            staged: 0,
            contents: Digest::of(b""),
        };
        let others: Changes<'_, SaveTask> = &[
            |one| one.worktree = CheckoutId::of("/b/pay"),
            |one| one.path = "/b/pay".into(),
            |one| one.git_dir = "/other/.git".into(),
            |one| one.branch = None,
            // The text shows the first 12 only.
            |one| one.head = Some("a".repeat(39) + "b"),
            |one| one.moved.changed = 9,
            |one| one.moved.deleted = 9,
            |one| one.moved.new = 9,
            |one| one.moved.ignored = 9,
            |one| one.moved.disk_bytes = 9,
            |one| one.moved.first = vec!["b".into()],
            |one| one.staged = 1,
            |one| one.contents = other(),
        ];
        check(save, Task::SaveWorktree, [others, &[]]);

        let restore = RestoreTask {
            backup: RunId::from_random([1; 16]),
            saved_at_ms: 1,
            folder: "/shop/.git/fleet-backups/1".into(),
            path: "/a/pay".into(),
            moved,
            contents: Digest::of(b""),
        };
        let others: Changes<'_, RestoreTask> = &[
            |one| one.backup = RunId::from_random([2; 16]),
            |one| one.saved_at_ms = 0,
            |one| one.folder = "/other".into(),
            |one| one.path = "/b/pay".into(),
            |one| one.moved.changed = 9,
            |one| one.moved.deleted = 9,
            |one| one.moved.new = 9,
            |one| one.moved.ignored = 9,
            |one| one.moved.disk_bytes = 9,
            |one| one.moved.first.clear(),
            |one| one.contents = other(),
        ];
        check(restore, Task::RestoreWorktree, [others, &[]]);
    }

    fn data() -> VolumeAt {
        VolumeAt {
            uuid: "00000000-0000-4000-8000-000000000005".into(),
            mount_point: "/System/Volumes/Data".into(),
            device: "disk3s5".into(),
        }
    }

    #[test]
    fn a_yes_is_for_one_container_these_snapshots_and_these_versions() {
        let container = ContainerTask {
            endpoint: "unix:///run/docker.sock".into(),
            engine: "one".into(),
            id: "a".repeat(64),
            name: "web".into(),
            image: "example/web:1".into(),
            is_removed: true,
            restart: "no".into(),
            patience_s: 10,
        };
        let others: Changes<'_, ContainerTask> = &[
            |one| one.endpoint = "unix:///other.sock".into(),
            |one| one.engine = "other".into(),
            |one| one.id = "b".repeat(64),
            |one| one.name = "other".into(),
            |one| one.image = "example/web:2".into(),
            |one| one.is_removed = false,
            |one| one.restart = "on-failure".into(),
            |one| one.patience_s = 0,
        ];
        check(container, Task::StopContainer, [others, &[]]);

        let snapshot = SnapshotTask {
            volume: data(),
            uuid: UUID.into(),
            name: NAME.into(),
            moment: Some("2026-01-05 14:30:12".into()),
        };
        let others: Changes<'_, SnapshotTask> = &[
            |one| one.volume.uuid = UUID.into(),
            |one| one.volume.mount_point = "/other".into(),
            |one| one.volume.device = "disk9s5".into(),
            |one| one.uuid = "other".into(),
            |one| one.name = "other".into(),
            |one| one.moment = None,
        ];
        check(snapshot, Task::DeleteSnapshot, [others, &[]]);

        let named = NamedSnapshot {
            uuid: UUID.into(),
            name: NAME.into(),
        };
        let thin = ThinTask {
            volume: data(),
            bytes: 1,
            snapshots: vec![named.clone()],
        };
        let others: Changes<'_, ThinTask> = &[
            |one| one.volume.uuid = UUID.into(),
            |one| one.volume.mount_point = "/other".into(),
            |one| one.volume.device = "disk9s5".into(),
            |one| one.bytes = 2,
            |one| one.snapshots[0].uuid = "other".into(),
            |one| one.snapshots[0].name = "other".into(),
        ];
        check(thin.clone(), Task::ThinSnapshots, [others, &[]]);
        let mut more = thin.clone();
        more.snapshots.push(named);
        let of = |task| yes(1, Task::ThinSnapshots(task), &[], ("", ""));
        assert_ne!(of(thin), of(more));

        let update = UpdateTask {
            formula: "jq".parse().unwrap(),
            command: "jq".parse().unwrap(),
            changes: vec![FormulaChange {
                formula: "jq".parse().unwrap(),
                from: Some("1".parse().unwrap()),
                to: "2".parse().unwrap(),
            }],
            can_break: vec!["php".into()],
            stay: vec!["ruby".into()],
            listed_at_ms: 1,
        };
        let others: Changes<'_, UpdateTask> = &[
            |one| one.formula = "yq".parse().unwrap(),
            |one| one.command = "yq".parse().unwrap(),
            |one| one.changes[0].formula = "yq".parse().unwrap(),
            |one| one.changes[0].from = None,
            |one| one.changes[0].to = "3".parse().unwrap(),
            |one| one.can_break.clear(),
            |one| one.stay.clear(),
        ];
        check(
            update,
            Task::UpdateTool,
            [others, &[|one| one.listed_at_ms = 0]],
        );
    }

    #[test]
    fn a_yes_is_for_one_computer_and_for_what_is_left_out() {
        const DAY: Millis = 24 * 60 * 60 * 1000;
        let left_out = |what: &str, code, why: &str| {
            let error = Error::new(code, why);
            let what = what.to_owned();
            [Refused { what, error }]
        };
        let yes = |at, left_out: &[Refused], title: &str, id: &str| {
            yes(at, Task::CleanFolder(folder()), left_out, (title, id))
        };
        use ErrorCode::{NotPermitted, TimedOut};
        let laptop = "Target: laptop\n";
        let known = left_out("a", TimedOut, "after 75012 ms");
        let first = yes(DAY, &known, laptop, "1");
        for (other, holds) in [
            // Another plan, and "1 day ago" is "2 days ago" now.
            (yes(2 * DAY, &known, laptop, "1"), true),
            // The same reason in other words.
            (
                yes(DAY, &left_out("a", TimedOut, "after 75019 ms"), laptop, "1"),
                true,
            ),
            (
                yes(
                    DAY,
                    &left_out("a", NotPermitted, "after 75012 ms"),
                    laptop,
                    "1",
                ),
                false,
            ),
            (
                yes(DAY, &left_out("b", TimedOut, "after 75012 ms"), laptop, "1"),
                false,
            ),
            (yes(DAY, &[], laptop, "1"), false),
            (yes(DAY, &known, "Target: desk\n", "1"), false),
            (yes(DAY, &known, laptop, "2"), false),
        ] {
            assert_eq!(other == first, holds);
        }
    }

    /// The text for a person has an end somewhere. What is after that counts too.
    #[test]
    fn a_yes_is_for_a_whole_path_however_long_it_is() {
        let at = |end: &str| {
            let path = format!("/{}/{end}/target", "a".repeat(2000));
            let task = |path: &str| {
                Task::CleanFolder(FolderTask {
                    path: path.into(),
                    asked: path.into(),
                    ..folder()
                })
            };
            (question_of(task(&path)), yes(1, task(&path), &[], ("", "")))
        };
        let (one, other) = (at("a"), at("b"));
        assert_eq!(one.0, other.0);
        assert_ne!(one.1, other.1);
    }

    #[test]
    fn it_says_that_the_list_of_versions_is_old_only_if_it_is() {
        const DAY: Millis = 24 * 60 * 60 * 1000;
        let change = FormulaChange {
            formula: "jq".parse().unwrap(),
            from: None,
            to: "2".parse().unwrap(),
        };
        let update = Task::UpdateTool(UpdateTask {
            formula: "jq".parse().unwrap(),
            command: "jq".parse().unwrap(),
            changes: vec![change],
            can_break: vec![],
            stay: vec![],
            listed_at_ms: DAY,
        });
        let is_old = |at| {
            let text = asked(1, at, update.clone());
            text.shown().contains("brew update")
        };
        assert!(!is_old(DAY) && is_old(31 * DAY));
    }

    /// A person says yes to this text, and nothing brings a snapshot back.
    #[test]
    fn the_question_names_every_snapshot_that_can_go() {
        let volume = data();
        let (uuid, name) = (UUID.to_owned(), NAME.to_owned());
        let thin = Task::ThinSnapshots(ThinTask {
            volume: volume.clone(),
            bytes: 20_000_000_000,
            snapshots: vec![NamedSnapshot {
                uuid: uuid.clone(),
                name: name.clone(),
            }],
        });
        let text = question_of(thin.clone());
        let (_, last) = text.split_once("THIS CANNOT BE UNDONE").unwrap();
        assert!(last.contains(UUID) && last.contains(NAME), "{text}");
        for part in ["macOS itself chooses", "20000000000 bytes", "disk3s5"] {
            assert!(text.contains(part), "{text}");
        }
        assert!(!text.contains("tmutil said"));

        let text = question_of(Task::DeleteSnapshot(SnapshotTask {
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
        for said in [part, None] {
            assert!(text(said, None).contains("Outcome: not done, or only in part\n"));
        }
        let there = text(part, Some(&laptop));
        assert!(
            there.contains(&format!("{back} --target laptop\n")),
            "{there}"
        );
        assert!(there.contains("1 of 2 changes"), "{there}");
        // Nobody said that anything is in the backup, so Fleet does not advise to put it back.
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
                volume: data(),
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
