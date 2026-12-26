//! What a `fleet sync --only` would do, before anybody says yes to it. It is the same
//! sync, for fewer things: this only chooses them and says what is there now.
//! `docs/sync.md` says what a user can rely on.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::{Change, Location, Pinned, PinnedPackage, Scope, pin_only, preview};
use crate::contract::Message;
use crate::error::{Error, ErrorCode};
use crate::inventory::{Entry, State, Subject, compare, find, wanted};
use crate::model::{Digest, PackageName, ProductId, ResourceKind, TargetId, reserved};
use crate::placed::Placed;
use crate::plan;
use crate::sync::{self, Goal, Outcome, Synced};

/// The answer to `fleet sync --only ... --review`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Review {
    /// What is brought in line in the lock file first.
    pub pinned: Vec<PinnedPackage>,
    pub computers: Vec<Computer>,
    /// The list to show to the person who decides. `None` if nothing would change.
    pub question: Option<String>,
    /// What `--yes` needs, only after that person said yes to exactly this question.
    pub approval_code: Option<String>,
}

impl Message for Review {
    const SCHEMA: &'static str = "fleet.sync-review";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Computer {
    pub target: TargetId,
    /// Why nothing is done here. The others go on.
    pub error: Option<Error>,
    pub skills: Vec<Skill>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    pub product: ProductId,
    pub skill: PackageName,
    /// `planned`, `unchanged` or `refused`.
    pub outcome: Outcome,
    pub reason: Option<Error>,
    /// This one, and everything that it requires.
    pub items: Vec<Entry>,
}

impl Review {
    /// What it would do. Something that Fleet leaves alone is not in it, because that can
    /// change without a new question.
    pub fn changes(&self) -> (&[PinnedPackage], Vec<(&TargetId, &Skill)>) {
        let computers = self.computers.iter().filter(|c| c.error.is_none());
        let skills = computers.flat_map(|c| c.skills.iter().map(|skill| (&c.target, skill)));
        let planned = skills.filter(|(_, skill)| skill.outcome == Outcome::Planned);
        (&self.pinned, planned.collect())
    }

    /// The same, for a sync.
    pub fn goals(&self) -> BTreeSet<Goal> {
        let (_, planned) = self.changes();
        let goal = |(id, skill): (&TargetId, &Skill)| {
            (id.clone(), skill.product.clone(), skill.skill.clone())
        };
        planned.into_iter().map(goal).collect()
    }

    pub fn exit_code(&self) -> u8 {
        let is_refused = |c: &Computer| {
            c.error.is_some() || c.skills.iter().any(|s| s.outcome == Outcome::Refused)
        };
        match self.computers.iter().any(is_refused) {
            true => ErrorCode::NotManaged.exit_code(),
            false => 0,
        }
    }
}

/// What somebody chose, looked up in the configuration.
pub struct Chosen {
    /// The configuration as it is once only what they need is pinned.
    pub pinned: Pinned,
    goals: BTreeSet<Goal>,
    /// Of every package that this is about.
    trees: BTreeMap<PackageName, Digest>,
}

/// Looks in the configuration and writes nothing. An error if it does not ask for one of
/// these. If it has a problem, `pinned` says which.
pub fn choose(location: &Location, goals: &BTreeSet<Goal>) -> Result<Chosen, Error> {
    let all = wanted(location)?;
    let mut chosen = BTreeSet::new();
    let mut trees = BTreeMap::new();
    let Some(desired) = &all.checked.desired else {
        return Ok(Chosen {
            pinned: all,
            goals: chosen,
            trees,
        });
    };
    let instructions = reserved(&desired.owner)?;
    for goal in goals {
        let (target, product, skill) = goal;
        let subject = Subject {
            target,
            product,
            skill,
        };
        find(desired, &subject)?;
        if *skill == instructions {
            chosen.insert(goal.clone());
            continue;
        }
        let selected = desired.selected(plan::target(desired, target)?, [product]);
        for name in selected.keys() {
            let packages = desired.closure(name)?;
            // One that is only there because others need it goes together with those.
            let is_needed = || packages.iter().any(|p| p.name == *skill);
            if name == skill || !selected.contains_key(skill) && is_needed() {
                let tree = |p: &&crate::model::Package| (p.name.clone(), p.tree.clone());
                trees.extend(packages.iter().map(tree));
                chosen.insert((target.clone(), product.clone(), name.clone()));
            }
        }
    }
    // Nothing can be placed as long as a skill of the configuration has no pin.
    let added = all.packages.iter().filter(|p| p.change == Change::Added);
    let added = added.filter_map(|p| desired.packages.get(&p.name));
    trees.extend(added.map(|p| (p.name.clone(), p.tree.clone())));
    let pinned = preview(location, scope(&trees))?;
    Ok(Chosen {
        pinned,
        goals: chosen,
        trees,
    })
}

fn scope(trees: &BTreeMap<PackageName, Digest>) -> Scope<'_> {
    Scope {
        only: Some(trees),
        needs_lock: true,
        ..Scope::default()
    }
}

