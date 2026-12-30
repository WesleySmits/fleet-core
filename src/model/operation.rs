//! Something that Fleet does to a computer other than installing a skill, such as
//! stopping a container. A run of a skill can be put back as a whole. The steps of
//! an operation each stand alone, and some can never be undone.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::worktree::{Proof, PullRequest};
use super::{
    CheckoutId, DevTool, Digest, FolderTask, MAX_CLOCK_SKEW_MS, Millis, RestoreTask, Route, RunId,
    SaveTask, SnapshotTask, Target, TargetId, ThinTask, UpdateTask, WorktreeTask,
};
use crate::contract::{self, Message, Version};
use crate::error::{Error, ErrorCode, quoted};

/// How long an operation can still begin after it was planned, and an approval
/// lasts.
pub const OPERATION_MS: Millis = 15 * 60_000;

/// More than anybody can judge at once.
pub const MAX_STEPS: usize = 200;

/// The most bytes of a plan, and the most characters of what a step says. With
/// these, what happened always fits in one document next to the plan.
const MAX_BODY: usize = 400_000;
const MAX_ERROR: usize = 300;

/// What somebody asks for. The computer itself finds out what that means there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Wish {
    StopContainers {
        /// Names or whole IDs.
        containers: Vec<String>,
    },
    DeleteSnapshots {
        /// Whole UUIDs.
        snapshots: Vec<String>,
    },
    /// macOS itself chooses which ones of Time Machine go.
    ThinSnapshots { bytes: u64 },
    CleanFolders {
        /// Whole paths.
        paths: Vec<String>,
    },
    RemoveWorktrees {
        worktrees: Vec<CheckoutId>,
        /// Only those that Git does not call merged, and of which GitHub proves this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proof: Option<Proof>,
    },
    /// Moves what no commit has to a backup.
    SaveWorktree { worktree: CheckoutId },
    /// Puts such a backup back.
    RestoreWorktree { backup: RunId },
    /// Lets Homebrew install what is missing and update what is outdated.
    UpdateTools {
        tools: Vec<DevTool>,
        /// Nobody named them. So one that something else manages is no mistake.
        is_all: bool,
    },
}

/// The kinds of changes that the owner of a computer can let another one ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Change {
    StopContainers,
    DeleteSnapshots,
    ThinSnapshots,
    CleanFolders,
    RemoveWorktrees,
    SaveWorktrees,
    RestoreWorktrees,
    UpdateTools,
}

impl Change {
    pub const ALL: [Self; 8] = [
        Self::StopContainers,
        Self::DeleteSnapshots,
        Self::ThinSnapshots,
        Self::CleanFolders,
        Self::RemoveWorktrees,
        Self::SaveWorktrees,
        Self::RestoreWorktrees,
        Self::UpdateTools,
    ];
}

impl Wish {
    pub fn change(&self) -> Change {
        match self {
            Self::StopContainers { .. } => Change::StopContainers,
            Self::DeleteSnapshots { .. } => Change::DeleteSnapshots,
            Self::ThinSnapshots { .. } => Change::ThinSnapshots,
            Self::CleanFolders { .. } => Change::CleanFolders,
            Self::RemoveWorktrees { .. } => Change::RemoveWorktrees,
            Self::SaveWorktree { .. } => Change::SaveWorktrees,
            Self::RestoreWorktree { .. } => Change::RestoreWorktrees,
            Self::UpdateTools { .. } => Change::UpdateTools,
        }
    }

    /// Whether the rest can go on if a part is refused. Only if none of it is what somebody
    /// chose to lose.
    pub fn can_be_partial(&self) -> bool {
        matches!(self, Self::UpdateTools { .. })
    }

    /// An error unless each thing that was asked for is planned or refused, and nothing
    /// else is. Another computer could forget one. Only a tool can also need nothing.
    pub fn check(&self, proposal: &Proposal) -> Result<(), Error> {
        let steps = proposal.operation.iter().flat_map(|o| &o.body.steps);
        let steps: Vec<_> = steps.collect();
        // A name that is refused can fit more than one of the others, so it counts for none.
        // Only snapshots go by a name that can be written in two ways.
        let is_same = |one: &str, other: &str| match self {
            Self::DeleteSnapshots { .. } => one.eq_ignore_ascii_case(other),
            _ => one == other,
        };
        let is_open = |what: &str| !proposal.refused.iter().any(|r| is_same(&r.what, what));
        let open = |all: &[String], wish: fn(Vec<String>) -> Self| {
            let all = all.iter().filter(|what| is_open(what));
            all.map(|what| wish(vec![what.clone()])).collect()
        };
        let asked: Vec<Self> = match self {
            Self::StopContainers { containers } => {
                open(containers, |containers| Self::StopContainers { containers })
            }
            Self::DeleteSnapshots { snapshots } => {
                open(snapshots, |snapshots| Self::DeleteSnapshots { snapshots })
            }
            Self::CleanFolders { paths } => open(paths, |paths| Self::CleanFolders { paths }),
            Self::RemoveWorktrees { worktrees, proof } => {
                let all = worktrees.iter().filter(|one| is_open(one.as_str()));
                let one = |one: &CheckoutId| Self::RemoveWorktrees {
                    worktrees: vec![one.clone()],
                    proof: *proof,
                };
                all.map(one).collect()
            }
            Self::UpdateTools { tools, is_all } => {
                let all = tools.iter().filter(|tool| is_open(tool.name.as_str()));
                let one = |tool: &DevTool| Self::UpdateTools {
                    tools: vec![tool.clone()],
                    is_all: *is_all,
                };
                all.map(one).collect()
            }
            Self::ThinSnapshots { .. }
            | Self::SaveWorktree { .. }
            | Self::RestoreWorktree { .. } => match proposal.refused.len() {
                0 => vec![self.clone()],
                1 => Vec::new(),
                _ => {
                    let message = "the computer there refuses more than it was asked";
                    return Err(Error::new(ErrorCode::InvalidMessage, message));
                }
            },
        };
        let count = |one: &Self| steps.iter().filter(|task| one.covers(task)).count();
        let is_asked = |task: &&Task| asked.iter().any(|one| one.covers(task));
        // Two things with the name of one that was asked for are one too many.
        let message = if !steps.iter().all(is_asked) || asked.iter().any(|one| count(one) > 1) {
            "the computer there plans something else than it was asked"
        } else if !self.can_be_partial() && asked.iter().any(|one| count(one) == 0) {
            "the computer there says nothing about a part of what it was asked"
        } else {
            return Ok(());
        };
        Err(Error::new(ErrorCode::InvalidMessage, message))
    }

