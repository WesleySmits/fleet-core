//! Makes a plan that puts back what a committed run changed. `model` decides
//! whether that can be done.

pub mod review;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use rustix::fs::{AtFlags, FileType, statat};

use crate::apply::stored;
use crate::contract::{decode, encode};
use crate::error::{Error, ErrorCode};
use crate::link;
use crate::model::{
    Decision, Digest, Identity, LinkName, Maker, Millis, Observed, OwnerRecord, Package,
    PackageName, Plan, PlanAction, ProductId, RunId, RunState, Side, TakeOver, decide_removal,
    kept_path, recorded_in, reverse,
};
use crate::plan::{Answer, Outcome, keep, observe, random, settled};
use crate::store::{ADVICE, Store, unfinished};

/// Makes and stores a plan that undoes this run, if that can be done.
/// [`apply`](crate::apply::apply) checks all of this again.
pub fn propose(
    store: &Store,
    root: &Path,
    run: &RunId,
    clock: impl FnOnce() -> Millis,
) -> Result<Answer, Error> {
    let (done, decision) = decide(store, root, run)?;
    let outcome = match decision {
        Decision::Unchanged(installed_as) => Outcome::Unchanged(installed_as),
        Decision::Refused(refusals) => Outcome::Refused(refusals),
        Decision::Change(body) => {
            let new = RunId::from_random(random()?);
            Outcome::Planned(Box::new(Plan::new(new, clock(), done.sources, *body)?))
        }
    };
    let answer = Answer {
        target: done.body.target.id,
        product: done.body.product,
        skill: done.body.skill,
        outcome,
    };
    encode(&answer)?;
    if let Outcome::Planned(plan) = &answer.outcome {
        keep(store, plan)?;
    }
    Ok(answer)
}

/// The plan of this run, and what undoing it would change now. Stores nothing.
fn decide(store: &Store, root: &Path, run: &RunId) -> Result<(Plan, Decision), Error> {
    let nothing = |why: &str| {
        let message =
            format!("run {run} {why}. Only a run that ended as committed can be rolled back");
        Err(Error::new(ErrorCode::NothingToRollBack, message))
    };
    match store.read_run(run)?.map(|history| history.run().state) {
        Some(RunState::Committed) => {}
        Some(state) if !state.is_final() => return Err(unfinished(run)),
        Some(RunState::Conflict) => {
            let inspect =
                format!("ended as a conflict, and 'fleet inspect {run}' says what it left");
            return nothing(&inspect);
        }
        Some(_) => return nothing("changed nothing, or put it back itself"),
        None => return nothing("was not carried out here"),
    }
    settled(store)?;
    // A clock that was set back does not matter for a run that is finished.
    let (done, identity) = stored(store, run, Millis::MAX)?;
    let decision = look(store, root, &done, &identity)?;
    Ok((done, decision))
}

/// The answer about a run that was taken back, or that put everything back itself.
pub(crate) fn left_nothing(plan: &Plan, state: Option<RunState>) -> Option<Answer> {
    let is_nothing = matches!(state, Some(RunState::RolledBack | RunState::Abandoned));
    is_nothing.then(|| Answer {
        target: plan.body.target.id.clone(),
        product: plan.body.product.clone(),
        skill: plan.body.skill.clone(),
        outcome: Outcome::Unchanged(Vec::new()),
    })
}

/// An error if the yes was only to keep this run from starting, and it began since.
pub(crate) fn still_wanted(run: &RunId, not_started: &BTreeSet<RunId>) -> Result<(), Error> {
    if !not_started.contains(run) {
        return Ok(());
    }
    let message = format!(
        "run {run} had not started when somebody said yes, and it has now. Nobody said yes to \
         undoing it. Look again with --review"
    );
    Err(Error::new(ErrorCode::NotApproved, message))
}

