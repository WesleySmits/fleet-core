use std::collections::{BTreeMap, BTreeSet};

use super::{
    Decision, Identity, IntactLink, LinkChange, LinkName, Observed, OwnerRecord, Package,
    PackageName, Plan, PlanAction, PlanBody, Refusal, RunId, Side, kept_path, release_path, walk,
};
use crate::error::{Error, ErrorCode};

/// Which run a link is from. A rollback puts back a link of an earlier run, so
/// that run counts as its maker again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Maker {
    /// The run that somebody wants to undo, or the one that has to be undone
    /// before it.
    pub run: RunId,
    pub is_committed: bool,
}

/// What has to change to undo a committed run, or why that cannot be done.
/// `observed` has every link in the folder that Fleet has a record of, too, and
/// `makers` those with a record that the run changed.
pub fn reverse(
    run: &Plan,
    identity: &Identity,
    observed: &Observed,
    makers: &BTreeMap<LinkName, Result<Maker, Error>>,
) -> Result<Decision, Error> {
    let body = &run.body;
    let folder = match &observed.folder {
        Ok(folder) => folder,
        Err(refusal) => return Ok(Decision::Refused(vec![refusal.clone()])),
    };
    if folder.path != body.folder.path {
        let reason = outdated("the folder is at another place now".into());
        let path = body.folder.path.clone();
        return Ok(Decision::Refused(vec![Refusal { path, reason }]));
    }
    let is_before = |change: &LinkChange| match &change.before {
        None if change.foreign.is_some() => {
            observed.foreign(&change.name, identity) == Ok(change.foreign.as_deref())
        }
        None => {
            let [before, _] = change.sides(&body.releases);
            observed.links[&change.name].place.is(&before)
        }
        Some(tree) => matches!(observed.managed(&change.name, identity),
            Ok(Some(record)) if record.package.tree == *tree),
    };
    if body.changes.iter().all(is_before) {
        return Ok(Decision::Unchanged(Vec::new()));
    }

    let mut refused = Vec::new();
    let mut refuse = |path, reason| refused.push(Refusal { path, reason });
    for change in &body.changes {
        if let Err(reason) = can_undo(run, change, identity, observed, makers) {
            refuse(folder.at(&change.name), reason);
        }
        if let (Some(tree), Some(reason)) = (&change.before, &observed.links[&change.name].blocked)
        {
            refuse(release_path(&observed.releases, tree), reason.clone());
        }
    }

    // What there would be. Instructions neither require anything nor are required, and
    // all of them in one folder have the same name.
    let changed: BTreeMap<_, _> = body.changes.iter().map(|c| (&c.name, c)).collect();
    let there = observed.installed();
    let there = there.filter(|(name, _)| !changed.contains_key(name) && !name.is_instructions());
    let mut there: BTreeMap<_, _> = there.map(|(_, p)| (&p.name, p)).collect();
    let staying: BTreeSet<&PackageName> = there.keys().copied().collect();
    let mut returning = Vec::new();
    for change in &body.changes {
        if let Some(package) = side(body, change, true) {
            there.insert(&package.name, package);
            returning.push(&package.name);
        }
    }
    let requires = |name: &PackageName| there.get(name).into_iter().flat_map(|p| &p.requires);
    let needed = walk(returning, requires).order;
    for (name, package) in &there {
        for required in &package.requires {
            // What was incomplete already is not our business, unless a package
            // that comes back needs it.
            let is_removed = changed.get(&required.link()).is_some_and(|change| {
                side(body, change, false).is_some_and(|package| package.name == *required)
            });
            if !there.contains_key(required) && (is_removed || needed.contains(name)) {
                let Refusal { path, reason } =
                    Refusal::still_required(folder.at(&required.link()), name);
                refuse(path, reason);
            }
        }
    }
    let mut relies_on = Vec::new();
    for name in needed.into_iter().filter(|name| staying.contains(name)) {
        let link = name.link();
        match observed.managed(&link, identity) {
            Ok(_) => relies_on.push(IntactLink {
                name: link,
                tree: there[name].tree.clone(),
            }),
            Err(reason) => refuse(folder.at(&link), reason),
        }
    }
    if !refused.is_empty() {
        return Ok(Decision::Refused(refused));
    }

    let changes = body.changes.iter().rev();
    let changes = changes.map(|change| change.reversed(&run.run));
    Ok(Decision::Change(Box::new(PlanBody {
        action: PlanAction::Rollback {
            reverses: run.run.clone(),
        },
        folder: folder.clone(),
        releases: observed.releases.clone(),
        changes: changes.collect(),
        relies_on,
        still_kept: Vec::new(),
        ..body.clone()
    })))
}

