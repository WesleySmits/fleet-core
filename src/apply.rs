//! Carries out a stored plan, or undoes what was done of it. `docs/apply.md`
//! says what a user can rely on. Every step is written down before it is taken.

mod recover;

use std::collections::BTreeSet;
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;
use serde::{Deserialize, Serialize};

use crate::contract::encode;
use crate::error::{Error, ErrorCode};
use crate::inspect::{report, untold};
use crate::kept::Swap;
use crate::link::{self, Failed};
use crate::measure::clock;
use crate::model::{
    Action, Actor, ChangeState, Digest, Direction, Event, Folder, Grant, History, Identity,
    IntactLink, Kept, LeftAlone, LinkChange, Millis, Observed, OwnerRecord, Package, Plan,
    PlanAction, Prepared, Request, Resource, Run, RunId, RunState, Side, StateChange, Step,
    TakeOver, authorize, kept_path, link_to, release_path,
};
use crate::plan::{
    Answer, IDENTITY, Outcome, observe, open_folder, owner_path, plan_path, read_identity,
    read_owner, read_plan, real_root, settled,
};
use crate::remote::{Done, Finished};
use crate::rollback;
use crate::store::{ADVICE, Journal, Lock, STORE_LOCK, Store, compare_theirs, sync};

pub use recover::reconcile;

/// Whether this call did something. The journal says how it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Applied {
    Now,
    /// The run was finished before. This wrote nothing.
    Before,
}

/// The run stopped without a final state. Nothing more may be done in this
/// process: what is on disk is not certain any more.
#[derive(Debug)]
struct Stopped(Error);

/// What has to hold before somebody is asked, and again under the lock. `None`
/// if the run was finished before.
pub fn ready(store: &Store, run: &RunId, now: Millis) -> Result<Option<(Plan, Identity)>, Error> {
    if let Some(history) = store.read_run(run)? {
        if history.run().state.is_final() {
            return Ok(None);
        }
        let message =
            format!("run {run} was started and is not finished; run 'fleet reconcile {run}'");
        return Err(Error::new(ErrorCode::UnsettledRun, message));
    }
    let (plan, identity) = stored(store, run, now)?;
    plan.valid_until(now)?;
    settled(store)?;
    Ok(Some((plan, identity)))
}

/// The plan of a run and the installation that made it. If the run has started,
/// it has to be the plan that was approved.
pub fn stored(store: &Store, run: &RunId, now: Millis) -> Result<(Plan, Identity), Error> {
    let history = store.read_run(run)?;
    let gone = |path: &str| {
        let message = format!("{} is gone, and run {run} needs it", store.at(path));
        match &history {
            None => Error::new(ErrorCode::UnknownRun, message),
            Some(_) => Error::new(ErrorCode::DamagedPlan, message + ADVICE),
        }
    };
    let path = plan_path(run);
    let identity = read_identity(store)?.ok_or_else(|| gone(IDENTITY))?;
    let plan = read_plan(store, run, &identity, now)?.ok_or_else(|| gone(&path))?;
    if history.is_some_and(|history| history.run().plan != plan.digest) {
        let message = format!("the plan of run {run} is not the one that was approved");
        let error = Error::new(ErrorCode::DamagedPlan, message);
        return Err(store.name_file(&path, error));
    }
    Ok((plan, identity))
}

