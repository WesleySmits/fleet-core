use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{Actor, ActorKind, Digest, Millis, OwnerId, RunId, Target};
use crate::error::{Error, ErrorCode};

/// How far the clock of the granting computer may run ahead of ours.
pub const MAX_CLOCK_SKEW_MS: Millis = 60_000;

/// The longest a grant can last.
pub const MAX_GRANT_MS: Millis = 15 * 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// Create, replace or remove a managed link as a plan describes.
    Apply,
    /// Undo an earlier run.
    Rollback,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResourceKind {
    Skill,
    /// The general instructions of one program.
    Instructions,
}

/// Something that one owner has on one target. Take the owner from what the
/// target itself recorded and the path from a plan whose digest was checked.
/// A resource copied from an unchecked request proves nothing.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    pub owner: OwnerId,
    pub target: Target,
    pub kind: ResourceKind,
    /// The absolute path on the target.
    pub path: String,
}

/// Permission from a person for one run of one exact plan. It names everything
/// it covers, so it cannot be reused for a different plan, target or actor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grant {
    pub run: RunId,
    pub plan: Digest,
    pub owner: OwnerId,
    pub target: Target,
    pub actions: BTreeSet<Action>,
    pub granted_to: Actor,
    pub granted_by: Actor,
    pub granted_at_ms: Millis,
    pub expires_at_ms: Millis,
}

/// One action on one resource, as the executor is about to perform it.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    pub run: &'a RunId,
    pub plan: &'a Digest,
    pub actor: &'a Actor,
    pub action: Action,
    pub resource: &'a Resource,
}

/// Allows the request only when the grant matches its run, plan, owner, target,
/// actor, action and time. Whether the resource is part of that plan is for the
/// caller to ensure, see [`Resource`].
pub fn authorize(grant: &Grant, request: &Request<'_>, now: Millis) -> Result<(), Error> {
    let deny = |code, message: &str| Err(Error::new(code, message));

    if grant.owner != request.resource.owner {
        return deny(
            ErrorCode::ForeignOwner,
            "the resource belongs to another owner",
        );
    }
    let by_owner = grant.granted_by.kind == ActorKind::Human
        && grant.granted_by.id.as_str() == grant.owner.as_str();
    if !by_owner {
        return deny(
            ErrorCode::NotPermitted,
            "only the owner in person can grant this",
        );
    }
    if grant.run != *request.run || grant.plan != *request.plan {
        return deny(ErrorCode::NotPermitted, "the grant is for another plan");
    }
    if grant.target != request.resource.target {
        return deny(ErrorCode::NotPermitted, "the grant is for another target");
    }
    if grant.granted_to != *request.actor {
        return deny(ErrorCode::NotPermitted, "the grant is for another actor");
    }
    if !grant.actions.contains(&request.action) {
        return deny(
            ErrorCode::NotPermitted,
            "the grant does not cover this action",
        );
    }
    let lasts = grant.expires_at_ms.checked_sub(grant.granted_at_ms);
    if !lasts.is_some_and(|ms| ms <= MAX_GRANT_MS) {
        return deny(
            ErrorCode::NotPermitted,
            "the grant has an impossible duration",
        );
    }
    if now >= grant.expires_at_ms {
        return deny(ErrorCode::GrantExpired, "the grant has expired");
    }
    if grant.granted_at_ms > now.saturating_add(MAX_CLOCK_SKEW_MS) {
        return deny(
            ErrorCode::NotPermitted,
            "the grant was given in the future; check the clocks",
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::InstanceId;

    const NOW: Millis = 1_000_000;

    fn actor(kind: ActorKind, id: &str) -> Actor {
        Actor {
            kind,
            id: id.parse().unwrap(),
        }
    }

    fn target(id: &str, instance: u8) -> Target {
        Target {
            id: id.parse().unwrap(),
            instance: InstanceId::from_random([instance; 16]),
        }
    }

    fn resource() -> Resource {
        Resource {
            owner: "alice".parse().unwrap(),
            target: target("desk", 1),
            kind: ResourceKind::Skill,
            path: "/skills/format-note".into(),
        }
    }

    fn grant() -> Grant {
        Grant {
            run: RunId::from_random([1; 16]),
            plan: Digest::of(b"plan"),
            owner: "alice".parse().unwrap(),
            target: target("desk", 1),
            actions: BTreeSet::from([Action::Apply]),
            granted_to: actor(ActorKind::Agent, "helper"),
            granted_by: actor(ActorKind::Human, "alice"),
            granted_at_ms: NOW,
            expires_at_ms: NOW + 10,
        }
    }

    /// The request that `grant()` covers exactly.
    fn check(grant: &Grant, resource: &Resource, now: Millis) -> Result<(), ErrorCode> {
        let request = Request {
            run: &RunId::from_random([1; 16]),
            plan: &Digest::of(b"plan"),
            actor: &actor(ActorKind::Agent, "helper"),
            action: Action::Apply,
            resource,
        };
        authorize(grant, &request, now).map_err(|e| e.code)
    }

    #[test]
    fn an_exact_grant_is_enough() {
        assert_eq!(check(&grant(), &resource(), NOW), Ok(()));
    }

    #[test]
    fn owner_a_cannot_act_on_a_resource_of_owner_b() {
        let of_bob = Resource {
            owner: "bob".parse().unwrap(),
            ..resource()
        };
        assert_eq!(check(&grant(), &of_bob, NOW), Err(ErrorCode::ForeignOwner));
    }

    #[test]
    fn each_part_of_the_grant_must_match() {
        let changes: [fn(&mut Grant); 11] = [
            |g| g.run = RunId::from_random([2; 16]),
            |g| g.plan = Digest::of(b"other plan"),
            |g| g.target = target("lap", 1),
            |g| g.target = target("desk", 2),
            |g| g.granted_to = actor(ActorKind::Agent, "other"),
            |g| g.granted_to = actor(ActorKind::Human, "helper"),
            |g| g.actions = BTreeSet::from([Action::Rollback]),
            |g| g.granted_by = actor(ActorKind::Agent, "alice"),
            |g| g.granted_by = actor(ActorKind::Human, "bob"),
            |g| g.expires_at_ms = g.granted_at_ms + MAX_GRANT_MS + 1,
            |g| g.granted_at_ms = g.expires_at_ms + 1,
        ];
        for (index, change) in changes.iter().enumerate() {
            let mut grant = grant();
            change(&mut grant);
            assert_eq!(
                check(&grant, &resource(), NOW),
                Err(ErrorCode::NotPermitted),
                "change {index}"
            );
        }
    }

    #[test]
    fn a_grant_ends_at_its_expiry_and_not_later() {
        assert_eq!(check(&grant(), &resource(), NOW + 9), Ok(()));
        assert_eq!(
            check(&grant(), &resource(), NOW + 10),
            Err(ErrorCode::GrantExpired)
        );
    }

    #[test]
    fn a_grant_from_the_future_is_refused_beyond_normal_clock_skew() {
        let early = NOW - MAX_CLOCK_SKEW_MS;
        assert_eq!(check(&grant(), &resource(), early), Ok(()));
        assert_eq!(
            check(&grant(), &resource(), early - 1),
            Err(ErrorCode::NotPermitted)
        );
    }
}
