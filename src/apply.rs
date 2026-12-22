//! Carries out a stored plan, or undoes what was done of it. `docs/apply.md`
//! says what a user can rely on. Every step is written down before it is taken.

use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;

use crate::contract::encode;
use crate::error::{Error, ErrorCode};
use crate::link::{self, Failed};
use crate::model::{
    Action, Actor, ChangeState, Digest, Direction, Event, Grant, History, Identity, IntactLink,
    LeftAlone, LinkChange, Millis, Observed, OwnerRecord, Package, Place, Plan, PlanAction,
    Prepared, Request, Resource, ResourceKind, Run, RunId, RunState, StateChange, Step, authorize,
    release_path,
};
use crate::plan::{
    observe, open_folder, owner_path, read_identity, read_owner, read_plan, real_root, settled,
};
use crate::store::{Journal, Lock, STORE_LOCK, Store, sync};

/// Whether this call did something. The journal says how it ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    Now,
    /// The run was finished before. This wrote nothing.
    Before,
}

/// The run stopped without a final state. Nothing more may be done in this
/// process: what is on disk is not certain any more.
#[derive(Debug)]
pub struct Stopped(pub Error);

/// What has to hold before somebody is asked, and again under the lock. `None`
/// if the run was finished before.
pub fn ready(store: &Store, run: &RunId, now: Millis) -> Result<Option<(Plan, Identity)>, Error> {
    if let Some(history) = store.read_run(run)? {
        if history.run().state.is_final() {
            return Ok(None);
        }
        let message = format!("run {run} was started and is not finished; reconcile it");
        return Err(Error::new(ErrorCode::UnsettledRun, message));
    }
    let (plan, identity) = stored(store, run, now)?;
    plan.valid_until(now)?;
    settled(store)?;
    Ok(Some((plan, identity)))
}

