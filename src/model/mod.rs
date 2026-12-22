//! Types and decisions. Nothing in here reads a file, a socket or a clock;
//! callers pass the time in.

mod digest;
mod grant;
mod id;
mod run;

pub use digest::Digest;
pub use grant::{
    Action, Grant, MAX_CLOCK_SKEW_MS, MAX_GRANT_MS, Request, Resource, ResourceKind, authorize,
};
pub use id::{
    Actor, ActorId, ActorKind, InstanceId, OwnerId, PackageName, RunId, Target, TargetId,
};
pub use run::{Run, RunState};

/// Milliseconds since the Unix epoch, UTC. Field names end in `_ms`.
pub type Millis = u64;
