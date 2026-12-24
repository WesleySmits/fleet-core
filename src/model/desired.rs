use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{
    DevTool, Digest, Instructions, OwnerId, Package, PackageName, ProductId, ResourceKind,
    TargetId, reserved, split,
};
use crate::error::{Error, ErrorCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacosArm64,
    LinuxX86_64,
}

impl Platform {
    pub const ALL: [Self; 2] = [Self::MacosArm64, Self::LinuxX86_64];

    pub fn name(self) -> &'static str {
        match self {
            Self::MacosArm64 => "macos-arm64",
            Self::LinuxX86_64 => "linux-x86_64",
        }
    }
}

/// How to reach another computer: with the SSH settings that the user has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// A host that `ssh` knows. Letters, digits, `.`, `_` and `-`.
    pub host: String,
    /// The absolute path of Fleet there. The shell there sees it, so it has the
    /// same characters and `/`.
    pub fleet: String,
    /// An SSH configuration file to use instead of the user's own.
    pub ssh_config: Option<String>,
}

/// Skills, each with the profiles that ask for it. See [`Desired::closure`] for
/// what these require in turn.
pub type Selection = BTreeMap<PackageName, BTreeSet<String>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesiredTarget {
    pub platform: Platform,
    /// `None` for this computer.
    pub route: Option<Route>,
    /// For each product the absolute folder where its skill links are placed.
    pub products: BTreeMap<ProductId, String>,
    /// For each product that has them, its general instructions.
    pub instructions: BTreeMap<ProductId, Instructions>,
    /// What goes to every product.
    pub skills: Selection,
    /// The profiles of [`Desired`] that go to one product on top of that.
    pub extra: BTreeMap<ProductId, BTreeSet<String>>,
    /// Absolute folders to look for projects in. Empty for the usual one.
    pub projects: Vec<String>,
}

/// What the owner wants: a configuration and lock that were checked together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desired {
    /// Of the exact bytes of the configuration file.
    pub config: Digest,
    /// Of the exact bytes of the lock file.
    pub lock: Digest,
    pub owner: OwnerId,
    /// The skills of each profile.
    pub profiles: BTreeMap<String, BTreeSet<PackageName>>,
    pub targets: BTreeMap<TargetId, DesiredTarget>,
    pub packages: BTreeMap<PackageName, Package>,
    /// The same for every target, by name.
    pub tools: Vec<DevTool>,
}

impl Desired {
    /// If `name` stands for the instructions of this product: these, and what the owner
    /// wants as if that was all, with the folder of the file as the skills folder. So
    /// everything that places a skill places them too.
    pub fn instructions(
        &self,
        id: &TargetId,
        product: Option<&ProductId>,
        name: &PackageName,
    ) -> Result<Option<(Self, &Instructions)>, Error> {
        let target = self.targets.get(id);
        let found = target.zip(product).and_then(|(target, product)| {
            Some((target, product, target.instructions.get(product)?))
        });
        let Some((target, product, instructions)) = found else {
            return Ok(None);
        };
        if reserved(&self.owner)? != *name {
            return Ok(None);
        }
        let (folder, _) = split(&instructions.file)?;
        let only = DesiredTarget {
            platform: target.platform,
            route: target.route.clone(),
            products: [(product.clone(), folder.into())].into(),
            instructions: BTreeMap::new(),
            skills: [(name.clone(), BTreeSet::new())].into(),
            extra: BTreeMap::new(),
            projects: Vec::new(),
        };
        let only = Self {
            config: self.config.clone(),
            lock: self.lock.clone(),
            owner: self.owner.clone(),
            profiles: BTreeMap::new(),
            targets: [(id.clone(), only)].into(),
            packages: [(name.clone(), instructions.package(&self.owner)?)].into(),
            tools: Vec::new(),
        };
        Ok(Some((only, instructions)))
    }