/// The plan of a run and the installation that made it.
pub fn stored(store: &Store, run: &RunId, now: Millis) -> Result<(Plan, Identity), Error> {
    let unknown = |what| {
        Error::new(
            ErrorCode::UnknownRun,
            format!("{what} of run {run} is gone"),
        )
    };
    let identity = read_identity(store)?.ok_or_else(|| unknown("the installation"))?;
    let plan = read_plan(store, run, &identity, now)?.ok_or_else(|| unknown("the plan"))?;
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
    let folder = lock_folder(&plan, root)?;
    for change in &body.changes {
        let resource = Resource {
            owner: identity.owner.clone(),
            target: identity.target(),
            kind: ResourceKind::Skill,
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
             came: {e}"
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
        journal,
        clock: &clock,
    };
    match folder {
        Ok(folder) => work.carry_out(&folder),
        Err(reason) => work.abandon(reason, Vec::new()),
    }
    .map_err(stopped)?;
    Ok(Applied::Now)
}

/// What a grant for this plan has to allow.
pub fn action(action: &PlanAction) -> Action {
    match action {
        PlanAction::Install => Action::Apply,
        PlanAction::Rollback { .. } => Action::Rollback,
    }
}

/// The skills folder of the plan, for this process alone as long as it is open:
/// another state folder can be used for the same skills folder. The inner error
/// says why it is not the folder that the plan is about.
pub fn lock_folder(plan: &Plan, root: &Path) -> Result<Result<OwnedFd, Error>, Error> {
    let wanted = &plan.body.folder;
    let folder = match open_folder(&wanted.path, &real_root(root)?) {
        Ok((found, folder)) if found == *wanted => folder,
        Ok(_) => return Ok(Err(outdated("the skills folder was replaced"))),
        Err(reason) => return Ok(Err(reason)),
    };
    match flock(&folder, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Ok(folder)),
        Err(Errno::WOULDBLOCK) => {
            let message = "another Fleet process is changing the skills folder; try again later";
            Err(Error::new(ErrorCode::Busy, message))
        }
        Err(e) => Err(failed("the skills folder cannot be locked", e)),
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

/// A started run. Recovery makes one from [`Journal::resume`], while it holds
/// the same two locks, and can then call [`Work::undo`] and [`Work::finish`].
pub struct Work<'a> {
    pub store: &'a Store,
    pub lock: &'a Lock,
    pub root: &'a Path,
    pub plan: &'a Plan,
    pub identity: &'a Identity,
    pub journal: Journal<'a>,
    pub clock: &'a dyn Fn() -> Millis,
}

impl<'a> Work<'a> {
    fn carry_out(&mut self, folder: &OwnedFd) -> Result<(), Stopped> {
        let previous = match self.compare(folder, Direction::Back) {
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
        match self.compare(folder, Direction::Back) {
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
    pub fn finish(&mut self, folder: &OwnedFd) -> Result<(), Stopped> {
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
        }
        Ok(())
    }

    fn build(&self, tree: &Digest, package: &Package) -> Result<(), Error> {
        let found = self.store.verify_release(tree, &package.files);
        if found.is_err_and(|e| e.code == ErrorCode::MissingRelease) {
            let objects: Vec<_> = package.files.iter().map(|f| f.sha256.clone()).collect();
            // Going back must also work when the sources are gone.
            if !self.store.missing_objects(&objects)?.is_empty() {
                let sources = Path::new(&self.plan.sources);
                self.store.import_package(sources, package)?;
            }
        }
        // This also finishes or refuses a release that is there.
        let run = &self.plan.run;
        self.store
            .build_release(self.lock, run, tree, &package.files)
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
            Direction::Back => (&change.name, change.before.as_ref(), None),
        });
        let relies_on = body.relies_on.iter();
        let relies_on = relies_on.map(|link| (&link.name, Some(&link.tree), None));
        let expected: Vec<_> = changes.chain(relies_on).collect();
        let names: Vec<_> = expected.iter().map(|e| (e.0.clone(), None)).collect();
        let observed = observe(Some(self.store), self.root, &body.folder.path, &names)
            .map_err(|e| (e, Vec::new()))?;
        match &observed.folder {
            Err(refusal) => return Err((refusal.reason.clone(), Vec::new())),
            Ok(found) if *found != body.folder || observed.releases != body.releases => {
                let reason = outdated("the skills folder or the state folder was replaced");
                return Err((reason, Vec::new()));
            }
            Ok(_) => {}
        }
        let (mut previous, mut reasons, mut left) = (Vec::new(), Vec::new(), Vec::new());
        for (name, tree, changed) in expected {
            let found = match changed {
                Some(change) => self.check_changed(&observed, change).map(|()| None),
                None => observed.managed(name, self.identity).and_then(|record| {
                    if record.map(|r| &r.package.tree) != tree {
                        return Err(outdated("it is not as it was when the plan was made"));
                    }
                    Ok(record.map(|r| r.run.clone()))
                }),
            };
            // The state folder can have moved. Then the links lead nowhere, while
            // this process still has it open.
            let found = found.and_then(|run| match tree {
                Some(tree) if !self.store.is_reached(tree, folder, name.as_str())? => Err(
                    outdated("it does not lead to the release that Fleet checked"),
                ),
                _ => Ok(run),
            });
            match found {
                Ok(run) => previous.push(run),
                Err(reason) => {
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
        let place = self.link(&change.after).map_or(Place::Absent, Place::Link);
        if observed.links[&change.name].place != place {
            let message = "it is not what this run left there";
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

    /// Makes or undoes one change. A release with an edited file is not taken
    /// out of sight, not even to undo a change.
    fn step(
        &mut self,
        folder: &OwnedFd,
        number: u32,
        change: &LinkChange,
        direction: Direction,
    ) -> Result<Result<(), Failed>, Stopped> {
        let (from, to) = match direction {
            Direction::Forward => (&change.before, &change.after),
            Direction::Back => (&change.after, &change.before),
        };
        let step = Step {
            change: number,
            direction,
        };
        self.write(Event::Intent(step))?;
        if let Some(tree) = from
            && let Err(reason) = self.check_release(change, tree)
        {
            let is_stuck = false;
            return Ok(Err(Failed { reason, is_stuck }));
        }
        let name = change.name.as_str();
        let spare = temporary_name(&self.plan.run, number);
        let (from, to) = (self.link(from), self.link(to));
        let made = link::change(folder, name, &spare, from.as_deref(), to.as_deref());
        // Also after a failure, because names can have moved and come back.
        sync(folder).map_err(|e| Stopped(failed("the skills folder cannot be flushed", e)))?;
        if made.is_ok() {
            self.write(Event::Done(step))?;
        }
        Ok(made)
    }

    /// Undoes everything that is done, in reverse, and gives the run its final
    /// state. What cannot be undone does not stop the rest. `failed` says why
    /// the run cannot go on, and whether that left something halfway.
    ///
    /// Recovery first has to find out about a change that was only announced:
    /// this skips it.
    pub fn undo(&mut self, folder: &OwnedFd, failed: Failed) -> Result<(), Stopped> {
        let mut reason = unless_lost(failed.reason)?;
        // Why something was not put back.
        let mut stuck: Vec<ErrorCode> = Vec::new();
        stuck.extend(failed.is_stuck.then_some(reason.code));
        for (number, change) in self.changes().into_iter().rev() {
            if self.history().change(number) != ChangeState::Done {
                continue;
            }
            if let Err(failed) = self.step(folder, number, change, Direction::Back)? {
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
            match link::holds(folder, name, self.link(&change.before).as_deref()) {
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
            let is_edited = self
                .link(&change.after)
                .is_some_and(|l| edited.contains(&l));
            stuck.extend((is_undone && is_edited).then_some(ErrorCode::ModifiedRelease));
        }
        for link in &self.plan.body.relies_on {
            let (name, text) = (link.name.as_str(), self.release(&link.tree));
            let is_intact = link::holds(folder, name, Some(&text)) == Ok(true)
                && self.store.is_reached(&link.tree, folder, name) == Ok(true)
                && self.required(link).is_some()
                && !edited.contains(&text);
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
            let new = self.link(&change.after);
            let is_new = || new.is_some() && link::holds(folder, name, new.as_deref()) == Ok(true);
            let was_written = || match read_owner(self.store, &self.path(name)) {
                Ok(Some(record)) => record.run == self.plan.run,
                // Without a new link, this run removed it.
                Ok(None) => change.after.is_none(),
                Err(_) => false,
            };
            let written = match state {
                ChangeState::Undone if was_written() => {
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

    fn link(&self, tree: &Option<Digest>) -> Option<String> {
        tree.as_ref().map(|tree| self.release(tree))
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
        self.enter(change)
    }

    /// Without the record, the step that it announces is not taken.
    fn write(&mut self, event: Event) -> Result<(), Stopped> {
        self.journal.append(event, (self.clock)()).map_err(Stopped)
    }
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