impl Refusal {
    /// A review compares with this to find out which refusals are gone by the time that it
    /// is the turn of a run. Another computer says it too, so a new text has to keep the old
    /// one working.
    pub(crate) fn still_required(path: String, by: &PackageName) -> Self {
        let message = format!("{by} requires it, and it would not be there");
        let reason = Error::new(ErrorCode::StillRequired, message);
        Self { path, reason }
    }
}

/// Whether everything is as the run left it, also what it took over or gave back.
fn can_undo(
    run: &Plan,
    change: &LinkChange,
    identity: &Identity,
    observed: &Observed,
    makers: &BTreeMap<LinkName, Result<Maker, Error>>,
) -> Result<(), Error> {
    let link = &observed.links[&change.name];
    let foreign = change.foreign.as_deref().filter(|_| change.after.is_none());
    let is_theirs = match (foreign, change.returns()) {
        (None, None) => None,
        (Some(_), _) => Some(observed.foreign(&change.name, identity) == Ok(foreign)),
        (_, Some(kept)) => Some(link.place.is(&Side::Kept(kept.inode))),
    };
    let found = match is_theirs {
        Some(true) => Ok(None),
        Some(false) => Err(outdated("it is not what this run left there".into())),
        None => observed.managed(&change.name, identity),
    };
    let same = link.same.clone().filter(|_| change.kept.is_some());
    let same = same.unwrap_or(Ok(()));
    let is_right = is_after(run, change, found, makers).and(same.clone());
    is_right.map_err(|reason| {
        let (Some(kept), Ok(())) = (change.takes(), same) else {
            return reason;
        };
        let run = kept.run.as_ref().unwrap_or(&run.run);
        let path = kept_path(&observed.releases, run, &change.name);
        let message = format!("{reason}; what this run took over stays in {path}");
        Error::new(reason.code, message)
    })
}

/// Whether this link is exactly what the run left there, and nobody changed it
/// since: a later run can have put back the same files.
fn is_after(
    run: &Plan,
    change: &LinkChange,
    found: Result<Option<&OwnerRecord>, Error>,
    makers: &BTreeMap<LinkName, Result<Maker, Error>>,
) -> Result<(), Error> {
    let found = found?;
    let maker = makers.get(&change.name).cloned().transpose()?;
    match (found, &change.after, maker) {
        (None, Some(_), _) => Err(outdated(
            "the link was removed; if 'fleet remove' did that, undo that first".into(),
        )),
        (None, None, None) => Ok(()),
        (Some(record), Some(tree), Some(maker))
            if maker.run == run.run && record.package.tree == *tree =>
        {
            Ok(())
        }
        (_, _, Some(maker)) if maker.run != run.run => {
            let later = maker.run;
            let advice = match maker.is_committed {
                true => format!("; 'fleet rollback {later}' has to come first"),
                false => {
                    format!(" and cannot be rolled back; 'fleet inspect {later}' says how it ended")
                }
            };
            Err(outdated(format!("run {later} changed it later{advice}")))
        }
        _ => Err(outdated("it is not what this run left there".into())),
    }
}

/// The package before or after a change, if there is one.
fn side<'a>(body: &'a PlanBody, change: &LinkChange, is_before: bool) -> Option<&'a Package> {
    let tree = match is_before {
        true => &change.before,
        false => &change.after,
    };
    body.package(&change.name, tree.as_ref()?)
}

fn outdated(message: String) -> Error {
    Error::new(ErrorCode::OutdatedPlan, message)
}

/// The names that have to be looked at besides those of the run.
pub(crate) fn recorded_in(folder: &str, record: &OwnerRecord) -> Option<LinkName> {
    let name = record.path.strip_prefix(folder)?.strip_prefix('/')?;
    name.parse().ok()
}