    /// Whether this is something that was asked for, as far as another computer can
    /// tell.
    pub fn covers(&self, task: &Task) -> bool {
        match (self, task) {
            (Self::StopContainers { containers }, Task::StopContainer(task)) => containers
                .iter()
                .any(|what| *what == task.name || is_id_of(what, &task.id)),
            (Self::DeleteSnapshots { snapshots }, Task::DeleteSnapshot(task)) => snapshots
                .iter()
                .any(|what| what.eq_ignore_ascii_case(&task.uuid)),
            (Self::ThinSnapshots { bytes }, Task::ThinSnapshots(task)) => *bytes == task.bytes,
            (Self::CleanFolders { paths }, Task::CleanFolder(task)) => paths.contains(&task.asked),
            (Self::RemoveWorktrees { worktrees, proof }, Task::RemoveWorktree(task)) => {
                worktrees.contains(&task.worktree)
                    && *proof == task.pull_request.as_ref().map(PullRequest::proof)
            }
            (Self::SaveWorktree { worktree }, Task::SaveWorktree(task)) => {
                *worktree == task.worktree
            }
            (Self::RestoreWorktree { backup }, Task::RestoreWorktree(task)) => {
                *backup == task.backup
            }
            (Self::UpdateTools { tools, .. }, Task::UpdateTool(task)) => {
                tools.iter().any(|tool| tool.formula == task.formula)
            }
            _ => false,
        }
    }
}

/// The fewest characters that stand for a container by its ID. Fewer could be the name
/// of something else.
const MIN_CONTAINER_ID: usize = 12;

/// Whether this is enough of the ID to mean this container.
pub fn is_id_of(what: &str, id: &str) -> bool {
    what.len() >= MIN_CONTAINER_ID && id.starts_with(what)
}

/// How long a program gets to remove snapshots.
pub const SNAPSHOT_MS: Millis = 5 * 60_000;

/// How long Homebrew gets for one tool, with all that it needs. It only downloads and
/// unpacks: a plan that has to build something is refused.
pub const UPDATE_MS: Millis = 30 * 60_000;

/// What can be done about it afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Recovery {
    /// Fleet can put it back exactly.
    Reversible,
    /// Something else makes up for it, such as starting a container again.
    Compensable,
    /// It is gone. A person has to confirm this.
    Irreversible,
}

/// What one step does, with everything that tells it apart from something else.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Task {
    StopContainer(ContainerTask),
    DeleteSnapshot(SnapshotTask),
    ThinSnapshots(ThinTask),
    CleanFolder(FolderTask),
    RemoveWorktree(WorktreeTask),
    SaveWorktree(SaveTask),
    RestoreWorktree(RestoreTask),
    UpdateTool(UpdateTask),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerTask {
    /// Where Docker listens, and which Docker that was.
    pub endpoint: String,
    pub engine: String,
    /// The whole ID. A new container with the same name has another one.
    pub id: String,
    pub name: String,
    pub image: String,
    /// Docker removes it as soon as it stops, with everything in it.
    pub is_removed: bool,
    /// When Docker starts it again by itself, in the words of Docker.
    pub restart: String,
    /// How long it gets to stop by itself.
    pub patience_s: u32,
}

impl ContainerTask {
    /// Docker starts it again when Docker itself starts. With `unless-stopped` it
    /// stays as somebody left it.
    pub fn comes_back(&self) -> bool {
        self.restart == "always"
    }
}

impl Task {
    /// Refuses what this computer would never have planned. People see it, and are
    /// told to use a part of it in a command.
    fn check(&self) -> Result<(), Error> {
        match self {
            Self::StopContainer(step) => {
                let is_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
                match step.id.len() == 64 && step.id.bytes().all(is_hex) {
                    true => Ok(()),
                    false => Err(Error::new(
                        ErrorCode::InvalidValue,
                        format!("this is no ID of a container: {}", quoted(&step.id)),
                    )),
                }
            }
            Self::DeleteSnapshot(step) => step.check(),
            Self::ThinSnapshots(step) => step.check(),
            Self::CleanFolder(step) => step.check(),
            Self::RemoveWorktree(step) => step.check(),
            Self::SaveWorktree(step) => step.check(),
            Self::RestoreWorktree(step) => step.check(),
            Self::UpdateTool(step) => step.check(),
        }
    }

    pub fn change(&self) -> Change {
        match self {
            Self::StopContainer(_) => Change::StopContainers,
            Self::DeleteSnapshot(_) => Change::DeleteSnapshots,
            Self::ThinSnapshots(_) => Change::ThinSnapshots,
            Self::CleanFolder(_) => Change::CleanFolders,
            Self::RemoveWorktree(_) => Change::RemoveWorktrees,
            Self::SaveWorktree(_) => Change::SaveWorktrees,
            Self::RestoreWorktree(_) => Change::RestoreWorktrees,
            Self::UpdateTool(_) => Change::UpdateTools,
        }
    }

    pub fn recovery(&self) -> Recovery {
        match self {
            Self::StopContainer(step) if step.is_removed => Recovery::Irreversible,
            Self::StopContainer(_) => Recovery::Compensable,
            Self::DeleteSnapshot(_)
            | Self::ThinSnapshots(_)
            | Self::CleanFolder(_)
            | Self::RemoveWorktree(_)
            | Self::UpdateTool(_) => Recovery::Irreversible,
            Self::SaveWorktree(_) | Self::RestoreWorktree(_) => Recovery::Reversible,
        }
    }

    /// What it changes. An operation names it once: a second time is a mistake, and a
    /// snapshot on two volumes is one of which nobody can tell where it goes.
    fn about(&self) -> &str {
        match self {
            Self::StopContainer(step) => &step.id,
            Self::DeleteSnapshot(step) => &step.uuid,
            Self::ThinSnapshots(step) => &step.volume.uuid,
            Self::CleanFolder(step) => &step.path,
            Self::RemoveWorktree(step) => &step.path,
            Self::SaveWorktree(step) => &step.path,
            Self::RestoreWorktree(step) => &step.path,
            Self::UpdateTool(step) => step.formula.as_str(),
        }
    }