    /// Everything that goes to one of these products of the target.
    pub fn selected<'a>(
        &self,
        target: &DesiredTarget,
        products: impl IntoIterator<Item = &'a ProductId>,
    ) -> Selection {
        let mut all = target.skills.clone();
        let extra = products.into_iter().filter_map(|id| target.extra.get(id));
        for profile in extra.flatten() {
            for skill in self.profiles.get(profile).into_iter().flatten() {
                let profiles = all.entry(skill.clone()).or_default();
                profiles.insert(profile.clone());
            }
        }
        all
    }

    /// The skill and everything it requires, each package after the ones it
    /// needs. An error if this value was not checked after all: a part of the
    /// packages must never pass for the whole.
    pub fn closure<'a>(&'a self, skill: &'a PackageName) -> Result<Vec<&'a Package>, Error> {
        let requires = |name| {
            self.packages
                .get(name)
                .into_iter()
                .flat_map(|p| &p.requires)
        };
        let walk = walk([skill], requires);
        if let Some((from, to)) = walk.cycles.first() {
            let message = format!("{from} and {to} require each other");
            return Err(Error::new(ErrorCode::DependencyCycle, message));
        }
        let pinned = |name| {
            let missing = || Error::new(ErrorCode::MissingPin, format!("{name} is not pinned"));
            self.packages.get(name).ok_or_else(missing)
        };
        walk.order.into_iter().map(pinned).collect()
    }

    /// Everything that directly requires the skill, of what is selected and what
    /// that requires in turn.
    pub fn required_by(&self, selected: &Selection, skill: &PackageName) -> Vec<PackageName> {
        let package = |name| self.packages.get(name);
        let requires = |name| package(name).into_iter().flat_map(|p| &p.requires);
        let mut names = walk(selected.keys(), requires).order;
        names.retain(|name| package(name).is_some_and(|p| p.requires.contains(skill)));
        names.sort();
        names.into_iter().cloned().collect()
    }
}

/// What a controller asks of another computer. It does not say where anything
/// goes there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    pub owner: OwnerId,
    /// Of the configuration and lock file of the controller.
    pub config: Digest,
    pub lock: Digest,
    /// One skill and everything it requires, and nothing else. Empty to remove it.
    pub packages: Vec<Package>,
}

impl Wanted {
    pub fn new(desired: &Desired, skill: &PackageName, remove: bool) -> Result<Self, Error> {
        let packages = match remove {
            true => Vec::new(),
            false => desired.closure(skill)?,
        };
        Ok(Self {
            owner: desired.owner.clone(),
            config: desired.config.clone(),
            lock: desired.lock.clone(),
            packages: packages.into_iter().cloned().collect(),
        })
    }

    /// The same as a configuration would say it, for this computer with these
    /// folders. Checks everything that reading a lock file checks.
    pub fn accept(
        self,
        id: &TargetId,
        skill: &PackageName,
        remove: bool,
        platform: Platform,
        products: BTreeMap<ProductId, String>,
    ) -> Result<Desired, Error> {
        let count = self.packages.len();
        for package in &self.packages {
            package.check()?;
        }
        let is_text = |p: &Package| p.kind == ResourceKind::Instructions;
        if self.packages.iter().any(is_text) && count != 1 {
            let message = "instructions neither require anything nor are required";
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        let packages = self.packages.into_iter().map(|p| (p.name.clone(), p));
        let skills = (!remove).then(|| (skill.clone(), BTreeSet::new()));
        let target = DesiredTarget {
            platform,
            route: None,
            products,
            instructions: BTreeMap::new(),
            skills: skills.into_iter().collect(),
            extra: BTreeMap::new(),
            projects: Vec::new(),
        };
        let desired = Desired {
            config: self.config,
            lock: self.lock,
            owner: self.owner,
            profiles: BTreeMap::new(),
            targets: [(id.clone(), target)].into(),
            packages: packages.collect(),
            tools: Vec::new(),
        };
        let closure = match remove {
            true => Vec::new(),
            false => desired.closure(skill)?,
        };
        if closure.len() != count {
            let message = format!("there are other packages than {skill} and what it requires");
            return Err(Error::new(ErrorCode::InvalidValue, message));
        }
        if let Some((name, first)) = link_clashes(closure.iter().map(|p| &p.name)).first() {
            let message = format!("{name} and {first} would have the same link");
            return Err(Error::new(ErrorCode::NameConflict, message));
        }
        Ok(desired)
    }
}

pub struct Walk<'a> {
    /// Every package that was reached, after the packages it requires.
    pub order: Vec<&'a PackageName>,
    /// Each requirement that closes a circle: who requires whom. Empty exactly
    /// when nothing that was reached requires itself.
    pub cycles: Vec<(&'a PackageName, &'a PackageName)>,
}