/// Carries out a run as `actor`, who has this grant. It needs no terminal: the
/// grant is the approval. `root` is the state folder that `store` has open.
///
/// After `Ok` the run has a final state, or `unknown` if a part could not be
/// undone. `OutcomeUnknown` means that it stopped halfway. After any other
/// error it was not started.
pub fn apply(
    store: &Store,
    root: &Path,
    run: &RunId,
    grant: &Grant,
    actor: &Actor,
    clock: impl Fn() -> Millis,
) -> Result<Applied, Error> {
    let lock = store.lock(STORE_LOCK)?;
    // Somebody may have taken minutes to answer. All of it is checked again.
    let now = clock();
    let Some((plan, identity)) = ready(store, run, now)? else {
        return Ok(Applied::Before);
    };
    let body = &plan.body;
    let folder = lock_folder(&plan, root, |found| *found == body.folder)?;
    for change in &body.changes {
        let resource = Resource {
            owner: identity.owner.clone(),
            target: identity.target(),
            path: body.folder.at(&change.name),
        };
        let request = Request {
            run,
            plan: &plan.digest,
            actor,
            action: action(&body.action),
            resource: &resource,
        };
        authorize(grant, &request, now)?;
    }
    let stopped = |Stopped(e)| {
        let message = format!(
            "run {run} stopped before it was finished, and 'fleet inspect {run}' tells how far it \
             came. Then run 'fleet reconcile {run}': {e}"
        );
        Error::new(ErrorCode::OutcomeUnknown, message)
    };
    let started = Run {
        id: run.clone(),
        plan: plan.digest.clone(),
        owner: identity.owner.clone(),
        target: identity.target(),
        actor: actor.clone(),
        state: RunState::Authorized,
        changed_at_ms: now,
    };
    // The process that stored the plan may have died before this. A journal
    // without its plan would say nothing about what to undo.
    store.flush("plans")?;
    let journal = Journal::start(store, &lock, started).map_err(|e| {
        // The first record can be there although the last flush failed.
        match store.read_run(run) {
            Ok(None) => e,
            _ => stopped(Stopped(e)),
        }
    })?;
    let mut work = Work {
        store,
        lock: &lock,
        root,
        plan: &plan,
        identity: &identity,
        found: body.folder.clone(),
        journal,
        clock: &clock,
    };
    match folder {
        Ok((_, folder)) => work.carry_out(&folder),
        Err(reason) => work.abandon(reason, Vec::new()),
    }
    .map_err(stopped)?;
    Ok(Applied::Now)
}

/// What a grant for this plan has to allow.
pub fn action(action: &PlanAction) -> Action {
    match action {
        PlanAction::Install | PlanAction::Remove => Action::Apply,
        PlanAction::Rollback { .. } => Action::Rollback,
    }
}

/// The permission of the owner for exactly this plan. Make it only after the owner
/// said so: by typing `yes`, by what is in the configuration, or by asking to undo
/// something. `now` is on the clock of the computer that will carry it out.
pub fn granted(plan: &Plan, now: Millis) -> Result<Grant, Error> {
    let body = &plan.body;
    let person = Actor::person(&body.owner)?;
    Ok(Grant {
        run: plan.run.clone(),
        plan: plan.digest.clone(),
        owner: body.owner.clone(),
        target: body.target.clone(),
        actions: BTreeSet::from([action(&body.action)]),
        granted_to: person.clone(),
        granted_by: person,
        granted_at_ms: now,
        expires_at_ms: plan.valid_until(now)?,
    })
}

/// Carries out the plan in this answer, if there is one, on this computer and
/// without a question.
pub fn carry_out(store: &Store, root: &Path, answer: Answer) -> Result<Finished, Error> {
    let Outcome::Planned(plan) = &answer.outcome else {
        return Ok(Finished::Not(answer));
    };
    let (run, grant) = (&plan.run, granted(plan, clock())?);
    let applied = apply(store, root, run, &grant, &grant.granted_to, clock)?;
    let (plan, report) = report(store, run).map_err(|e| untold(run, &e))?;
    Ok(Finished::Run(Box::new(Done {
        applied,
        plan,
        report,
    })))
}

/// The skills folder of the plan, for this process alone as long as it is open:
/// another state folder can be used for the same skills folder. The inner error
/// says why it is not the folder that the plan is about.
fn lock_folder(
    plan: &Plan,
    root: &Path,
    is_right: impl Fn(&Folder) -> bool,
) -> Result<Result<(Folder, OwnedFd), Error>, Error> {
    let (found, folder) = match open_folder(&plan.body.folder.path, &real_root(root)?) {
        Ok((found, folder)) if is_right(&found) => (found, folder),
        Ok(_) => return Ok(Err(outdated("the folder was replaced"))),
        Err(reason) => return Ok(Err(reason)),
    };
    match flock(&folder, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Ok((found, folder))),
        Err(Errno::WOULDBLOCK) => {
            let message = "another Fleet process is changing this folder; try again later";
            Err(Error::new(ErrorCode::Busy, message))
        }
        Err(e) => Err(failed("the folder cannot be locked", e)),
    }
}

