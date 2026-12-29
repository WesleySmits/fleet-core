//! Settles a run whose process is gone. It never makes a new change: it finds
//! out what happened and then finishes the bookkeeping or puts everything back.

use std::os::fd::OwnedFd;
use std::path::Path;

use super::{
    Applied, Stopped, Work, flush, is_free, lock_folder, probe_names, sides, stored, takes,
    temporary_name,
};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::kept::Swap;
use crate::link::{self, Failed};
use crate::model::{
    Actor, ChangeState, Cleanup, Direction, Event, Held, LinkChange, Millis, Proof, Run, RunId,
    RunState, StateChange, Step, settle, settle_kept,
};
use crate::plan::read_owner;
use crate::store::{ADVICE, Journal, Lock, STORE_LOCK, Store};

/// Gives a run its final state, without approval and also after its plan has
/// expired. A plan that was never carried out is taken back, so that it never
/// will be. `root` is the state folder that `store` has open.
///
/// `Busy` means that the run may still be going on. After `Ok` the run has a
/// final state, or `unknown` if a part could not be put back. `OutcomeUnknown`
/// means that it is still not finished. All of this can be
/// repeated, once what is in the way is solved.
pub fn reconcile(
    store: &Store,
    root: &Path,
    run: &RunId,
    clock: impl Fn() -> Millis,
) -> Result<Applied, Error> {
    let state = || -> Result<Option<RunState>, Error> {
        Ok(store.read_run(run)?.map(|history| history.run().state))
    };
    // A finished run needs no lock.
    if state()?.is_some_and(RunState::is_final) {
        return Ok(Applied::Before);
    }
    crash::point("before taking the lock");
    let lock = store.try_lock(STORE_LOCK).map_err(|e| {
        let message = format!("{e}. Run {run} may still be going on; try again later");
        Error::new(e.code, message)
    })?;
    let stopped = |Stopped(e)| {
        let message = format!(
            "run {run} is still not finished: {e}. When that is solved, run 'fleet reconcile \
             {run}' again"
        );
        Error::new(ErrorCode::OutcomeUnknown, message)
    };
    let state = state()?;
    // Another process can have finished it just now.
    if state.is_some_and(RunState::is_final) {
        return Ok(Applied::Before);
    }
    // Also for a run that did nothing yet: a damaged file is always an error.
    let (plan, identity) = stored(store, run, Millis::MAX)?;
    match state {
        // Nothing outside the state folder was touched.
        Some(RunState::Authorized) => {
            let journal = Journal::resume(store, &lock, run)?;
            let reason = Error::new(ErrorCode::Interrupted, INTERRUPTED);
            end(store, &lock, journal, reason, clock()).map_err(stopped)?;
        }
        Some(_) => {
            let wanted = &plan.body.folder.path;
            let opened = lock_folder(&plan, root, |found| found.path == *wanted)?;
            // Before anything is written.
            let (found, folder) = opened.map_err(|reason| {
                let advice = match reason.code {
                    ErrorCode::MissingFile => {
                        " If it is on another disk, connect that. If it is gone for good, make an \
                         empty folder there."
                    }
                    _ => "",
                };
                let message = format!(
                    "run {run} is not finished, and nothing was changed now: {wanted}: \
                     {reason}.{advice} When that is solved, run 'fleet reconcile {run}' again"
                );
                Error::new(ErrorCode::OutcomeUnknown, message)
            })?;
            let journal = Journal::resume(store, &lock, run)?;
            let mut work = Work {
                store,
                lock: &lock,
                root,
                plan: &plan,
                identity: &identity,
                found,
                journal,
                clock: &clock,
            };
            work.recover(&folder).map_err(stopped)?;
        }
        None => {
            for change in &plan.body.changes {
                let record = read_owner(store, &plan.body.folder.at(&change.name))?;
                if record.is_some_and(|record| record.run == *run) {
                    let message = format!("the journal of run {run} is gone{ADVICE}");
                    return Err(Error::new(ErrorCode::DamagedJournal, message));
                }
            }
            let now = clock();
            let started = Run {
                id: run.clone(),
                plan: plan.digest,
                owner: identity.owner.clone(),
                target: identity.target(),
                actor: Actor::person(&identity.owner)?,
                state: RunState::Authorized,
                changed_at_ms: now,
            };
            store.flush("plans")?;
            let journal =
                Journal::start(store, &lock, started).map_err(|e| match store.read_run(run) {
                    Ok(None) => e,
                    _ => stopped(Stopped(e)),
                })?;
            let message = "the plan was taken back before anybody carried it out";
            let reason = Error::new(ErrorCode::Withdrawn, message);
            end(store, &lock, journal, reason, now).map_err(stopped)?;
        }
    }
    Ok(Applied::Now)
}

