use serde::{Deserialize, Serialize};

use super::{Actor, Digest, Millis, OwnerId, RunId, Target};
use crate::error::{Error, ErrorCode};

/// Where one run stands. Every state is recorded before the work it announces.
/// A run succeeds or is undone as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunState {
    /// The grant was checked. Nothing on the target has changed.
    Authorized,
    /// New content is complete and verified in Fleet's own storage.
    Prepared,
    /// The target may hold the old state, the new state, or a mix.
    Switching,
    /// All changes were made and are being read back.
    Verifying,
    /// The new state was read back. Final.
    Committed,
    /// The old state was put back and read back. Final.
    RolledBack,
    /// The run ended before it changed the target. Final.
    Abandoned,
    /// The target holds something this run did not put there. That was left
    /// alone, and everything else this run did was undone. Final.
    Conflict,
    /// The target could not be read. Reconcile when it can.
    Unknown,
}

impl RunState {
    /// A final state never changes again.
    pub fn is_final(self) -> bool {
        matches!(
            self,
            Self::Committed | Self::RolledBack | Self::Abandoned | Self::Conflict
        )
    }

    pub fn can_become(self, next: Self) -> bool {
        use RunState::*;
        match self {
            Authorized => matches!(next, Prepared | Abandoned),
            Prepared => matches!(next, Switching | Abandoned),
            Switching => matches!(
                next,
                Verifying | RolledBack | Abandoned | Conflict | Unknown
            ),
            // The only way to success: read back what is really there.
            Verifying => matches!(next, Committed | RolledBack | Conflict | Unknown),
            Unknown => matches!(next, Verifying | RolledBack | Abandoned | Conflict),
            Committed | RolledBack | Abandoned | Conflict => false,
        }
    }
}

/// The current position of one plan on one target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Run {
    pub id: RunId,
    pub plan: Digest,
    pub owner: OwnerId,
    pub target: Target,
    pub actor: Actor,
    pub state: RunState,
    pub changed_at_ms: Millis,
}

impl Run {
    pub fn advance(&mut self, next: RunState, now: Millis) -> Result<(), Error> {
        if !self.state.can_become(next) {
            return Err(Error::new(
                ErrorCode::InvalidTransition,
                format!("a run cannot go from {:?} to {next:?}", self.state),
            ));
        }
        self.state = next;
        // A clock that jumps back must not make a later step look earlier.
        self.changed_at_ms = self.changed_at_ms.max(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActorKind, InstanceId};
    use RunState::*;

    const ALLOWED: [(RunState, &[RunState]); 9] = [
        (Authorized, &[Prepared, Abandoned]),
        (Prepared, &[Switching, Abandoned]),
        (
            Switching,
            &[Verifying, RolledBack, Abandoned, Conflict, Unknown],
        ),
        (Verifying, &[Committed, RolledBack, Conflict, Unknown]),
        (Unknown, &[Verifying, RolledBack, Abandoned, Conflict]),
        (Committed, &[]),
        (RolledBack, &[]),
        (Abandoned, &[]),
        (Conflict, &[]),
    ];

    fn run(state: RunState) -> Run {
        Run {
            id: RunId::from_random([1; 16]),
            plan: Digest::of(b"plan"),
            owner: "alice".parse().unwrap(),
            target: Target {
                id: "desk".parse().unwrap(),
                instance: InstanceId::from_random([1; 16]),
            },
            actor: Actor {
                kind: ActorKind::Human,
                id: "alice".parse().unwrap(),
            },
            state,
            changed_at_ms: 100,
        }
    }

    #[test]
    fn a_run_only_moves_along_the_allowed_steps() {
        for (from, allowed) in ALLOWED {
            assert_eq!(from.is_final(), allowed.is_empty(), "{from:?}");
            for (to, _) in ALLOWED {
                let mut run = run(from);
                let result = run.advance(to, 200);
                assert_eq!(result.is_ok(), allowed.contains(&to), "{from:?} to {to:?}");
                assert_eq!(run.state, if result.is_ok() { to } else { from });
            }
        }
    }

    #[test]
    fn time_never_runs_backwards_within_a_run() {
        let mut run = run(Authorized);
        run.advance(Prepared, 50).unwrap();
        assert_eq!(run.changed_at_ms, 100);
    }
}