    /// Whether a step of it can say something although it is done, such as that the disk
    /// does not promise to keep it.
    pub fn can_remark(&self) -> bool {
        matches!(
            self,
            Self::SaveWorktree(_) | Self::RestoreWorktree(_) | Self::UpdateTool(_)
        )
    }

    /// Whether a step of it can have this about what is gone, and these words after it
    /// ended well. Only one that lets macOS choose has both, once tried.
    fn can_have(&self, step: &StepRecord) -> bool {
        use StepState::{Done, Failed, Unknown};
        if step.gone.is_empty() && step.said.is_none() {
            return true;
        }
        let named = |uuid: &String| match self {
            Self::ThinSnapshots(task) => task.snapshots.iter().any(|one| one.uuid == *uuid),
            _ => false,
        };
        let can_say = matches!(self, Self::ThinSnapshots(_)) || self.can_remark();
        let once: BTreeSet<_> = step.gone.iter().collect();
        // One character more, for the sign that something was left out.
        let is_short = |said: &String| said.chars().count() <= MAX_ERROR + 1;
        can_say
            && matches!(step.state, Done | Failed | Unknown)
            && once.len() == step.gone.len()
            && step.gone.iter().all(named)
            && step.said.as_ref().is_none_or(is_short)
    }

    /// Whether a part of the step can be done and the rest not. Also if nobody can tell yet
    /// what a step did that has more than one part.
    pub fn can_be_partial(&self, step: &StepRecord) -> bool {
        use StepState::{Already, Blocked, Done, Failed, Started, Unknown, Waiting};
        let has_failed = match step.state {
            // The tool itself arrived. If something else of the plan did not, or nobody could
            // look, Fleet says so. One from before 0.5.0 only says the first, and a report of
            // it has nothing that shows the second.
            Done if matches!(self, Self::UpdateTool(_)) => return step.said.is_some(),
            // If macOS chose, `Done` is that it ended well or that all are gone. Neither says
            // how much came free.
            Done => return false,
            Waiting | Already | Blocked => return false,
            Started | Unknown => false,
            Failed => true,
        };
        match self {
            // The container runs or not, and the snapshot is there or not.
            Self::StopContainer(_) | Self::DeleteSnapshot(_) => false,
            // Afterwards Fleet looked which ones are gone.
            Self::ThinSnapshots(_) => !has_failed || !step.gone.is_empty(),
            // These go file by file. An update can bring only what the tool needs, or
            // leave out what comes after it. A save tells what is in the backup, but an
            // older Fleet says nothing if it could not look at all of it.
            Self::CleanFolder(_)
            | Self::SaveWorktree(_)
            | Self::RemoveWorktree(_)
            | Self::RestoreWorktree(_)
            | Self::UpdateTool(_) => true,
        }
    }

    /// How long it can still go on after Fleet itself was stopped, because something
    /// else is doing it.
    pub fn goes_on_ms(&self) -> Millis {
        match self {
            // Docker finishes what it was asked to.
            Self::StopContainer(step) => (Millis::from(step.patience_s) + 30) * 1000,
            // The program goes on without Fleet, and macOS can go on without the program.
            // Twice the time that the program gets.
            Self::DeleteSnapshot(_) | Self::ThinSnapshots(_) => 2 * SNAPSHOT_MS,
            // Homebrew goes on without Fleet.
            Self::UpdateTool(_) => 2 * UPDATE_MS,
            // Fleet does this itself, so it stops with Fleet.
            Self::CleanFolder(_)
            | Self::RemoveWorktree(_)
            | Self::SaveWorktree(_)
            | Self::RestoreWorktree(_) => 0,
        }
    }