const INTERRUPTED: &str = "the run was interrupted before it was finished";

/// Ends a run that cannot have touched the skills folder.
fn end(
    store: &Store,
    lock: &Lock,
    mut journal: Journal,
    reason: Error,
    now: Millis,
) -> Result<(), Stopped> {
    let _ = store.remove_staging(lock, &journal.history().run().id);
    store.drop_kept(&journal.history().run().id);
    let change = StateChange {
        reason: Some(reason),
        ..StateChange::to(RunState::Abandoned)
    };
    journal.append(Event::State(change), now).map_err(Stopped)
}

impl Work<'_> {
    fn recover(&mut self, folder: &OwnedFd) -> Result<(), Stopped> {
        let names = probe_names(&self.plan.run);
        // One that stays is told about below, or by `inspect`.
        let _ = link::remove_probes(folder, [&names[0], &names[1]]);
        // What the earlier process did can be visible without being durable.
        flush(folder)?;
        self.store.flush_if_there("owners").map_err(Stopped)?;
        let interrupted = Error::new(ErrorCode::Interrupted, INTERRUPTED);
        if self.history().run().state == RunState::Prepared {
            let left = names.iter().filter(|name| !is_free(folder, name));
            let left = left.map(|name| self.path(name)).collect();
            return self.abandon(interrupted, left);
        }

        for (number, change) in self.changes() {
            if self.history().change(number) != ChangeState::Intended {
                continue;
            }
            // The last one. No later change was started.
            if let Err(failed) = self.confirm(folder, number, change)? {
                let reason = Error::new(
                    failed.reason.code,
                    format!("{INTERRUPTED}, and {}", failed.reason),
                );
                return self.undo(folder, Failed { reason, ..failed });
            }
        }
        let changes = self.history().changes();
        let is_done = changes.len() == self.plan.body.changes.len()
            && changes.iter().all(|change| *change == ChangeState::Done);
        if !is_done {
            let is_stuck = false;
            let reason = interrupted;
            return self.undo(folder, Failed { reason, is_stuck });
        }
        if self.history().run().state != RunState::Verifying {
            self.enter(StateChange::to(RunState::Verifying))?;
        }
        self.finish(folder)
    }

    /// Finds out about a change that was announced, and writes down that it was
    /// made. If it was not, the journal stays as it is.
    fn confirm(
        &mut self,
        folder: &OwnedFd,
        number: u32,
        change: &LinkChange,
    ) -> Result<Result<(), Failed>, Stopped> {
        let step = |direction| Step {
            change: number,
            direction,
        };
        let forward = step(Direction::Forward);
        let is_made = match self.look_back(folder, forward, change)? {
            Ok(is_made) => is_made,
            Err(failed) => return Ok(Err(failed)),
        };
        let mut earlier = self.history().changes().iter();
        if is_made && earlier.any(|c| matches!(c, ChangeState::UndoIntended | ChangeState::Undone))
        {
            // That process saw this change fail and was undoing the others. The
            // journal has no place for it now, so take it back, as a part of the
            // same step.
            let taken_back = self.make(folder, step(Direction::Back), change)?;
            return Ok(taken_back.map_err(|failed| Failed {
                is_stuck: true,
                ..failed
            }));
        }
        if is_made {
            self.write(Event::Done(forward))?;
        }
        Ok(Ok(()))
    }

    /// Goes on with an undo that an earlier process announced.
    pub(super) fn undo_again(
        &mut self,
        folder: &OwnedFd,
        number: u32,
        change: &LinkChange,
    ) -> Result<Result<(), Failed>, Stopped> {
        let step = Step {
            change: number,
            direction: Direction::Back,
        };
        let undone = match self.look_back(folder, step, change)? {
            Ok(true) => Ok(()),
            // The announcement still counts.
            Ok(false) => self.make(folder, step, change)?,
            Err(failed) => Err(failed),
        };
        if undone.is_ok() {
            self.write(Event::Done(step))?;
        }
        Ok(undone)
    }

    /// Whether a step was taken, after making its temporary name free. An error
    /// if that cannot be told, or if something of the user was in between.
    fn look_back(
        &self,
        folder: &OwnedFd,
        step: Step,
        change: &LinkChange,
    ) -> Result<Result<bool, Failed>, Stopped> {
        if let Some(kept) = &change.kept {
            return self.swap(folder, change, kept, |swap| {
                self.look_back_at(swap, step, change)
            });
        }
        let name = change.name.as_str();
        let spare = &temporary_name(&self.plan.run, step.change);
        let (_, to_tree) = sides(change, step.direction);
        let (from, to) = self.sides(change, step.direction);
        let (from, to) = (from.as_deref(), to.as_deref());
        let held = |name| link::look(folder, name, from, to).map_err(|e| (name, e));
        let (at_name, at_spare) = match (held(name), held(spare)) {
            (Ok(name), Ok(spare)) => (name, spare),
            (Err((name, e)), _) | (_, Err((name, e))) => {
                return Ok(Err(link::failed(name, e, true)));
            }
        };
        let not_ours = |name: &str| not_ours(&self.path(name));
        let (cleanup, proof) = settle(from.is_some(), to.is_some(), at_name, at_spare);
        let cleaned = match cleanup {
            Cleanup::Nothing => Ok(()),
            Cleanup::Remove => {
                let ours = if at_spare == Held::From { from } else { to };
                match link::remove(folder, spare, ours.unwrap_or_default()) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(not_ours(spare)),
                    Err(e) => Err(link::failed(spare, e, true)),
                }
            }
            // This takes our own link away, so the same rule holds as for a step.
            Cleanup::PutBack => {
                let checked = to_tree.as_ref().filter(|_| at_name == Held::To);
                let checked = checked.map_or(Ok(()), |tree| self.check_release(change, tree));
                let is_stuck = true;
                Err(checked.map_or_else(
                    |reason| Failed { reason, is_stuck },
                    |()| link::put_back(folder, name, spare, to),
                ))
            }
            Cleanup::Leave => Err(not_ours(spare)),
        };
        flush(folder)?;
        Ok(cleaned.and_then(|()| match proof {
            Proof::Made => Ok(true),
            Proof::NotMade => Ok(false),
            Proof::Unclear => Err(not_ours(name)),
        }))
    }

    /// The same for a folder or file of the user.
    fn look_back_at(&self, swap: &Swap, step: Step, change: &LinkChange) -> Result<bool, Failed> {
        let unread = |e| link::failed(swap.name, e, true);
        let takes = takes(change, step);
        let [name, place] = swap.look().map_err(unread)?;
        let (cleanup, proof) = settle_kept(takes, name, place);
        match cleanup {
            Cleanup::Nothing => {}
            Cleanup::Remove => drop(swap.clean().map_err(unread)?),
            Cleanup::PutBack if takes => {
                // This takes our own link away, so the same rule holds as for a step.
                let (_, tree) = sides(change, step.direction);
                let checked = tree.as_ref().filter(|_| name == Held::To);
                let checked = checked.map_or(Ok(()), |tree| self.check_release(change, tree));
                let is_stuck = true;
                checked.map_err(|reason| Failed { reason, is_stuck })?;
                return Err(swap.put_back(&super::outdated("another one got its name")));
            }
            Cleanup::PutBack => return Err(swap.take_again()),
            Cleanup::Leave => return Err(not_ours(&self.path(swap.name))),
        }
        match proof {
            Proof::Made if takes => {
                let checked = swap.confirm(|| self.check_taken(swap, change, step));
                checked.map(|()| true)
            }
            Proof::Made => Ok(true),
            Proof::NotMade => Ok(false),
            Proof::Unclear => Err(not_ours(&self.path(swap.name))),
        }
    }
}

fn not_ours(path: &str) -> Failed {
    let message = format!("{path} holds something that is not of this run");
    Failed {
        reason: Error::new(ErrorCode::NotManaged, message),
        is_stuck: true,
    }
}
