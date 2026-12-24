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

/// Takes `--yes CODE` or `--yes=CODE` out, because the rest has two forms that are read elsewhere.
fn take_yes(args: &mut Vec<OsString>) -> Result<Option<Yes>, Error> {
    let is_yes = |arg: &OsString| arg == "--yes" || arg.as_encoded_bytes().starts_with(b"--yes=");
    let Some(at) = args.iter().position(is_yes) else {
        return Ok(None);
    };
    let arg = args.remove(at);
    let code = match arg.to_string_lossy().strip_prefix("--yes=") {
        Some(code) => code.to_owned(),
        None if at < args.len() => args.remove(at).to_string_lossy().into_owned(),
        None => return Err(usage("--yes: expected a code")),
    };
    code.parse().map(Some)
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
        let text = question(plan, route, is_stored)?;
        terminal::approve(&text, "carry out this plan", yes)?;
        granted(plan, clock())
    }
}

/// The body has all that somebody approves, also which installation of Fleet it is for.
fn question(plan: &Plan, route: Option<&Route>, is_stored: bool) -> Result<Text, Error> {
    let mut text = Text::from(plan::there(&plan.body.target.id, route));
    text.append(&plan::describe(plan, is_stored));
    text.bind(&(&plan.body, &plan.sources))?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use fleet::model::{Digest, InstanceId, PlanAction, PlanBody};
    use serde::Deserialize as _;

    use super::*;

    /// The text leaves out most of these.
    #[test]
    fn a_yes_is_for_the_whole_plan_on_one_computer() {
        let known = include_str!("../../tests/plan-body.json");
        let known: serde_json::Value = serde_json::from_str(known).unwrap();
        let body = PlanBody::deserialize(&known["data"]).unwrap();
        let yes = |run: u8, sources: &str, body: &PlanBody| {
            let (id, sources) = (RunId::from_random([run; 16]), sources.to_owned());
            let plan = Plan::new(id, run.into(), Some(sources), body.clone()).unwrap();
            let text = question(&plan, None, true).unwrap();
            text.yes("carry out this plan")
        };
        let long = |end: &str| format!("/{}/{end}", "a".repeat(2000));
        let first = yes(1, &long("a"), &body);
        assert_eq!(yes(2, &long("a"), &body), first);
        assert_ne!(yes(1, &long("b"), &body), first);
        fn other() -> Digest {
            Digest::of(b"other")
        }
        let changes: [fn(&mut PlanBody); 18] = [
            |body| body.action = PlanAction::Remove,
            |body| body.owner = "bob".parse().unwrap(),
            |body| body.target.id = "laptop".parse().unwrap(),
            |body| body.target.instance = InstanceId::from_random([9; 16]),
            |body| body.product = "claude".parse().unwrap(),
            |body| body.skill = "example/other".parse().unwrap(),
            |body| body.config = other(),
            |body| body.lock = other(),
            |body| body.folder.path = "/other".into(),
            |body| body.folder.device = 9,
            |body| body.folder.inode = 9,
            |body| body.releases = "/other".into(),
            |body| body.changes[0].before = Some(other()),
            |body| body.changes[0].foreign = Some("/other".into()),
            |body| body.relies_on[0].tree = other(),
            |body| body.packages[0].files[0].sha256 = other(),
            |body| body.packages[0].files[0].executable = true,
            |body| body.packages[0].license = "other".into(),
        ];
        for (at, change) in changes.iter().enumerate() {
            let mut now = body.clone();
            change(&mut now);
            assert_ne!(yes(1, &long("a"), &now), first, "{at}");
        }
    }

    #[test]
    fn a_code_can_be_given_in_two_ways() {
        let take = |args: &[&str]| {
            let mut args: Vec<_> = args.iter().map(OsString::from).collect();
            let yes = take_yes(&mut args).map(|yes| yes.map(|yes| yes.to_string()));
            (yes.map_err(|e| e.code), args)
        };
        let code = Ok(Some("1a2b3c4d".to_owned()));
        for args in [
            &["ID", "--yes=1a2b3c4d", "--json"][..],
            &["ID", "--yes", "1a2b3c4d", "--json"],
        ] {
            assert_eq!(
                take(args),
                (code.clone(), vec!["ID".into(), "--json".into()])
            );
        }
        for args in [
            &["ID", "--yes="][..],
            &["ID", "--yes"],
            &["--yes=", "1a2b3c4d"],
        ] {
            assert_eq!(take(args).0, Err(ErrorCode::Usage), "{args:?}");
        }
        assert_eq!(take(&["ID", "--yesterday"]).0, Ok(None));
    }
}
