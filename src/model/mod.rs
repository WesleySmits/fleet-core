//! Types and decisions. Nothing in here reads a file, a socket or a clock;
//! callers pass the time in.

mod desired;
mod digest;
mod grant;
mod id;
mod package;
mod run;

pub use desired::{Desired, DesiredTarget, Platform};
pub(crate) use desired::{link_clashes, walk};
pub use digest::Digest;
pub use grant::{
    Action, Grant, MAX_CLOCK_SKEW_MS, MAX_GRANT_MS, Request, Resource, ResourceKind, authorize,
};
pub use id::{
    Actor, ActorId, ActorKind, InstanceId, OwnerId, PackageName, ProductId, RunId, Target, TargetId,
};
pub(crate) use package::path_clashes;
pub use package::{MAX_PACKAGE_BYTES, Package, PackageFile, RelativePath, tree_digest};
pub use run::{Run, RunState};

/// Milliseconds since the Unix epoch, UTC. Field names end in `_ms`.
pub type Millis = u64;