/// Where a link is for a moment while change `number` of a run is made.
pub fn temporary_name(run: &RunId, number: u32) -> String {
    format!(".fleet-{run}-{number}")
}

/// The two links that a run makes and removes to try the file system.
pub fn probe_names(run: &RunId) -> [String; 2] {
    ["a", "b"].map(|letter| format!(".fleet-{run}-{letter}"))
}

/// A started run, for whoever holds both locks.
struct Work<'a> {
    store: &'a Store,
    lock: &'a Lock,
    root: &'a Path,
    plan: &'a Plan,
    identity: &'a Identity,
    /// The skills folder as it is now. After a restart, or after a backup was put
    /// back, its device or inode can be another one than in the plan.
    found: Folder,
    journal: Journal<'a>,
    clock: &'a dyn Fn() -> Millis,
}

impl<'a> Work<'a> {
    fn carry_out(&mut self, folder: &OwnedFd) -> Result<(), Stopped> {
        let previous = match self.compare_before(folder) {
            Ok(previous) => previous,
            Err((reason, left)) => return self.abandon(reason, left),
        };
        if let Err(reason) = self.prepare() {
            return self.abandon(reason, Vec::new());
        }
        self.enter(StateChange {
            prepared: Some(Prepared {
                previous: previous.clone(),
            }),
            ..StateChange::to(RunState::Prepared)
        })?;
        // Importing can take long.
        match self.compare_before(folder) {
            Ok(now) if now == previous => {}
            Ok(_) => {
                let reason = outdated("another run changed a link meanwhile");
                return self.abandon(reason, Vec::new());
            }
            Err((reason, left)) => return self.abandon(reason, left),
        }
        let names = probe_names(&self.plan.run);
        if let Err(reason) = link::probe(folder, [&names[0], &names[1]]) {
            let left = names.iter().filter(|name| !is_free(folder, name));
            let left = left.map(|name| self.path(name)).collect();
            return self.abandon(reason, left);
        }
        self.enter(StateChange::to(RunState::Switching))?;
        for (number, change) in self.changes() {
            if let Err(failed) = self.step(folder, number, change, Direction::Forward)? {
                return self.undo(folder, failed);
            }
        }
        self.enter(StateChange::to(RunState::Verifying))?;
        self.finish(folder)
    }

    /// From `verifying`: reads everything back, writes down who manages it and
    /// commits. Undoes everything if something is not as it should be.
    fn finish(&mut self, folder: &OwnedFd) -> Result<(), Stopped> {
        let verified = self.compare(folder, Direction::Forward);
        let verified = verified.map_err(|(reason, _)| reason);
        if let Err(reason) = verified.and_then(|_| self.write_owners()) {
            let is_stuck = false;
            return self.undo(folder, Failed { reason, is_stuck });
        }
        self.settle(StateChange::to(RunState::Committed))
    }

    /// Makes sure that everything the new links lead to is complete.
    fn prepare(&self) -> Result<(), Error> {
        for (_, change) in self.changes() {
            let Some(tree) = &change.after else {
                continue;
            };
            let package = self.package(change, tree)?;
            self.build(tree, package)
                .map_err(|e| Error::new(e.code, format!("{}: {e}", package.name)))?;
            if let Some(kept) = change.takes() {
                self.store.make_kept(self.keeper(kept))?;
            }
        }
        Ok(())
    }

    fn build(&self, tree: &Digest, package: &Package) -> Result<(), Error> {
        // Going back must also work when the sources are gone.
        if !self.store.missing_for(package)?.is_empty() {
            let Some(sources) = &self.plan.sources else {
                let message = "some of its files were not sent to this computer";
                return Err(Error::new(ErrorCode::MissingObject, message));
            };
            self.store.import_package(Path::new(sources), package)?;
        }
        // This also finishes or refuses a release that is there.
        let run = &self.plan.run;
        self.store
            .build_release(self.lock, run, tree, &package.files)
    }

    /// What has to hold before the first change, with the runs that made the
    /// links.
    fn compare_before(&self, folder: &OwnedFd) -> Result<Vec<Option<RunId>>, (Error, Vec<String>)> {
        let previous = self.compare(folder, Direction::Back)?;
        rollback::check(self.store, self.root, self.plan, self.identity)?;
        Ok(previous)
    }

