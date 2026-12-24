use std::ffi::OsString;
use std::path::Path;

use fleet::apply::{Applied, apply, granted, ready};
use fleet::error::{Error, ErrorCode};
use fleet::inspect::{RunReport, report, untold};
use fleet::measure::clock;
use fleet::model::{Grant, Millis, Plan, Route, RunId, RunState};
use fleet::plan::{Outcome, propose, target};
use fleet::remote::{self, Done, Finished, LIMIT};
use fleet::store::Store;
use lexopt::{Arg, Parser};

use super::text::{Text, Yes};
use super::{Reply, find, inspect, plan, terminal, usage};

/// `fleet apply`. It changes a skills folder only after somebody said yes.
pub fn run(mut args: Vec<OsString>) -> Result<Reply, Error> {
    let yes = take_yes(&mut args)?;
    let yes = yes.as_ref();
    let args = Parser::from_args(args);
    let expected = "fleet apply RUN' or 'fleet apply --target ID --select skill:NAME";
    if !matches!(args.clone().next(), Ok(Some(Arg::Long(_)))) {
        let (root, store, run) = find(args, expected)?;
        return match remote::sent(&store, &run)? {
            None => here(&root, &store, &run, yes),
            Some(sent) => {
                let ask = ask(Some(&sent.route), true, yes);
                there(remote::apply(&store, &sent, LIMIT, ask)?, Some(&sent.route))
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
            return here(root, &Store::open(root)?, &plan.run, yes);
        };
        let ask = ask(Some(route), false, yes);
        match remote::install(root, desired, &sources, question, LIMIT, ask)? {
            Finished::Not(answer) => plan::reply(&answer, Some(route)),
            Finished::Run(done) => there(*done, Some(route)),
        }
    })
}

/// Takes `--yes CODE` out, because the rest has two forms that are read elsewhere.
fn take_yes(args: &mut Vec<OsString>) -> Result<Option<Yes>, Error> {
    let Some(at) = args.iter().position(|arg| arg == "--yes") else {
        return Ok(None);
    };
    args.remove(at);
    if at == args.len() {
        return Err(usage("--yes: expected a code"));
    }
    args.remove(at).to_string_lossy().parse().map(Some)
}

/// Carries out a plan that is stored here, on this computer.
fn here(root: &Path, store: &Store, run: &RunId, yes: Option<&Yes>) -> Result<Reply, Error> {
    let mut applied = Applied::Before;
    if let Some((plan, _)) = ready(store, run, clock())? {
        let grant = ask(None, true, yes)(&plan, &clock)?;
        applied = apply(store, root, run, &grant, &grant.granted_to, clock)?;
    }
    tell(store, run, applied)
}

fn tell(store: &Store, run: &RunId, applied: Applied) -> Result<Reply, Error> {
    show(run, applied, report(store, run), None, exit)
}

/// What was done, on another computer if there is a route.
pub fn there(done: Done, route: Option<&Route>) -> Result<Reply, Error> {
    let run = done.plan.run.clone();
    let found = Ok((done.plan, done.report));
    show(&run, done.applied, found, route, exit)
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
        reply.lost.run = Some(run.clone());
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

/// Shows a plan and needs a yes to it. The clock is that of the computer that will
/// carry it out.
fn ask(
    route: Option<&Route>,
    is_stored: bool,
    yes: Option<&Yes>,
) -> impl Fn(&Plan, &dyn Fn() -> Millis) -> Result<Grant, Error> {
    move |plan, clock| {
        let mut text = Text::from(plan::there(&plan.body.target.id, route));
        text.append(&plan::describe(plan, is_stored));
        terminal::approve(&text, "carry out this plan", yes)?;
        granted(plan, clock())
    }
}