/// An error, with the paths that it is about, if this is a rollback or a removal that
/// would not be planned like this now. Only under the lock does the answer last.
pub(crate) fn check(
    store: &Store,
    root: &Path,
    plan: &Plan,
    identity: &Identity,
) -> Result<(), (Error, Vec<String>)> {
    let body = &plan.body;
    let decision = match &body.action {
        PlanAction::Install => return Ok(()),
        PlanAction::Remove => {
            let (files, path) = ([&body.config, &body.lock], &body.folder.path);
            let store = Some(store);
            remove(
                store,
                root,
                path,
                identity,
                &body.product,
                &body.skill,
                files,
            )
        }
        PlanAction::Rollback { reverses } => stored(store, reverses, Millis::MAX)
            .and_then(|(done, _)| look(store, root, &done, identity)),
    };
    match decision.map_err(|e| (e, Vec::new()))? {
        Decision::Change(body) if *body == plan.body => Ok(()),
        Decision::Refused(refusals) => {
            let first = &refusals[0];
            let message = format!("{}: {}", first.path, first.reason);
            let reason = Error::new(first.reason.code, message);
            Err((reason, refusals.into_iter().map(|r| r.path).collect()))
        }
        _ => {
            let message = "something changed since this was planned";
            Err((Error::new(ErrorCode::OutdatedPlan, message), Vec::new()))
        }
    }
}

fn look(store: &Store, root: &Path, done: &Plan, identity: &Identity) -> Result<Decision, Error> {
    let body = &done.body;
    let packages = body.changes.iter().map(|change| {
        let before = change.before.as_ref();
        let before = before.and_then(|tree| body.package(&change.name, tree));
        (change.name.clone(), before)
    });
    let mut names: Vec<(LinkName, Option<&Package>)> = packages.collect();
    add_recorded(store, &body.folder.path, &mut names)?;
    let may = TakeOver::Links;
    let mut observed = observe(Some(store), root, &body.folder.path, &names, may)?;
    for change in &body.changes {
        if let (Some(kept), Some(link)) = (change.takes(), observed.links.get_mut(&change.name)) {
            let run = kept.run.as_ref().unwrap_or(&done.run);
            link.same = Some(
                is_kept(store, run, &change.name, kept.inode)?
                    .then_some(())
                    .ok_or_else(|| {
                        let path = kept_path(&observed.releases, run, &change.name);
                        // Some programs save a file by putting a new one in its place.
                        let message = match has_item(store, run, &change.name) {
                            true => format!(
                                "what is in {path} now is another file or folder than this run \
                                 took over; to have it back, remove the link of Fleet and move \
                                 it back yourself"
                            ),
                            false => {
                                format!("what this run took over is not in {path} any more")
                            }
                        };
                        Error::new(ErrorCode::NotManaged, message)
                    }),
            );
        }
    }
    let makers = makers(store, done, &observed);
    reverse(done, identity, &observed, &makers)
}

/// Whether what this run took over is still in the state folder.
pub(crate) fn is_kept(
    store: &Store,
    run: &RunId,
    name: &LinkName,
    inode: u64,
) -> Result<bool, Error> {
    let Some(kept) = store.kept(run)? else {
        return Ok(false);
    };
    link::has(&kept, name.as_str(), &Side::Kept(inode))
        .map_err(|e| Error::new(ErrorCode::Internal, format!("kept/{run}/{name}: {e}")))
}

/// Whether the state folder has a file or folder of this run under the name, whatever its
/// inode is now. Only for telling people.
fn has_item(store: &Store, run: &RunId, name: &LinkName) -> bool {
    let kept = store.kept(run).ok().flatten();
    let found = kept.map(|dir| statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW));
    let found = found.and_then(Result::ok);
    found.is_some_and(|stat| FileType::from_raw_mode(stat.st_mode) != FileType::Symlink)
}

/// The full paths of everything that is kept under this name, except what a run took from
/// another folder. This only tells people, so without a plan that says so it counts too.
fn still_kept(
    store: &Store,
    releases: &str,
    folder: &str,
    name: &LinkName,
) -> Result<Vec<String>, Error> {
    let runs = store
        .list("kept")?
        .into_iter()
        .filter_map(|run| run.parse().ok());
    let is_from_here = |run: &RunId| {
        let plan = stored(store, run, Millis::MAX);
        plan.map_or(true, |(plan, _)| plan.body.folder.path == folder)
    };
    let kept = runs.filter(|run| has_item(store, run, name) && is_from_here(run));
    Ok(kept.map(|run| kept_path(releases, &run, name)).collect())
}

/// What removing this skill would change. See [`decide_removal`].
pub(crate) fn remove(
    store: Option<&Store>,
    root: &Path,
    folder: &str,
    identity: &Identity,
    product: &ProductId,
    skill: &PackageName,
    files: [&Digest; 2],
) -> Result<Decision, Error> {
    let mut names = vec![(skill.link(), None)];
    // The records have the real path. Without one, there is a refusal below.
    let real = std::fs::canonicalize(folder).ok();
    let known = store.zip(real.as_deref().and_then(Path::to_str));
    if let Some((store, real)) = known {
        add_recorded(store, real, &mut names)?;
    }
    let observed = observe(store, root, folder, &names, TakeOver::Nothing)?;
    let kept =
        known.map(|(store, real)| still_kept(store, &observed.releases, real, &skill.link()));
    let kept = kept.transpose()?.unwrap_or_default();
    Ok(decide_removal(
        identity, product, skill, files, &observed, kept,
    ))
}

