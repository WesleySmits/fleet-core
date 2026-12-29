//! Types and decisions. Nothing in here reads a file, a socket or a clock;
//! callers pass the time in.

mod averages;
mod backup;
mod desired;
mod devtool;
mod digest;
mod folder;
mod gaps;
mod grant;
mod history;
mod id;
mod instructions;
mod journal;
mod listing;
mod merge;
mod operation;
mod package;
mod pairing;
mod plan;
mod preference;
mod project;
mod recovery;
mod removal;
mod rollback;
mod run;
mod saving;
mod sent;
mod since;
mod snapshot;
mod source;
mod status;
mod task;
mod unsaved;
pub mod worktree;

pub use averages::{Averages, Series, Track};
pub use backup::{ABOUT, BackupRecord, Committed, Form, MAX_SAVED, Manifest, SavedEntry, clash};
pub use desired::{Desired, DesiredTarget, Platform, Route, Selection, Wanted};
pub(crate) use desired::{link_clashes, walk};
pub use devtool::{
    CommandName, DevTool, Formula, FormulaChange, FormulaVersion, MAX_TOOLS, ToolName, UpdateTask,
    check_tools,
};
pub use digest::Digest;
pub use folder::FolderTask;
pub use gaps::{Failed, Gaps, Sleep, Slept};
pub use grant::{
    Action, Grant, MAX_CLOCK_SKEW_MS, MAX_GRANT_MS, Request, Resource, ResourceKind, authorize,
};
pub use history::DayHistory;
pub use id::{
    Actor, ActorId, ActorKind, InstanceId, LinkName, OwnerId, PackageName, PairingId, ProductId,
    RunId, Target, TargetId, fitting,
};
pub use instructions::{Instructions, MAX_INSTRUCTIONS_BYTES};
pub(crate) use instructions::{join, reserved, split};
pub use journal::{
    ChangeState, Direction, Event, History, LeftAlone, MAX_RECORDS, Prepared, Record, StateChange,
    Step,
};
pub use listing::{Found, Listing, Root};
pub use merge::{Merge, MergeState};
pub use operation::{
    Approval, Change, ContainerTask, Course, MAX_STEPS, OPERATION_MS, Operation, OperationBody,
    OperationReport, Outcome, Proposal, Recovery, Refused, SNAPSHOT_MS, SentAnswer, SentOperation,
    StepRecord, StepState, Task, UPDATE_MS, Unsettled, Wish, is_id_of, judge,
};
pub use package::{MAX_PACKAGE_BYTES, Package, PackageFile, RelativePath, tree_digest};
pub(crate) use package::{SKILL_FILE, is_label, path_clashes};
pub use pairing::{
    Agreement, Code, Enrolment, Exchange, MAX_TRIES, Nonce, OFFER_MS, Offer, Paired, Pairing,
    Purpose, Seal, Secret, Session,
};
pub use plan::{
    Decision, Folder, Identity, IntactLink, Kept, LinkChange, Observed, ObservedLink, OwnerRecord,
    PLAN_MS, Place, Plan, PlanAction, PlanBody, Recorded, Refusal, Side, TakeOver, decide,
    decide_removal, kept_folder, kept_path, link_to, release_path,
};
pub use preference::{
    ByProject, Edit, MAX_PREFERENCES, Part, Preference, PreferenceChange, Preferences,
    ProjectState, find_checkout, find_project, standing,
};
pub(crate) use project::not_understood;
#[cfg(test)]
pub(crate) use project::tests::checkout as invented_checkout;
pub use project::{
    Attention, Checkout, CheckoutId, CheckoutState, GitOperation, Project, ProjectId, Upstream,
    attention, remote_name,
};
pub use recovery::{Cleanup, Held, Proof, settle, settle_kept};
pub use removal::WorktreeTask;
pub(crate) use rollback::recorded_in;
pub use rollback::{Maker, reverse};
pub use run::{Run, RunState};
pub use saving::{MAX_NAMED, Moved, RestoreTask, SaveTask};
pub use sent::Sent;
pub(crate) use since::Later;
pub use since::{ChangesSinceScan, SinceScan, SinceState};
pub use snapshot::{
    DATA, MAX_FREED, NamedSnapshot, Snapshot, SnapshotKind, SnapshotTask, ThinTask, VolumeAt,
    is_uuid, sort_snapshots,
};
pub use source::{Problem, Problems, Source, SourceState};
pub use status::{
    Attempt, BasisPoints, FRESH_MS, Failure, Measured, Observation, Reading, Ticks, Usage,
};
pub use task::{CheckoutTasks, Elsewhere, Tasks};
pub use unsaved::{Staged, Unsaved, UnsavedKind, can_be_link, is_inside};

/// Milliseconds since the Unix epoch, UTC. Field names end in `_ms`.
pub type Millis = u64;