    /// Looks whether every link is as before the changes (`Back`) or as after them
    /// (`Forward`), whether those that have to stay are still there, and whether
    /// all their releases are intact. Before, the rules are those of planning, and
    /// this gives the runs that made the links. An error comes with the paths of
    /// all links that are not as they should be.
    fn compare(
        &self,
        folder: &OwnedFd,
        side: Direction,
    ) -> Result<Vec<Option<RunId>>, (Error, Vec<String>)> {
        let body = &self.plan.body;
        let changes = body.changes.iter().map(|change| match side {
            Direction::Forward => (&change.name, change.after.as_ref(), Some(change)),
            Direction::Back => (&change.name, change.before.as_ref(), Some(change)),
        });
        let relies_on = body.relies_on.iter();
        let relies_on = relies_on.map(|link| (&link.name, Some(&link.tree), None));
        let expected: Vec<_> = changes.chain(relies_on).collect();
        // What is about to be taken over has to be the same as what comes there.
        let coming = |change: &LinkChange| {
            let tree = change.after.as_ref().filter(|_| change.takes().is_some())?;
            body.package(&change.name, tree)
        };
        let names = expected.iter().map(|(name, _, changed)| {
            let changed = changed.filter(|_| side == Direction::Back);
            ((*name).clone(), changed.and_then(coming))
        });
        let (names, may) = (names.collect::<Vec<_>>(), TakeOver::Links);
        let observed = observe(Some(self.store), self.root, &body.folder.path, &names, may)
            .map_err(|e| (e, Vec::new()))?;
        match &observed.folder {
            Err(refusal) => return Err((refusal.reason.clone(), Vec::new())),
            Ok(found) if *found != self.found || observed.releases != body.releases => {
                let reason = outdated("the folder with the links or the state folder was replaced");
                return Err((reason, Vec::new()));
            }
            Ok(_) => {}
        }
        let (mut previous, mut reasons, mut left) = (Vec::new(), Vec::new(), Vec::new());
        for (name, tree, changed) in expected {
            let differs = || outdated("it is not as it was when the plan was made");
            let foreign = changed.and_then(LinkChange::taken);
            let kept = changed.and_then(LinkChange::takes);
            let found = match (changed, side) {
                (Some(change), Direction::Forward) => {
                    self.check_changed(&observed, change).map(|()| None)
                }
                _ if foreign.is_some() => match observed.foreign(name, self.identity) {
                    Ok(found) if found != foreign => Err(differs()),
                    found => found.map(|_| None),
                },
                _ if kept.is_some() => match observed.same(name, self.identity) {
                    Ok(found) if found != kept.map(|kept| kept.inode) => Err(differs()),
                    found => found.map(|_| None),
                },
                _ => observed.managed(name, self.identity).and_then(|record| {
                    if record.map(|r| &r.package.tree) != tree {
                        return Err(differs());
                    }
                    Ok(record.map(|r| r.run.clone()))
                }),
            };
            // The state folder can have moved. Then the links lead nowhere, while
            // this process still has it open.
            let found = found.and_then(|run| match tree {
                Some(tree) if !self.store.is_reached(tree, folder, name)? => Err(outdated(
                    "it does not lead to the release that Fleet checked",
                )),
                _ => Ok(run),
            });
            match found {
                Ok(run) => previous.push(run),
                Err(reason) => {
                    // Afterwards an undo follows, and that says where it ends up.
                    let reason = match (changed, side) {
                        (Some(change), Direction::Back) => self.name_kept(change, reason),
                        _ => reason,
                    };
                    let path = self.path(name.as_str());
                    reasons.push(Error::new(reason.code, format!("{path}: {reason}")));
                    left.push(path);
                }
            }
        }
        if !reasons.is_empty() {
            return Err((reasons.remove(0), left));
        }
        previous.truncate(body.changes.len());
        Ok(previous)
    }

