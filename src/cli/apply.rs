use std::collections::BTreeSet;
use std::path::Path;

use fleet::apply::{Applied, action, apply, ready};
use fleet::error::{Error, ErrorCode};
use fleet::inspect::{RunReport, report, untold};
use fleet::measure::clock;
use fleet::model::{Actor, Grant, Millis, Plan, Route, RunId, RunState};
use fleet::plan::{Outcome, propose, target};
use fleet::remote::{self, Done, Finished, LIMIT};
use fleet::store::Store;
use lexopt::Arg;

use super::{Reply, find, inspect, plan, terminal};

/// `fleet apply`. It changes a skills folder only after somebody typed `yes`.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let expected = "fleet apply RUN' or 'fleet apply --target ID --select skill:NAME";
    if !matches!(args.clone().next(), Ok(Some(Arg::Long(_)))) {
        let (root, store, run) = find(args, expected)?;
        return match remote::sent(&store, &run)? {
            None => here(&root, &store, &run),
            Some(sent) => {
                let ask = ask(Some(&sent.route), true);
                there(remote::apply(&store, &sent, LIMIT, ask)?, &sent.route)
            }
        };
    }
    super::ask::run(args, false, expected, |root, checked, desired, question| {
        let sources = checked.folder.to_string_lossy();
        let Some(route) = &target(desired, &question.target)?.route else {
            let answer = propose(root, desired, Some(&sources), question, clock)?;
            let Outcome::Planned(plan) = &answer.outcome else {
                return plan::reply(&answer, None);
            };
            return here(root, &Store::open(root)?, &plan.run);
        };
        let ask = ask(Some(route), false);
        match remote::install(root, desired, &sources, question, LIMIT, ask)? {
            Finished::Not(answer) => plan::reply(&answer, Some(route)),
            Finished::Run(done) => there(*done, route),
        }
    })
}

/// Carries out a plan that is stored here, on this computer.
fn here(root: &Path, store: &Store, run: &RunId) -> Result<Reply, Error> {
    let mut applied = Applied::Before;
    if let Some((plan, _)) = ready(store, run, clock())? {
        let grant = ask(None, true)(&plan, &clock)?;
        applied = apply(store, root, run, &grant, &grant.granted_to, clock)?;
    }
    tell(store, run, applied)
}

pub fn tell(store: &Store, run: &RunId, applied: Applied) -> Result<Reply, Error> {
    show(run, applied, report(store, run), None, exit)
}

/// What was done on another computer.
pub fn there(done: Done, route: &Route) -> Result<Reply, Error> {
    let run = done.plan.run.clone();
    let found = Ok((done.plan, done.report));
    show(&run, done.applied, found, Some(route), exit)
}

/// The text and exit code of a run that has ended, now or before.
pub fn show(
    run: &RunId,
    applied: Applied,
    found: Result<(Plan, RunReport), Error>,
    route: Option<&Route>,
    exit: fn(&RunReport) -> u8,
) -> Result<Reply, Error> {
    let shown = found.and_then(|(plan, report)| {
        let mut text = inspect::text(&plan, &report, route);
        if applied == Applied::Before {
            text.insert_str(
                0,
                "This run was finished before. Nothing was changed now.\n",
            );
        }
        let mut reply = Reply::new(&report, text)?;
        reply.exit = exit(&report);
        reply.run = Some(run.clone());
        Ok(reply)
    });
    shown.map_err(|e| match applied {
        Applied::Now => untold(run, &e),
        Applied::Before => e,
    })
}

fn exit(report: &RunReport) -> u8 {
    match (report.state, &report.reason) {
        (Some(RunState::Committed), _) => 0,
        (Some(state), _) if !state.is_final() => ErrorCode::OutcomeUnknown.exit_code(),
        (_, Some(reason)) if reason.code.exit_code() == 4 => 4,
        _ => 5,
    }
}

/// Shows a plan and waits for a `yes` in a terminal. The clock is that of the
/// computer that will carry it out.
pub fn ask(
    route: Option<&Route>,
    is_stored: bool,
) -> impl Fn(&Plan, &dyn Fn() -> Millis) -> Result<Grant, Error> {
    move |plan, clock| {
        let (body, owner) = (&plan.body, &plan.body.owner);
        let text = plan::there(&body.target.id, route) + &plan::describe(plan, is_stored);
        terminal::approve(&text, "carry out this plan")?;
        let now = clock();
        let person = Actor::person(owner)?;
        Ok(Grant {
            run: plan.run.clone(),
            plan: plan.digest.clone(),
            owner: owner.clone(),
            target: body.target.clone(),
            actions: BTreeSet::from([action(&body.action)]),
            granted_to: person.clone(),
            granted_by: person,
            granted_at_ms: now,
            expires_at_ms: plan.valid_until(now)?,
        })
    }
}
