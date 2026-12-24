//! What a controller thinks of a plan that another computer made for it. It
//! believes nothing of it that it can know itself.

use serde::{Deserialize, Serialize};

use super::{
    Desired, Enrolment, Folder, Identity, IntactLink, LinkChange, Millis, Package, PackageName,
    Plan, PlanAction, PlanBody, ProductId, Route, TakeOver, split,
};
use crate::contract::{Message, Version};
use crate::error::{Error, ErrorCode};

/// A plan that another computer keeps too, and the way to that computer. Stored
/// before it can be carried out there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sent {
    pub route: Route,
    /// With the `sources` of this computer. The digest does not cover them.
    pub plan: Plan,
}

impl Message for Sent {
    const SCHEMA: &'static str = "fleet.sent-plan";
    /// 1.1 added `foreign` to a change, the action `remove`, and links like `AGENTS.md`, 1.2
    /// `kept` to a change and `still_kept`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl Enrolment {
    pub fn identity(&self) -> Identity {
        Identity {
            target: self.target.id.clone(),
            owner: self.owner.clone(),
            instance: self.target.instance.clone(),
        }
    }

    /// Refuses a plan that does anything else than install this skill, exactly as
    /// it is pinned here. It can only replace what Fleet did not make if somebody asked
    /// to `take_over`, and only the target can tell what is the same. `now` is the clock there.
    pub fn check_install(
        &self,
        plan: &Plan,
        desired: &Desired,
        product: &ProductId,
        skill: &PackageName,
        take_over: TakeOver,
        now: Millis,
    ) -> Result<(), Error> {
        let found = &plan.body;
        let (mut changes, mut relies_on, mut packages) = (Vec::new(), Vec::new(), Vec::new());
        for package in desired.closure(skill)? {
            let (name, tree) = (package.link(), package.tree.clone());
            let Some(change) = found.changes.iter().find(|change| change.name == name) else {
                relies_on.push(IntactLink { name, tree });
                continue;
            };
            if let Some(before) = &change.before {
                let there = found.package(&name, before);
                let there = there.filter(|_| *before != tree);
                let there = there.ok_or_else(|| other("what is there now"))?;
                there.check()?;
                packages.push(there.clone());
            }
            packages.push(package.clone().sorted());
            let may = take_over != TakeOver::Nothing;
            let foreign = change.taken().filter(|_| may).map(String::from);
            let kept = change.takes().filter(|kept| may && kept.run.is_none());
            changes.push(LinkChange {
                name,
                before: change.before.clone(),
                after: Some(tree),
                kept: kept.filter(|_| foreign.is_none()).cloned(),
                foreign,
            });
        }
        let expected = PlanBody {
            action: PlanAction::Install,
            relies_on,
            packages,
            ..self.asked(found, desired, product, skill, changes)?
        };
        self.compare(plan, &expected, now)
    }

    /// Refuses a plan that does anything else than remove this skill.
    pub fn check_removal(
        &self,
        plan: &Plan,
        desired: &Desired,
        product: &ProductId,
        skill: &PackageName,
        now: Millis,
    ) -> Result<(), Error> {
        let (found, name) = (&plan.body, skill.link());
        let there = found.changes.first();
        let there = there.and_then(|change| found.package(&name, change.before.as_ref()?));
        let there = there.filter(|package| package.name == *skill);
        let there = there.ok_or_else(|| other("what is there now"))?;
        there.check()?;
        let changes = vec![LinkChange {
            name,
            before: Some(there.tree.clone()),
            after: None,
            foreign: None,
            kept: None,
        }];
        let expected = PlanBody {
            action: PlanAction::Remove,
            packages: vec![there.clone()],
            // Only the target knows. Nothing happens to it.
            still_kept: found.still_kept.clone(),
            ..self.asked(found, desired, product, skill, changes)?
        };
        self.compare(plan, &expected, now)
    }