    /// Whether this link was changed, and the releases on both sides are intact.
    /// The records of owners say nothing about it yet.
    fn check_changed(&self, observed: &Observed, change: &LinkChange) -> Result<(), Error> {
        let [_, after] = self.ends(change);
        if !observed.links[&change.name].place.is(&after) {
            let message = "it is not what this run left there";
            return Err(Error::new(ErrorCode::NotManaged, message));
        }
        if self.kept_at(change)?.is_none() && change.takes().is_some() {
            let message = "what was there before is not in the state folder any more";
            return Err(Error::new(ErrorCode::NotManaged, message));
        }
        if let Some(tree) = &change.before {
            self.check_release(change, tree)?;
        }
        if let Some(tree) = &change.after {
            let files = &self.package(change, tree)?.files;
            self.store.verify_release(tree, files)?;
        }
        Ok(())
    }

    /// Makes or undoes one change, and writes that down before and after.
    fn step(
        &mut self,
        folder: &OwnedFd,
        number: u32,
        change: &LinkChange,
        direction: Direction,
    ) -> Result<Result<(), Failed>, Stopped> {
        let step = Step {
            change: number,
            direction,
        };
        self.write(Event::Intent(step))?;
        let made = self.make(folder, step, change)?;
        if made.is_ok() {
            self.write(Event::Done(step))?;
        }
        Ok(made)
    }

    /// Takes one step that was announced. A release with an edited file is not
    /// taken out of sight, not even to undo a change.
    fn make(
        &self,
        folder: &OwnedFd,
        step: Step,
        change: &LinkChange,
    ) -> Result<Result<(), Failed>, Stopped> {
        if let (Some(tree), _) = sides(change, step.direction)
            && let Err(reason) = self.check_release(change, tree)
        {
            let is_stuck = false;
            return Ok(Err(Failed { reason, is_stuck }));
        }
        if let Some(kept) = &change.kept {
            return self.swap(folder, change, kept, |swap| match takes(change, step) {
                true => swap.take(|| self.check_taken(swap, change, step)),
                false => swap.give(),
            });
        }
        let name = change.name.as_str();
        let spare = temporary_name(&self.plan.run, step.change);
        let (from, to) = self.sides(change, step.direction);
        let made = link::change(folder, name, &spare, from.as_deref(), to.as_deref());
        // Also after a failure, because names can have moved and come back.
        flush(folder)?;
        Ok(made)
    }

    /// Works on both places of a folder or file of the user, and flushes them.
    fn swap<T>(
        &self,
        folder: &OwnedFd,
        change: &LinkChange,
        kept: &Kept,
        work: impl FnOnce(&Swap) -> Result<T, Failed>,
    ) -> Result<Result<T, Failed>, Stopped> {
        let ours = self.ends(change).into_iter().find_map(|side| match side {
            Side::Link(text) => Some(text),
            _ => None,
        });
        let place = self.store.kept(self.keeper(kept)).map_err(Stopped)?;
        let (Some(link), Some(place)) = (ours, place) else {
            let message = format!("the folder {} is gone", self.kept_path(change, kept));
            let reason = Error::new(ErrorCode::NotManaged, message);
            let is_stuck = true;
            return Ok(Err(Failed { reason, is_stuck }));
        };
        let done = work(&Swap {
            dir: folder,
            name: change.name.as_str(),
            kept: &place,
            inode: kept.inode,
            link: &link,
        });
        flush(folder)?;
        flush(&place)?;
        Ok(done.map_err(|failed| Failed {
            reason: self.name_kept(change, failed.reason),
            ..failed
        }))
    }

    /// Adds where the folder or file of the user is, if it is in the state folder.
    fn name_kept(&self, change: &LinkChange, reason: Error) -> Error {
        let is_there = |kept: &&Kept| {
            let run = self.keeper(kept);
            rollback::is_kept(self.store, run, &change.name, kept.inode) == Ok(true)
        };
        let Some(kept) = change.kept.as_ref().filter(is_there) else {
            return reason;
        };
        let path = self.kept_path(change, kept);
        let message = format!("{reason}; what was there before stays in {path}");
        Error::new(reason.code, message)
    }