/// Every other link in this folder that Fleet has a record of.
fn add_recorded(
    store: &Store,
    folder: &str,
    names: &mut Vec<(LinkName, Option<&Package>)>,
) -> Result<(), Error> {
    for file in store.list("owners")? {
        let path = format!("owners/{file}");
        let Some(bytes) = store.read(&path)? else {
            continue;
        };
        // Without it, nobody can tell what else would be missed.
        let record: OwnerRecord = decode(&bytes).map_err(|e| {
            let message = format!("cannot use {}: {e}{ADVICE}", store.at(&path));
            Error::new(e.code, message)
        })?;
        let name = recorded_in(folder, &record);
        names.extend(
            name.filter(|name| names.iter().all(|n| n.0 != *name))
                .map(|n| (n, None)),
        );
    }
    Ok(())
}

/// Who made each link that this run changed and that has a record.
fn makers(
    store: &Store,
    done: &Plan,
    observed: &Observed,
) -> BTreeMap<LinkName, Result<Maker, Error>> {
    let mut seen = BTreeMap::new();
    let names = done.body.changes.iter().map(|change| &change.name);
    let makers = names.filter_map(|name| {
        let recorded = observed.links.get(name)?.recorded.as_ref().ok()?.as_ref()?;
        let last = &recorded.record.run;
        let maker = maker(store, &done.run, name, last, &mut seen);
        Some((name.clone(), maker))
    });
    makers.collect()
}

/// Goes back from the last run on a link, past every rollback, until it finds
/// `wanted` or a run that has to be undone before that one.
fn maker(
    store: &Store,
    wanted: &RunId,
    name: &LinkName,
    last: &RunId,
    seen: &mut BTreeMap<RunId, Result<Seen, Error>>,
) -> Result<Maker, Error> {
    let mut run = last.clone();
    let mut passed = BTreeSet::new();
    while run != *wanted {
        // Only damaged files can say that a run came before itself.
        if !passed.insert(run.clone()) {
            let message = format!("the journals of {run} and the runs before it contradict");
            return Err(Error::new(ErrorCode::DamagedJournal, message + ADVICE));
        }
        let found = seen.entry(run.clone()).or_insert_with(|| see(store, &run));
        let found = found.as_ref().map_err(Error::clone)?;
        let undone = found.undid.as_ref().filter(|undid| undid.run != *wanted);
        match undone.and_then(|undid| undid.previous.get(name)) {
            Some(previous) => run = previous.clone(),
            None => {
                let is_committed = found.is_committed;
                return Ok(Maker { run, is_committed });
            }
        }
    }
    let is_committed = true;
    Ok(Maker { run, is_committed })
}

struct Seen {
    is_committed: bool,
    undid: Option<Undid>,
}

/// The run that a committed rollback undid, and who had made the links before.
struct Undid {
    run: RunId,
    previous: BTreeMap<LinkName, RunId>,
}

fn see(store: &Store, run: &RunId) -> Result<Seen, Error> {
    let read = |run: &RunId| {
        let gone = || {
            let message = format!("the journal of run {run} is gone{ADVICE}");
            Error::new(ErrorCode::DamagedJournal, message)
        };
        let history = store.read_run(run)?.ok_or_else(gone)?;
        Ok::<_, Error>((history, stored(store, run, Millis::MAX)?.0))
    };
    let (history, plan) = read(run)?;
    let is_committed = history.run().state == RunState::Committed;
    let undid = match plan.body.action {
        PlanAction::Rollback { reverses } if is_committed => {
            let (history, plan) = read(&reverses)?;
            let previous = history.prepared().into_iter().flat_map(|p| &p.previous);
            let links = plan.body.changes.into_iter().zip(previous);
            let previous = links.filter_map(|(change, run)| Some((change.name, run.clone()?)));
            Some(Undid {
                run: reverses,
                previous: previous.collect(),
            })
        }
        _ => None,
    };
    Ok(Seen {
        is_committed,
        undid,
    })
}