    /// Whether something can still be doing it after the attempt ended like this.
    pub fn goes_on_after(&self, tried: &Result<(), Error>) -> bool {
        match self {
            // Not even an error says that Docker did not get the question.
            Self::StopContainer(_) => true,
            // If these end by themselves, an error is a refusal. Only one that was cut off
            // says nothing, also if that was because it said too much.
            Self::DeleteSnapshot(_) | Self::ThinSnapshots(_) | Self::UpdateTool(_) => {
                tried.as_ref().is_err_and(|e| {
                    use ErrorCode::{Interrupted, MessageTooLarge, TimedOut};
                    matches!(e.code, TimedOut | Interrupted | MessageTooLarge)
                })
            }
            // Fleet did it itself, and it ended.
            Self::CleanFolder(_)
            | Self::RemoveWorktree(_)
            | Self::SaveWorktree(_)
            | Self::RestoreWorktree(_) => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationBody {
    pub made_at_ms: Millis,
    /// Of all steps together: that of the worst one.
    pub recovery: Recovery,
    pub steps: Vec<Task>,
}

impl OperationBody {
    pub fn new(made_at_ms: Millis, steps: Vec<Task>) -> Self {
        Self {
            made_at_ms,
            recovery: worst(&steps),
            steps,
        }
    }
}

fn worst(steps: &[Task]) -> Recovery {
    [Recovery::Irreversible, Recovery::Compensable]
        .into_iter()
        .find(|worst| steps.iter().any(|step| step.recovery() == *worst))
        .unwrap_or(Recovery::Reversible)
}

/// A plan that is kept on the computer that it is about. Only that computer makes
/// and carries it out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    pub run: RunId,
    /// Of the body.
    pub digest: Digest,
    pub body: OperationBody,
}

impl Message for OperationBody {
    const SCHEMA: &'static str = "fleet.operation-body";
    /// 1.1: `pull_request` in the task `remove-worktree`. 1.2: `integrated` in that.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl Message for Operation {
    const SCHEMA: &'static str = "fleet.operation";
    /// 1.1: `pull_request` in the task `remove-worktree`. 1.2: `integrated` in that.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl Operation {
    pub fn new(run: RunId, body: OperationBody) -> Result<Self, Error> {
        let is_small = contract::encode(&body)?.len() <= MAX_BODY;
        if !(1..=MAX_STEPS).contains(&body.steps.len()) || !is_small {
            let message = "this is too much at once; ask for a part of it";
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        body.steps.iter().try_for_each(Task::check)?;
        let once: BTreeSet<_> = body.steps.iter().map(Task::about).collect();
        if once.len() < body.steps.len() {
            let message = "this names the same thing more than once";
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        let digest = contract::digest(&body)?;
        Ok(Self { run, digest, body })
    }

    /// For one that was stored or came from another computer.
    pub fn check(&self) -> Result<(), Error> {
        let same = Self::new(self.run.clone(), self.body.clone());
        if same.is_ok_and(|same| same.digest == self.digest)
            && self.body.recovery == worst(&self.body.steps)
        {
            return Ok(());
        }
        let message = format!("the operation {} is not as Fleet made it", self.run);
        Err(Error::new(ErrorCode::DamagedPlan, message))
    }
}

/// Something that was asked for and cannot be done, or not safely.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Refused {
    /// As it was asked for. It can hold any character.
    pub what: String,
    pub error: Error,
}

/// The answer to a wish. Nothing was changed yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Proposal {
    /// `None` if there is nothing to do.
    pub operation: Option<Operation>,
    pub refused: Vec<Refused>,
}

impl Message for Proposal {
    const SCHEMA: &'static str = "fleet.proposal";
    /// 1.1: `pull_request` in the task `remove-worktree`. 1.2: `integrated` in that.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

/// Permission of the owner for exactly one operation. The operation is on the
/// computer that made it, so this is worth nothing on another one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub run: RunId,
    pub operation: Digest,
    /// A person saw what cannot be undone, and typed `yes`.
    pub is_confirmed: bool,
    /// On the clock of the computer that carries it out.
    pub given_at_ms: Millis,
}

impl Approval {
    /// For what can be undone or made good: that somebody asked for it is enough.
    pub fn new(operation: &Operation, now: Millis) -> Self {
        Self {
            run: operation.run.clone(),
            operation: operation.digest.clone(),
            is_confirmed: false,
            given_at_ms: now,
        }
    }

    /// Only after a person saw what cannot be undone, and typed `yes`.
    pub fn confirmed(operation: &Operation, now: Millis) -> Self {
        Self {
            is_confirmed: true,
            ..Self::new(operation, now)
        }
    }

    /// An error unless this allows the operation to begin now.
    pub fn allows(&self, operation: &Operation, now: Millis) -> Result<(), Error> {
        let deny = |code, message: &str| Err(Error::new(code, message));
        if self.run != operation.run || self.operation != operation.digest {
            return deny(
                ErrorCode::NotPermitted,
                "the approval is for another operation",
            );
        }
        if operation.body.recovery == Recovery::Irreversible && !self.is_confirmed {
            let message = "this cannot be undone, so a person has to confirm it";
            return deny(ErrorCode::ApprovalRequired, message);
        }
        for at in [operation.body.made_at_ms, self.given_at_ms] {
            if at > now.saturating_add(MAX_CLOCK_SKEW_MS) {
                let message = "it was planned or approved in the future; check the clocks";
                return deny(ErrorCode::NotPermitted, message);
            }
            if now.saturating_sub(at) >= OPERATION_MS {
                let message = "too much time has passed since it was planned or approved; ask \
                               for it again";
                return deny(ErrorCode::ExpiredPlan, message);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepState {
    /// Not begun. In an operation that has ended it never will.
    Waiting,
    /// Announced. If nothing follows, only the computer itself can tell whether it
    /// was done.
    Started,
    /// It was read back.
    Done,
    /// It was so already, and nothing was done.
    Already,
    /// It is not what was planned any more, so nothing was done.
    Blocked,
    /// It was tried, and is not or not completely done. Nothing goes on any more, as far
    /// as anybody can tell.
    Failed,
    /// It was tried, and nobody can tell yet whether it was done. Looking again later
    /// can help.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepRecord {
    pub state: StepState,
    /// Of this state. `None` while it waits.
    pub at_ms: Option<Millis>,
    /// Why it is blocked, failed or unknown.
    pub error: Option<Error>,
    /// The UUIDs of the snapshots in the plan that are not there any more. Only for a
    /// step that lets macOS choose, and only if there are any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<String>,
    /// What there is to say about a step that ended without an error. If macOS chose what
    /// to do, these are the words of its program, and nobody can tell more. After a save
    /// it is what Git still calls changed. After a save or a restore it is also what went
    /// wrong although the step is done. If a save failed or was stopped, it is how much of
    /// it is in the backup, and `None` if that is nothing, or if a Fleet from before 0.5.0
    /// could not look at all of it. After an update of a tool it is what is not as it was
    /// planned or what nobody could see, and after one that failed what was changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said: Option<String>,
}

impl StepRecord {
    fn waiting() -> Self {
        Self {
            state: StepState::Waiting,
            at_ms: None,
            error: None,
            gone: Vec::new(),
            said: None,
        }
    }

    pub fn new(state: StepState, at_ms: Millis, error: Option<Error>) -> Self {
        let error = error.map(|e| Error::new(e.code, short(e.to_string())));
        Self {
            state,
            at_ms: Some(at_ms),
            error,
            gone: Vec::new(),
            said: None,
        }
    }

    pub fn with_said(mut self, said: Option<String>) -> Self {
        self.said = said.map(short);
        self
    }

    pub fn with_gone(mut self, gone: Vec<String>) -> Self {
        self.gone = gone;
        self
    }
}

fn short(text: String) -> String {
    match text.char_indices().nth(MAX_ERROR) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unsettled {
    /// `None` if even that cannot be read.
    pub run: Option<RunId>,
    pub error: Error,
}

/// What happened to an operation. It is written before and after each step.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Course {
    pub run: RunId,
    pub operation: Digest,
    /// What allowed it. `None` if it was taken back before it began.
    pub approval: Option<Approval>,
    /// One before this that was stopped halfway, and of which nobody can tell how it
    /// ended.
    pub unsettled: Option<Unsettled>,
    pub started_at_ms: Millis,
    pub ended_at_ms: Option<Millis>,
    /// In the order of the operation.
    pub steps: Vec<StepRecord>,
}

impl Message for Course {
    const SCHEMA: &'static str = "fleet.operation-course";
}

impl Course {
    pub fn new(operation: &Operation, approval: &Approval, now: Millis) -> Self {
        Self {
            run: operation.run.clone(),
            operation: operation.digest.clone(),
            approval: Some(approval.clone()),
            unsettled: None,
            started_at_ms: now,
            ended_at_ms: None,
            steps: vec![StepRecord::waiting(); operation.body.steps.len()],
        }
    }

    /// One that will never begin, also if an approval is still on its way.
    pub fn withdrawn(operation: &Operation, now: Millis) -> Self {
        let message = "this was taken back before anybody carried it out";
        let error = Error::new(ErrorCode::Withdrawn, message);
        let step = StepRecord::new(StepState::Blocked, now, Some(error));
        Self {
            run: operation.run.clone(),
            operation: operation.digest.clone(),
            approval: None,
            unsettled: None,
            started_at_ms: now,
            ended_at_ms: Some(now),
            steps: vec![step; operation.body.steps.len()],
        }
    }

    pub fn check(&self, operation: &Operation) -> Result<(), Error> {
        let fits = self.run == operation.run
            && self.operation == operation.digest
            && self.steps.len() == operation.body.steps.len()
            && (operation.body.steps.iter().zip(&self.steps))
                .all(|(task, step)| task.can_have(step))
            && !(self.ended_at_ms.is_some()
                && self.steps.iter().any(|s| s.state == StepState::Started));
        if fits {
            return Ok(());
        }
        let message = format!(
            "the journal of the operation {} contradicts itself",
            self.run
        );
        Err(Error::new(ErrorCode::DamagedJournal, message))
    }
}

/// What became of a step, from what the attempt said and what is there now.
/// `tried` is `None` if the process died during the attempt. `goes_on` tells whether
/// something else can still be doing it.
pub fn judge(
    tried: Option<Result<(), Error>>,
    is_done: Result<bool, Error>,
    goes_on: bool,
) -> (StepState, Option<Error>) {
    let failed = |e| (StepState::Failed, Some(e));
    match (is_done, tried) {
        // What is there counts, and not what the attempt said about it.
        (Ok(true), _) => (StepState::Done, None),
        // Not even an error says that what was asked for did not arrive.
        (Ok(false), Some(Err(e))) if goes_on => (StepState::Unknown, Some(e)),
        (Ok(false), Some(Err(e))) => failed(e),
        (Ok(false), Some(Ok(()))) => {
            let message = "it went without an error, but it is not done";
            failed(Error::new(ErrorCode::Internal, message))
        }
        (Ok(false), None) if goes_on => {
            let message =
                "Fleet was stopped while it did this. It is not done, and can still go on";
            let error = Error::new(ErrorCode::Interrupted, message);
            (StepState::Unknown, Some(error))
        }
        (Ok(false), None) => {
            let message = "Fleet was stopped while it did this. It is not done, or only in part; \
                           the same command does the rest";
            failed(Error::new(ErrorCode::Interrupted, message))
        }
        (Err(e), Some(Err(first))) if first != e => {
            let message = format!("{first}; and what is there now cannot be read: {e}");
            (StepState::Unknown, Some(Error::new(e.code, message)))
        }
        (Err(e), _) => (StepState::Unknown, Some(e)),
    }
}

/// An operation in one word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    NotStarted,
    /// It is going on, or it was stopped halfway.
    Unfinished,
    /// Everything is as it was planned.
    Done,
    /// Some of it is.
    Partly,
    /// No step is. One that failed can still have done a part of what it had to.
    NotDone,
    /// Nobody can tell what one of the steps did.
    Unknown,
}

/// Everything there is to know about an operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperationReport {
    pub outcome: Outcome,
    pub operation: Operation,
    /// `None` if it was never started.
    pub course: Option<Course>,
    /// See [`Self::judged`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_be_partial: Option<Vec<bool>>,
}

impl Message for OperationReport {
    const SCHEMA: &'static str = "fleet.operation-report";
    /// 1.1: `can_be_partial`. 1.2: `pull_request` in the task `remove-worktree`. 1.3:
    /// `integrated` in that.
    const VERSION: Version = Version { major: 1, minor: 3 };
}

impl OperationReport {
    pub fn new(operation: Operation, course: Option<Course>) -> Result<Self, Error> {
        if let Some(course) = &course {
            course.check(&operation)?;
        }
        Ok(Self {
            outcome: outcome(course.as_ref()),
            operation,
            course,
            can_be_partial: None,
        })
    }

    /// With, for each step of the course, whether a part of it can be done and the rest
    /// not. Only for what is printed: an older Fleet on another computer would refuse a
    /// report that has it, and can work it out itself.
    pub fn judged(mut self) -> Self {
        let tasks = &self.operation.body.steps;
        self.can_be_partial = self.course.as_ref().map(|course| {
            let steps = tasks.iter().zip(&course.steps);
            steps
                .map(|(task, step)| task.can_be_partial(step))
                .collect()
        });
        self
    }

    /// For one that came from another computer.
    pub fn check(&self, operation: &Operation) -> Result<(), Error> {
        let known = Self::new(self.operation.clone(), self.course.clone())?;
        // Nobody sends the judgement now, but one that is right does no harm.
        let is_same = known == *self || known.judged() == *self;
        if self.operation == *operation && is_same {
            return Ok(());
        }
        let message = "the computer there tells about another operation, or contradicts itself";
        Err(Error::new(ErrorCode::InvalidMessage, message))
    }

    /// The first thing that went wrong.
    pub fn error(&self) -> Option<&Error> {
        let mut steps = self.course.iter().flat_map(|course| &course.steps);
        steps.find_map(|step| step.error.as_ref())
    }
}

fn outcome(course: Option<&Course>) -> Outcome {
    let Some(course) = course else {
        return Outcome::NotStarted;
    };
    let count = |states: &[StepState]| {
        let steps = course.steps.iter();
        steps.filter(|step| states.contains(&step.state)).count()
    };
    let done = count(&[StepState::Done, StepState::Already]);
    // One that failed can have lost something for good before that.
    let has_lost = course.steps.iter().any(|step| !step.gone.is_empty());
    match course.ended_at_ms {
        None => Outcome::Unfinished,
        Some(_) if count(&[StepState::Unknown]) > 0 => Outcome::Unknown,
        Some(_) if done == course.steps.len() => Outcome::Done,
        Some(_) if done > 0 || has_lost => Outcome::Partly,
        Some(_) => Outcome::NotDone,
    }
}

/// An operation on another computer, and the way to it. Stored before it can be
/// carried out there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SentOperation {
    pub route: Route,
    pub target: Target,
    pub operation: Operation,
}

impl Message for SentOperation {
    const SCHEMA: &'static str = "fleet.sent-operation";
    /// 1.1: `pull_request` in the task `remove-worktree`. 1.2: `integrated` in that.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

/// What this computer heard about such an operation. Stored before it, without an outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SentAnswer {
    pub run: RunId,
    pub target: TargetId,
    /// By the clock of this computer. `None` if a Fleet sent it that did not write this down.
    pub sent_at_ms: Option<Millis>,
    /// `None` as long as nobody here knows.
    pub outcome: Option<Outcome>,
}

impl Message for SentAnswer {
    const SCHEMA: &'static str = "fleet.sent-answer";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DATA, Moved, NamedSnapshot, VolumeAt};

    fn container(is_removed: bool) -> Task {
        Task::StopContainer(ContainerTask {
            endpoint: "unix:///run/docker.sock".into(),
            engine: "engine".into(),
            id: "a".repeat(64),
            name: "example-web".into(),
            image: "example/web:1".into(),
            is_removed,
            restart: "no".into(),
            patience_s: 10,
        })
    }

    /// That many of them, each another one.
    fn containers(count: usize) -> Vec<Task> {
        let all = (0..count).map(|number| {
            let mut one = container(false);
            let Task::StopContainer(step) = &mut one else {
                panic!()
            };
            step.id = format!("{number:064x}");
            one
        });
        all.collect()
    }

    fn operation(steps: Vec<Task>) -> Operation {
        let body = OperationBody::new(1_000_000, steps);
        Operation::new(RunId::from_random([1; 16]), body).unwrap()
    }

    #[test]
    fn an_operation_is_as_final_as_its_worst_step() {
        let [stop, mut lose] = [false, true].map(container);
        let Task::StopContainer(step) = &mut lose else {
            panic!()
        };
        step.id = "b".repeat(64);
        assert_eq!(
            operation(vec![stop.clone()]).body.recovery,
            Recovery::Compensable
        );
        let worst = operation(vec![stop, lose]);
        assert_eq!(worst.body.recovery, Recovery::Irreversible);
    }

    #[test]
    fn a_step_can_be_partial_if_it_has_parts_and_did_not_end_well() {
        use StepState::{Already, Blocked, Done, Failed, Started, Unknown, Waiting};
        let path = String::from("/home/example/shop");
        let save = Task::SaveWorktree(SaveTask {
            worktree: CheckoutId::of(&path),
            path: path.clone(),
            git_dir: path,
            branch: None,
            head: None,
            moved: Moved::default(),
            staged: 0,
            contents: Digest::of(b""),
        });
        let thin = Task::ThinSnapshots(ThinTask {
            volume: VolumeAt {
                mount_point: DATA.into(),
                device: "disk3s5".into(),
                uuid: "00000000-0000-4000-8000-00000000000B".into(),
            },
            bytes: 1,
            snapshots: Vec::new(),
        });
        let restore = Task::RestoreWorktree(RestoreTask {
            backup: RunId::from_random([1; 16]),
            saved_at_ms: 1,
            folder: "/home/example/backup".into(),
            path: "/home/example/shop".into(),
            moved: Moved::default(),
            contents: Digest::of(b""),
        });
        let update = Task::UpdateTool(UpdateTask {
            formula: "jq".parse().unwrap(),
            changes: Vec::new(),
            command: "jq".parse().unwrap(),
            stay: Vec::new(),
            can_break: Vec::new(),
            listed_at_ms: 1,
        });
        let whole = container(false);
        let step = |state| StepRecord::new(state, 1, None);
        for task in [&save, &thin, &restore, &update, &whole] {
            for state in [Waiting, Done, Already, Blocked] {
                assert!(!task.can_be_partial(&step(state)), "{state:?}");
            }
        }
        for state in [Started, Failed, Unknown] {
            assert!(!whole.can_be_partial(&step(state)), "{state:?}");
            // Of these nobody says for certain that there is no part.
            assert!(restore.can_be_partial(&step(state)), "{state:?}");
            assert!(update.can_be_partial(&step(state)), "{state:?}");
            assert!(save.can_be_partial(&step(state)), "{state:?}");
        }
        let remark = step(Done).with_said(Some("Planned and not changed: zed".into()));
        assert!(update.can_be_partial(&remark) && !save.can_be_partial(&remark));
        assert!(thin.can_be_partial(&step(Failed).with_gone(vec!["a".into()])));
        // Fleet looked, and there is no part.
        assert!(!thin.can_be_partial(&step(Failed)));
        assert!(thin.can_be_partial(&step(Started)));
        assert!(thin.can_be_partial(&step(Unknown)));
    }

    /// A computer with an older Fleet refuses a field that it does not know.
    #[test]
    fn only_a_printed_report_says_what_can_be_partial() {
        let operation = operation(vec![container(false)]);
        let approval = Approval::confirmed(&operation, 1_000_000);
        let course = Course::new(&operation, &approval, 1_000_000);
        let sent = OperationReport::new(operation.clone(), Some(course)).unwrap();
        let bytes = contract::encode(&sent).unwrap();
        assert!(!String::from_utf8(bytes).unwrap().contains("can_be_partial"));
        let printed = sent.clone().judged();
        assert_eq!(printed.can_be_partial, Some(vec![false]));
        let read: OperationReport = contract::decode(&contract::encode(&printed).unwrap()).unwrap();
        assert_eq!(read, printed);
        assert!(sent.check(&operation).is_ok() && printed.check(&operation).is_ok());
        let wrong = OperationReport {
            can_be_partial: Some(vec![true]),
            ..sent
        };
        assert!(wrong.check(&operation).is_err());
        let never = OperationReport::new(operation, None).unwrap().judged();
        assert_eq!(never.can_be_partial, None);
    }

    #[test]
    fn another_computer_cannot_plan_something_else_than_was_asked() {
        let covers = |containers: &[&str]| {
            let containers = containers.iter().map(|what| what.to_string()).collect();
            Wish::StopContainers { containers }.covers(&container(false))
        };
        assert!(covers(&["db", "example-web"]) && covers(&[&"a".repeat(12)]));
        for other in [&["db"][..], &["example"], &["b"], &[""], &[]] {
            assert!(!covers(other), "{other:?}");
        }
    }

    #[test]
    fn another_computer_cannot_plan_two_things_for_one_name() {
        let [one, mut two] = [false, false].map(container);
        let Task::StopContainer(step) = &mut two else {
            panic!()
        };
        step.id = "b".repeat(64);
        let check = |names: &[&str], refused: &[&str], steps| {
            let containers = names.iter().map(|name| name.to_string()).collect();
            let refused = refused.iter().map(|name| Refused {
                what: name.to_string(),
                error: Error::new(ErrorCode::InvalidValue, "example"),
            });
            let proposal = Proposal {
                operation: Some(operation(steps)),
                refused: refused.collect(),
            };
            let checked = Wish::StopContainers { containers }.check(&proposal);
            checked.map_err(|e| e.to_string())
        };
        let (web, id) = ("example-web", "a".repeat(12));
        let more = Err("the computer there plans something else than it was asked".to_owned());
        let less = "the computer there says nothing about a part of what it was asked";
        assert_eq!(
            check(&[web, "db"], &[], vec![one.clone()]),
            Err(less.into())
        );
        assert_eq!(check(&[web, "db"], &["db"], vec![one.clone()]), Ok(()));
        assert_eq!(check(&[web], &[web], vec![one.clone()]), more);
        // The short ID fits both, so that one is refused and the others are not.
        let mut near = two.clone();
        let Task::StopContainer(step) = &mut near else {
            panic!()
        };
        step.id = format!("{id}{}", "b".repeat(52));
        step.name = "db".into();
        let proposed = check(&[web, "db", &id], &[&id], vec![one.clone(), near]);
        assert_eq!(proposed, Ok(()));
        for names in [&[web][..], &[web, web], &[web, &id]] {
            assert_eq!(check(names, &[], vec![one.clone()]), Ok(()));
        }
        let both = vec![one, two];
        for (names, refused) in [
            (&[web][..], &[][..]),
            (&[web, web], &[]),
            (&[web, "db"], &["db"]),
        ] {
            assert_eq!(check(names, refused, both.clone()), more, "{names:?}");
        }
    }

    fn uuid(number: u8) -> String {
        format!("00000000-0000-4000-8000-00000000000{number}")
    }

    #[test]
    fn another_computer_refuses_a_part_only_once_and_by_any_spelling_of_a_uuid() {
        let check = |wish: &Wish, refused: &[&str], steps: Vec<Task>| {
            let refused = refused.iter().map(|name| Refused {
                what: name.to_string(),
                error: Error::new(ErrorCode::InvalidValue, "example"),
            });
            let proposal = Proposal {
                operation: (!steps.is_empty()).then(|| operation(steps)),
                refused: refused.collect(),
            };
            wish.check(&proposal).is_ok()
        };
        let room = Wish::ThinSnapshots { bytes: 1 };
        let step = || vec![thin(DATA, &[1])];
        assert!(check(&room, &[], step()) && check(&room, &["1 bytes"], vec![]));
        for (refused, steps) in [
            (&[][..], vec![]),
            (&["1 bytes"], step()),
            (&["1 bytes", "1 bytes"], vec![]),
        ] {
            assert!(!check(&room, refused, steps), "{refused:?}");
        }

        let (upper, lower) = ("0000000A-0000-4000-8000-000000000001", uuid(2));
        let snapshots = vec![upper.to_owned(), lower.clone()];
        let both = Wish::DeleteSnapshots { snapshots };
        let task = |uuid: &str| {
            Task::DeleteSnapshot(SnapshotTask {
                volume: volume(5, DATA),
                uuid: uuid.to_owned(),
                name: NAME.into(),
                moment: None,
            })
        };
        assert!(check(&both, &[], vec![task(upper), task(&lower)]));
        let refused = upper.to_ascii_lowercase();
        assert!(check(&both, &[&refused], vec![task(&lower)]));
        assert!(!check(&both, &[&refused], vec![task(upper), task(&lower)]));
    }

    fn volume(number: u8, mount_point: &str) -> VolumeAt {
        VolumeAt {
            uuid: uuid(number),
            mount_point: mount_point.into(),
            device: format!("disk3s{number}"),
        }
    }

    const NAME: &str = "com.apple.TimeMachine.2026-01-05-143012.local";

    fn thin(mount_point: &str, snapshots: &[u8]) -> Task {
        let snapshots = snapshots.iter().map(|number| NamedSnapshot {
            uuid: uuid(*number),
            name: NAME.into(),
        });
        Task::ThinSnapshots(ThinTask {
            volume: volume(5, mount_point),
            bytes: 1,
            snapshots: snapshots.collect(),
        })
    }

    #[test]
    fn a_plan_names_everything_once_and_only_makes_room_where_fleet_looks() {
        let code = |steps| {
            let body = OperationBody::new(1, steps);
            let made = Operation::new(RunId::from_random([1; 16]), body);
            made.map(drop).map_err(|e| e.code)
        };
        let delete = |at: u8, number| {
            Task::DeleteSnapshot(SnapshotTask {
                volume: volume(at, "/Volumes/Example"),
                uuid: uuid(number),
                name: NAME.into(),
                moment: None,
            })
        };
        for good in [
            vec![thin(DATA, &[1, 2])],
            vec![thin("/", &[1])],
            vec![delete(5, 1), delete(5, 2), delete(7, 3)],
        ] {
            assert_eq!(code(good), Ok(()));
        }
        for bad in [
            vec![thin("/Volumes/Example", &[1])],
            vec![thin(DATA, &[1, 1])],
            vec![thin(DATA, &[1]), thin(DATA, &[1])],
            vec![delete(5, 1), delete(5, 1)],
            // On two volumes.
            vec![delete(5, 1), delete(7, 1)],
            vec![container(false), container(false)],
        ] {
            assert_eq!(code(bad), Err(ErrorCode::InvalidValue));
        }
    }

    #[test]
    fn only_what_was_planned_can_be_gone_and_only_such_a_step_says_something() {
        let checked = |task: Task, step: StepRecord| {
            let operation = operation(vec![task]);
            let mut course = Course::new(&operation, &Approval::confirmed(&operation, 1), 1);
            course.steps = vec![step];
            course.check(&operation).map_err(|e| e.code)
        };
        let code = |task, gone: &[u8]| {
            let gone = gone.iter().map(|number| uuid(*number)).collect();
            let step = StepRecord::new(StepState::Done, 1, None);
            checked(task, step.with_gone(gone))
        };
        assert_eq!(code(thin(DATA, &[1, 2]), &[2, 1]), Ok(()));
        let says = |state, text: String| StepRecord::new(state, 1, None).with_said(Some(text));
        let long = says(StepState::Done, "x".repeat(700_000));
        assert_eq!(checked(thin(DATA, &[1]), long.clone()), Ok(()));
        let longer = StepRecord {
            said: Some("x".repeat(MAX_ERROR + 2)),
            ..long.clone()
        };
        for (task, step) in [
            (thin(DATA, &[1]), longer),
            (thin(DATA, &[1]), says(StepState::Blocked, "a".into())),
            (container(false), long),
        ] {
            assert_eq!(checked(task, step), Err(ErrorCode::DamagedJournal));
        }
        for (task, gone) in [
            (thin(DATA, &[1, 2]), &[3][..]),
            (thin(DATA, &[1, 2]), &[1, 1]),
            (container(false), &[1]),
        ] {
            assert_eq!(code(task, gone), Err(ErrorCode::DamagedJournal));
        }
    }

    #[test]
    fn an_operation_that_was_changed_or_is_empty_is_refused() {
        let good = operation(vec![container(false)]);
        let mut changed = good.clone();
        changed.body.steps = vec![container(true)];
        assert_eq!(changed.check().unwrap_err().code, ErrorCode::DamagedPlan);
        // Not even if the digest is right.
        let mut lying = operation(vec![container(true)]);
        lying.body.recovery = Recovery::Reversible;
        lying.digest = contract::digest(&lying.body).unwrap();
        assert_eq!(lying.check().unwrap_err().code, ErrorCode::DamagedPlan);
        let mut long = container(false);
        let Task::StopContainer(step) = &mut long else {
            panic!()
        };
        step.name = "x".repeat(MAX_BODY);
        for steps in [vec![], containers(MAX_STEPS + 1), vec![long]] {
            let body = OperationBody::new(1, steps);
            let error = Operation::new(good.run.clone(), body).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidValue);
        }
    }

    #[test]
    fn whatever_happens_to_the_largest_plan_can_be_written_down() {
        let mut steps = containers(MAX_STEPS);
        for step in &mut steps {
            let Task::StopContainer(task) = step else {
                panic!()
            };
            task.name = "\u{1}".repeat(270);
        }
        let plan = operation(steps);
        assert!(contract::encode(&plan.body).unwrap().len() > MAX_BODY * 9 / 10);
        let mut course = Course::new(&plan, &Approval::new(&plan, 1), 1);
        let error = Error::new(ErrorCode::OutdatedPlan, "\u{10ffff}".repeat(1000));
        let last = StepRecord::new(StepState::Failed, Millis::MAX, Some(error));
        course.steps = vec![last; MAX_STEPS];
        let report = OperationReport::new(plan, Some(course)).unwrap();
        contract::encode(&report.judged()).unwrap();
    }

    #[test]
    fn only_a_fresh_approval_of_exactly_this_allows_it() {
        let made = 1_000_000;
        let (stop, lose) = (
            operation(vec![container(false)]),
            operation(vec![container(true)]),
        );
        let given = Approval::new(&stop, made + 10);
        let code = |approval: &Approval, operation, now| {
            let result = approval.allows(operation, now);
            result.err().map(|e| e.code)
        };
        assert_eq!(code(&given, &stop, made + 20), None);
        assert_eq!(code(&given, &stop, made + OPERATION_MS - 1), None);
        let late = Some(ErrorCode::ExpiredPlan);
        assert_eq!(code(&given, &stop, made + OPERATION_MS), late);
        assert_eq!(
            code(&given, &lose, made + 20),
            Some(ErrorCode::NotPermitted)
        );
        let mut other = given.clone();
        other.run = RunId::from_random([2; 16]);
        assert_eq!(
            code(&other, &stop, made + 20),
            Some(ErrorCode::NotPermitted)
        );
        let early = made - MAX_CLOCK_SKEW_MS - 1;
        assert_eq!(code(&given, &stop, early), Some(ErrorCode::NotPermitted));

        let asked = Approval::new(&lose, made);
        assert_eq!(code(&asked, &lose, made), Some(ErrorCode::ApprovalRequired));
        let typed = Approval::confirmed(&lose, made);
        assert_eq!(code(&typed, &lose, made), None);
    }

    #[test]
    fn what_is_there_decides_what_became_of_a_step() {
        let error = |text: &str| Error::new(ErrorCode::Internal, text);
        let state = |tried, found, goes_on| judge(tried, found, goes_on).0;
        for goes_on in [false, true] {
            assert_eq!(
                state(Some(Err(error("no"))), Ok(true), goes_on),
                StepState::Done
            );
            assert_eq!(state(None, Ok(true), goes_on), StepState::Done);
            assert_eq!(state(Some(Ok(())), Ok(false), goes_on), StepState::Failed);
        }
        // Nobody can say yet that something else will not finish it.
        for tried in [None, Some(Err(error("no")))] {
            assert_eq!(
                state(tried.clone(), Err(error("?")), false),
                StepState::Unknown
            );
            assert_eq!(state(tried.clone(), Ok(false), true), StepState::Unknown);
            assert_eq!(state(tried, Ok(false), false), StepState::Failed);
        }
        let (_, why) = judge(Some(Err(error("no"))), Err(error("?")), false);
        assert_eq!(
            why.unwrap().to_string(),
            "no; and what is there now cannot be read: ?"
        );
    }

    #[test]
    fn an_operation_is_only_done_if_every_step_is() {
        use StepState::*;
        let stop = operation(containers(2));
        let outcome = |states: [StepState; 2], ended| {
            let mut course = Course::new(&stop, &Approval::new(&stop, 1), 1);
            course.steps = states.map(|s| StepRecord::new(s, 2, None)).to_vec();
            course.ended_at_ms = ended;
            OperationReport::new(stop.clone(), Some(course)).map(|r| r.outcome)
        };
        for (states, expected) in [
            ([Done, Already], Outcome::Done),
            ([Done, Blocked], Outcome::Partly),
            ([Failed, Waiting], Outcome::NotDone),
            ([Done, Unknown], Outcome::Unknown),
        ] {
            assert_eq!(outcome(states, Some(3)).unwrap(), expected);
            assert_eq!(outcome(states, None).unwrap(), Outcome::Unfinished);
        }
        let error = outcome([Started, Done], Some(3)).unwrap_err();
        assert_eq!(error.code, ErrorCode::DamagedJournal);
        let report = OperationReport::new(stop.clone(), None).unwrap();
        assert_eq!(report.outcome, Outcome::NotStarted);
        report.check(&stop).unwrap();
        assert!(report.check(&operation(vec![container(true)])).is_err());
    }
}