impl Chosen {
    pub fn targets(&self) -> BTreeSet<&TargetId> {
        self.goals.iter().map(|(target, ..)| target).collect()
    }

    /// Judges what each of [`Chosen::targets`] was seen to have.
    pub fn review(
        &self,
        seen: impl IntoIterator<Item = (TargetId, Result<Placed, Error>)>,
    ) -> Result<Review, Error> {
        let computers = seen
            .into_iter()
            .map(|(target, placed)| self.computer(target, placed));
        Ok(Review {
            pinned: self.pinned.packages.clone(),
            computers: computers.collect::<Result<_, _>>()?,
            question: None,
            approval_code: None,
        })
    }

    fn computer(&self, target: TargetId, placed: Result<Placed, Error>) -> Result<Computer, Error> {
        let not = |target, error| Computer {
            target,
            error: Some(error),
            skills: Vec::new(),
        };
        let placed = match placed {
            Ok(placed) => placed,
            Err(e) => return Ok(not(target, e)),
        };
        if let Some(e) = placed.unsettled {
            return Ok(not(target, e));
        }
        let desired = self.pinned.checked.desired.as_ref();
        let missing = || Error::new(ErrorCode::Internal, "no configuration");
        let desired = desired.ok_or_else(missing)?;
        let inventory = compare(desired, &[], &target, placed)?;
        let instructions = reserved(&desired.owner)?;
        let mut skills = Vec::new();
        for (_, product, skill) in self.goals.iter().filter(|goal| goal.0 == target) {
            let mut names = BTreeSet::from([skill]);
            let mut kind = ResourceKind::Instructions;
            if *skill != instructions {
                names.extend(desired.closure(skill)?.iter().map(|p| &p.name));
                kind = ResourceKind::Skill;
            }
            let mut items = inventory.items.clone();
            items.retain(|item| {
                item.product == *product
                    && item.kind == kind
                    && item.desired.is_some()
                    && item.skill.as_ref().is_some_and(|name| names.contains(name))
            });
            skills.push(Skill::new(product, skill, items));
        }
        Ok(Computer {
            target,
            error: None,
            skills,
        })
    }

    /// Brings the lock file in line for these, if everything still is as it was chosen.
    pub fn pin(&self, location: &Location) -> Result<Pinned, Error> {
        // First without writing. What changes after that is found once more.
        self.check(&preview(location, scope(&self.trees))?)?;
        let pinned = pin_only(location, scope(&self.trees))?;
        // A problem that came in between says more by itself.
        if pinned.checked.desired.is_some() {
            self.check(&pinned)?;
        }
        Ok(pinned)
    }

    fn check(&self, pinned: &Pinned) -> Result<(), Error> {
        if pinned.checked.desired == self.pinned.checked.desired {
            return Ok(());
        }
        let message = "the configuration was changed after somebody looked at it";
        Err(Error::new(ErrorCode::NotApproved, message))
    }

    /// The files that each pin is for. The list only has names.
    pub fn pins(&self) -> Vec<(&PackageName, Option<&Digest>)> {
        let packages = self.pinned.packages.iter();
        packages
            .map(|package| (&package.name, self.trees.get(&package.name)))
            .collect()
    }

    /// Adds what was chosen but not even tried, so that it does not look as if all is done.
    pub fn add_left_out(&self, review: &Review, synced: &mut Synced) {
        for computer in &review.computers {
            let refused = computer.skills.iter();
            let refused = refused.filter(|skill| skill.outcome == Outcome::Refused);
            let refused: Vec<_> = refused.map(Skill::left_out).collect();
            if computer.error.is_none() && refused.is_empty() {
                continue;
            }
            let goals = self.goals.iter().filter(|goal| goal.0 == computer.target);
            let known = synced
                .computers
                .iter_mut()
                .find(|c| c.target == computer.target);
            match known {
                Some(known) => known.skills.extend(refused),
                None => synced.computers.push(sync::Computer {
                    target: computer.target.clone(),
                    error: computer.error.clone(),
                    not_tried: goals.count() - computer.skills.len(),
                    skills: refused,
                }),
            }
        }
    }
}

impl Skill {
    fn left_out(&self) -> sync::Skill {
        sync::Skill {
            product: self.product.clone(),
            skill: self.skill.clone(),
            outcome: self.outcome,
            run: None,
            reason: self.reason.clone(),
            taken_over: Vec::new(),
            still_kept: Vec::new(),
        }
    }

    fn new(product: &ProductId, skill: &PackageName, items: Vec<Entry>) -> Self {
        let stays = items.iter().find(|item| {
            !matches!(
                item.state,
                State::Current | State::Different | State::Missing
            )
        });
        let outcome = match stays {
            Some(_) => Outcome::Refused,
            None if items.iter().all(|item| item.state == State::Current) => Outcome::Unchanged,
            None => Outcome::Planned,
        };
        Self {
            product: product.clone(),
            skill: skill.clone(),
            outcome,
            reason: stays.and_then(|item| item.reason.clone()),
            items,
        }
    }
}