/// Follows requirements depth first. It keeps its own stack, because the depth
/// comes from a file.
pub fn walk<'a, R: Iterator<Item = &'a PackageName>>(
    roots: impl IntoIterator<Item = &'a PackageName>,
    requires: impl Fn(&'a PackageName) -> R,
) -> Walk<'a> {
    let mut order = Vec::new();
    let mut cycles = Vec::new();
    let mut seen = BTreeSet::new();
    let mut done = BTreeSet::new();
    let mut open: Vec<(&PackageName, R)> = Vec::new();
    for root in roots {
        if seen.insert(root) {
            open.push((root, requires(root)));
        }
        while let Some((name, rest)) = open.last_mut() {
            match rest.next() {
                None => {
                    order.push(*name);
                    done.insert(*name);
                    open.pop();
                }
                Some(next) if seen.insert(next) => open.push((next, requires(next))),
                Some(next) if !done.contains(next) => cycles.push((*name, next)),
                Some(_) => {}
            }
        }
    }
    Walk { order, cycles }
}

/// Finds packages from different publishers that would be linked under the same
/// name. Gives each one with the earlier package it clashes with.
pub fn link_clashes<'a>(
    packages: impl IntoIterator<Item = &'a PackageName>,
) -> Vec<(&'a PackageName, &'a PackageName)> {
    let mut taken = BTreeMap::new();
    packages
        .into_iter()
        .filter_map(|name| {
            let first = *taken.entry(name.link_name()).or_insert(name);
            (first != name).then_some((name, first))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    type Graph = BTreeMap<PackageName, BTreeSet<PackageName>>;

    fn name(text: &str) -> PackageName {
        format!("example/{text}").parse().unwrap()
    }

    fn graph(edges: &[(&str, &[&str])]) -> Graph {
        edges
            .iter()
            .map(|(from, to)| (name(from), to.iter().map(|to| name(to)).collect()))
            .collect()
    }

    fn walk_all(graph: &Graph) -> Walk<'_> {
        walk(graph.keys(), |name| graph.get(name).into_iter().flatten())
    }

    #[test]
    fn packages_come_after_what_they_require_and_only_once() {
        let graph = graph(&[("a", &["c", "d"]), ("b", &[]), ("c", &["d"]), ("d", &[])]);
        let walk = walk_all(&graph);
        assert!(walk.cycles.is_empty());
        let order: Vec<_> = walk.order.iter().map(|name| name.link_name()).collect();
        assert_eq!(order, ["d", "c", "a", "b"]);
    }

    #[test]
    fn every_separate_cycle_is_found_once() {
        let graph = graph(&[
            ("a", &["b"]),
            ("b", &["c", "z"]),
            ("c", &["b"]),
            ("self", &["self"]),
            ("z", &[]),
        ]);
        let cycles = walk_all(&graph).cycles;
        let edges: Vec<_> = cycles
            .iter()
            .map(|(from, to)| (from.link_name(), to.link_name()))
            .collect();
        assert_eq!(edges, [("c", "b"), ("self", "self")]);
    }

    #[test]
    fn a_very_long_chain_does_not_overflow_the_stack() {
        let long: Graph = (0..100_000)
            .map(|n| {
                (
                    name(&format!("p{n}")),
                    [name(&format!("p{}", n + 1))].into(),
                )
            })
            .collect();
        let first = name("p0");
        let walk = walk([&first], |name| long.get(name).into_iter().flatten());
        assert_eq!(walk.order.len(), 100_001);
    }

    #[test]
    fn only_another_publisher_with_the_same_name_clashes() {
        let names: Vec<PackageName> = ["alice/a", "alice/b", "bob/a", "alice/a"]
            .iter()
            .map(|text| text.parse().unwrap())
            .collect();
        assert_eq!(link_clashes(&names), [(&names[2], &names[0])]);
    }
}