    /// What every plan with these changes for this question has to say, without the
    /// action, the links that stay and the packages.
    fn asked(
        &self,
        found: &PlanBody,
        desired: &Desired,
        product: &ProductId,
        skill: &PackageName,
        changes: Vec<LinkChange>,
    ) -> Result<PlanBody, Error> {
        Ok(PlanBody {
            action: PlanAction::Install,
            owner: desired.owner.clone(),
            target: self.target.clone(),
            product: product.clone(),
            skill: skill.clone(),
            config: desired.config.clone(),
            lock: desired.lock.clone(),
            folder: self.folder(found, product, &changes)?,
            releases: found.releases.clone(),
            changes,
            relies_on: Vec::new(),
            packages: Vec::new(),
            still_kept: Vec::new(),
        })
    }

    /// Refuses a plan that does anything else than undo all of this run.
    pub fn check_rollback(&self, plan: &Plan, done: &Plan, now: Millis) -> Result<(), Error> {
        let (found, done_body) = (&plan.body, &done.body);
        let changes = done_body.changes.iter().rev();
        let changes: Vec<_> = changes.map(|change| change.reversed(&done.run)).collect();
        let expected = PlanBody {
            action: PlanAction::Rollback {
                reverses: done.run.clone(),
            },
            folder: self.folder(found, &done_body.product, &changes)?,
            changes,
            // Only the target knows what else is there. Nothing happens to it.
            relies_on: found.relies_on.clone(),
            still_kept: Vec::new(),
            ..done_body.clone()
        };
        let changed = |link: &IntactLink| expected.changes.iter().any(|c| c.name == link.name);
        if found.relies_on.iter().any(changed) {
            return Err(other("the links that stay"));
        }
        self.compare(plan, &expected, now)
    }

    /// The folder that was agreed on. Its device and inode are for the target.
    fn folder(
        &self,
        found: &PlanBody,
        product: &ProductId,
        changes: &[LinkChange],
    ) -> Result<Folder, Error> {
        let is_text = changes.iter().any(|change| change.name.is_instructions());
        let file = self.instructions.get(product);
        let path = match is_text {
            true => file.and_then(|file| Some(split(file).ok()?.0)),
            false => self.products.get(product).map(String::as_str),
        };
        let path = path.ok_or_else(|| other("the product"))?;
        Ok(Folder {
            path: path.into(),
            ..found.folder.clone()
        })
    }

    fn compare(&self, plan: &Plan, expected: &PlanBody, now: Millis) -> Result<(), Error> {
        plan.check(&plan.run, &self.identity(), now)?;
        let found = &plan.body;
        let parts = [
            ("the action", found.action == expected.action),
            ("the owner", found.owner == expected.owner),
            ("the computer", found.target == expected.target),
            ("the product", found.product == expected.product),
            ("the skill", found.skill == expected.skill),
            ("the configuration", found.config == expected.config),
            ("the lock file", found.lock == expected.lock),
            ("the folder", found.folder == expected.folder),
            ("the releases", found.releases == expected.releases),
            (
                "the links",
                !found.changes.is_empty() && found.changes == expected.changes,
            ),
            ("the links that stay", found.relies_on == expected.relies_on),
            ("the packages", found.packages == expected.packages),
            ("what is kept", found.still_kept == expected.still_kept),
            ("the sources", plan.sources.is_none()),
        ];
        match parts.into_iter().find(|(_, is_right)| !is_right) {
            None => Ok(()),
            Some((part, _)) => Err(other(part)),
        }
    }
}

impl Desired {
    /// Refuses the answer that nothing has to change if other files are there.
    pub fn check_unchanged(
        &self,
        skill: &PackageName,
        installed_as: &[Package],
    ) -> Result<(), Error> {
        let closure = self.closure(skill)?;
        let is_wanted = |there: &Package| {
            let mut wanted = closure.iter();
            wanted.any(|p| p.link() == there.link() && p.tree == there.tree)
        };
        match installed_as.iter().all(is_wanted) {
            true => Ok(()),
            false => Err(other("what is there now")),
        }
    }
}

fn other(part: &str) -> Error {
    let message = format!("the computer there did not plan what was asked: {part} differs");
    Error::new(ErrorCode::InvalidMessage, message)
}