    /// Whether what was moved to the state folder is what had to be. Between the last
    /// look and the move somebody can have changed it.
    fn check_taken(&self, swap: &Swap, change: &LinkChange, step: Step) -> Result<(), Error> {
        // After it was given back it can be edited. It is still the same folder or file.
        if let (Direction::Forward, Some(tree)) = (step.direction, &change.after) {
            compare_theirs(swap.kept, &change.name, self.package(change, tree)?, false)?;
        }
        match link::has(swap.kept, swap.name, &Side::Kept(swap.inode)) {
            Ok(true) => Ok(()),
            Ok(false) => Err(outdated("another one got its name")),
            Err(e) => Err(failed("it cannot be read", e)),
        }
    }

    /// The run that keeps what was taken over.
    fn keeper<'k>(&'k self, kept: &'k Kept) -> &'k RunId {
        kept.run.as_ref().unwrap_or(&self.plan.run)
    }

    fn kept_path(&self, change: &LinkChange, kept: &Kept) -> String {
        kept_path(&self.plan.body.releases, self.keeper(kept), &change.name)
    }

    /// Where the folder or file is that this change took over, if it is still there.
    fn kept_at(&self, change: &LinkChange) -> Result<Option<String>, Error> {
        let Some(kept) = change.takes() else {
            return Ok(None);
        };
        let run = self.keeper(kept);
        let is_there = rollback::is_kept(self.store, run, &change.name, kept.inode)?;
        Ok(is_there.then(|| self.kept_path(change, kept)))
    }

    /// Undoes everything that is done, in reverse, and gives the run its final
    /// state. What cannot be undone does not stop the rest. `failed` says why
    /// the run cannot go on, and whether that left something halfway.
    ///
    /// This skips a change that was announced and not confirmed. Recovery has to
    /// find out about it first.
    fn undo(&mut self, folder: &OwnedFd, failed: Failed) -> Result<(), Stopped> {
        let mut reason = unless_lost(failed.reason)?;
        // Why something was not put back.
        let mut stuck: Vec<ErrorCode> = Vec::new();
        stuck.extend(failed.is_stuck.then_some(reason.code));
        for (number, change) in self.changes().into_iter().rev() {
            let undone = match self.history().change(number) {
                ChangeState::Done => self.step(folder, number, change, Direction::Back)?,
                // By an earlier process.
                ChangeState::UndoIntended => self.undo_again(folder, number, change)?,
                _ => continue,
            };
            if let Err(failed) = undone {
                let (path, why) = (self.path(change.name.as_str()), failed.reason);
                let message = format!("{reason}; {path} was not put back: {why}");
                reason = Error::new(reason.code, message);
                stuck.push(why.code);
            }
        }
        self.correct_owners(folder, failed.is_stuck)?;

        let edited = self.edited();
        let mut left = Vec::new();
        for (number, change) in self.changes() {
            let is_undone = self.history().change(number) == ChangeState::Undone;
            let name = change.name.as_str();
            let [before, _] = self.ends(change);
            left.extend(self.kept_at(change).ok().flatten());
            match link::has(folder, name, &before) {
                Ok(true) => {}
                other => {
                    left.push(self.path(name));
                    let why = other.map_or(ErrorCode::Internal, |_| ErrorCode::NotManaged);
                    stuck.extend(is_undone.then_some(why));
                }
            }
            let spare = temporary_name(&self.plan.run, number);
            if !is_free(folder, &spare) {
                left.push(self.path(&spare));
            }
            // An edit after the last look, in a release without a link now.
            let after = change.after.as_ref().map(|tree| self.release(tree));
            let is_edited = after.is_some_and(|release| edited.contains(&release));
            stuck.extend((is_undone && is_edited).then_some(ErrorCode::ModifiedRelease));
        }
        for link in &self.plan.body.relies_on {
            let name = link.name.as_str();
            let text = link_to(&self.plan.body.releases, &link.name, &link.tree);
            let is_intact = link::holds(folder, name, Some(&text)) == Ok(true)
                && self.store.is_reached(&link.tree, folder, &link.name) == Ok(true)
                && self.required(link).is_some()
                && !edited.contains(&self.release(&link.tree));
            left.extend((!is_intact).then(|| self.path(name)));
        }
        left.extend(edited);
        let is_users = |code| matches!(code, ErrorCode::NotManaged | ErrorCode::ModifiedRelease);
        let was_done = |c: &ChangeState| *c != ChangeState::Intended;
        let state = if !stuck.iter().all(|code| is_users(*code)) {
            RunState::Unknown
        } else if !stuck.is_empty() {
            RunState::Conflict
        } else if self.history().changes().iter().any(was_done) {
            RunState::RolledBack
        } else {
            RunState::Abandoned
        };
        if state == RunState::Unknown && self.history().run().state == state {
            // Nothing new to write down.
            return Err(Stopped(reason));
        }
        self.settle(StateChange {
            reason: Some(reason),
            left_alone: LeftAlone::new(left),
            ..StateChange::to(state)
        })
    }

    /// Ends a run that has not changed any link.
    fn abandon(&mut self, reason: Error, mut left: Vec<String>) -> Result<(), Stopped> {
        left.extend(self.edited());
        self.settle(StateChange {
            reason: Some(unless_lost(reason)?),
            left_alone: LeftAlone::new(left),
            ..StateChange::to(RunState::Abandoned)
        })
    }

    fn write_owners(&self) -> Result<(), Error> {
        for (_, change) in self.changes() {
            self.write_owner(change, &change.after, &self.plan.run)?;
        }
        Ok(())
    }

    /// After an undo, makes the records say what this run left: the old release
    /// where a link was put back, and the new one where it could not be.
    fn correct_owners(&self, folder: &OwnedFd, is_stuck: bool) -> Result<(), Stopped> {
        let previous = self.history().prepared().map(|p| p.previous.clone());
        for ((number, change), previous) in
            self.changes().into_iter().zip(previous.unwrap_or_default())
        {
            let name = change.name.as_str();
            let state = self.history().change(number);
            let [old, new] = self.ends(change);
            let is_new = || new != Side::Nothing && link::has(folder, name, &new) == Ok(true);
            let is_old = || link::has(folder, name, &old);
            let was_written = || match read_owner(self.store, &self.path(name)) {
                Ok(Some(record)) => record.run == self.plan.run,
                // Without a new link, this run removed it.
                Ok(None) => change.after.is_none(),
                Err(_) => false,
            };
            let written = match state {
                // Without `undone` if somebody else made it as it was, or if a change
                // that seemed to fail was taken back.
                ChangeState::Undone | ChangeState::UndoIntended | ChangeState::Intended
                    if (state == ChangeState::Undone || is_old() == Ok(true)) && was_written() =>
                {
                    let run = previous.as_ref().unwrap_or(&self.plan.run);
                    self.write_owner(change, &change.before, run)
                }
                // `Intended` if it was made, but what it replaced is in the way.
                ChangeState::UndoIntended | ChangeState::Intended
                    if (is_stuck || state == ChangeState::UndoIntended) && is_new() =>
                {
                    self.write_owner(change, &change.after, &self.plan.run)
                }
                _ => Ok(()),
            };
            written.map_err(Stopped)?;
        }
        Ok(())
    }

    fn write_owner(
        &self,
        change: &LinkChange,
        tree: &Option<Digest>,
        run: &RunId,
    ) -> Result<(), Error> {
        let path = self.path(change.name.as_str());
        let place = owner_path(&path);
        let Some(tree) = tree else {
            return self.store.remove(&place);
        };
        let record = OwnerRecord {
            path,
            owner: self.identity.owner.clone(),
            target: self.identity.target(),
            run: run.clone(),
            package: self.package(change, tree)?.clone(),
        };
        self.store.replace(&place, &encode(&record)?)
    }

    /// An error if a file in it was edited. One that is gone has no edits.
    fn check_release(&self, change: &LinkChange, tree: &Digest) -> Result<(), Error> {
        self.check_package(self.package(change, tree)?)
    }

    fn check_package(&self, package: &Package) -> Result<(), Error> {
        match self.store.verify_release(&package.tree, &package.files) {
            Err(e) if e.code == ErrorCode::MissingRelease => Ok(()),
            result => result,
        }
    }

    /// What a link that has to stay leads to. The plan does not say what is in it,
    /// but the record of the link does.
    fn required(&self, link: &IntactLink) -> Option<Package> {
        let record = read_owner(self.store, &self.path(link.name.as_str()));
        let package = record.ok()??.package;
        (package.tree == link.tree).then_some(package)
    }

    /// The releases of this plan in which somebody changed something.
    fn edited(&self) -> Vec<String> {
        let mut edited = Vec::new();
        for change in &self.plan.body.changes {
            for tree in [&change.before, &change.after].into_iter().flatten() {
                let is_edited = self.check_release(change, tree).is_err();
                edited.extend(is_edited.then(|| self.release(tree)));
            }
        }
        for package in self
            .plan
            .body
            .relies_on
            .iter()
            .filter_map(|l| self.required(l))
        {
            let is_edited = self.check_package(&package).is_err();
            edited.extend(is_edited.then(|| self.release(&package.tree)));
        }
        edited
    }

    fn package(&self, change: &LinkChange, tree: &Digest) -> Result<&Package, Error> {
        self.plan.body.package(&change.name, tree).ok_or_else(|| {
            let message = format!("the plan does not say what is in {tree}");
            Error::new(ErrorCode::DamagedPlan, message)
        })
    }

    /// The changes with their numbers in the journal.
    fn changes(&self) -> Vec<(u32, &'a LinkChange)> {
        (1..).zip(&self.plan.body.changes).collect()
    }

    fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.plan.body.folder.path)
    }

    /// What has the name before and after this change.
    fn ends(&self, change: &LinkChange) -> [Side; 2] {
        change.sides(&self.plan.body.releases)
    }

    /// The same for one step that only links take part in: the texts of what it starts
    /// from and what it makes.
    fn sides(&self, change: &LinkChange, step: Direction) -> (Option<String>, Option<String>) {
        let [before, after] = self.ends(change).map(|side| match side {
            Side::Link(text) => Some(text),
            _ => None,
        });
        match step {
            Direction::Forward => (before, after),
            Direction::Back => (after, before),
        }
    }

    fn release(&self, tree: &Digest) -> String {
        release_path(&self.plan.body.releases, tree)
    }

    fn history(&self) -> &History {
        self.journal.history()
    }

    fn enter(&mut self, change: StateChange) -> Result<(), Stopped> {
        self.write(Event::State(change))
    }

    /// The last state. Work in progress that cannot be removed harms nobody.
    fn settle(&mut self, change: StateChange) -> Result<(), Stopped> {
        let _ = self.store.remove_staging(self.lock, &self.plan.run);
        let is_final = change.state.is_final();
        self.enter(change)?;
        // Not before that: as long as the run is open, it can still need an empty folder.
        for (_, change) in self.changes() {
            if let (Some(kept), true) = (&change.kept, is_final) {
                self.store.drop_kept(self.keeper(kept));
            }
        }
        Ok(())
    }

    /// Without the record, the step that it announces is not taken.
    fn write(&mut self, event: Event) -> Result<(), Stopped> {
        self.journal.append(event, (self.clock)()).map_err(Stopped)
    }
}

/// What a step starts from and what it makes.
fn sides(change: &LinkChange, direction: Direction) -> (&Option<Digest>, &Option<Digest>) {
    match direction {
        Direction::Forward => (&change.before, &change.after),
        Direction::Back => (&change.after, &change.before),
    }
}

/// Whether this step brings a folder or file of the user to the state folder.
fn takes(change: &LinkChange, step: Step) -> bool {
    change.takes().is_some() == (step.direction == Direction::Forward)
}

fn flush(folder: &OwnedFd) -> Result<(), Stopped> {
    sync(folder).map_err(|e| Stopped(failed("the folder cannot be flushed", e)))
}

/// After a flush that failed, only another process may go on.
fn unless_lost(reason: Error) -> Result<Error, Stopped> {
    match reason.code {
        ErrorCode::NotDurable => Err(Stopped(reason)),
        _ => Ok(reason),
    }
}

fn is_free(folder: &OwnedFd, name: &str) -> bool {
    link::holds(folder, name, None) == Ok(true)
}

fn outdated(why: &str) -> Error {
    Error::new(ErrorCode::OutdatedPlan, why)
}

fn failed(what: &str, e: Errno) -> Error {
    Error::new(ErrorCode::Internal, format!("{what}: {e}"))
}
