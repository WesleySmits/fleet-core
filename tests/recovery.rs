//! `fleet reconcile` and `fleet rollback`, through the real program.

#[allow(dead_code)]
mod support;
#[allow(dead_code)]
#[path = "support/terminal.rs"]
mod terminal;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::failure::{Action, Began, Failure};
use fleet::inspect::RunReport;
use fleet::measure::clock;
use fleet::model::*;
use fleet::plan::{Answer, Outcome, keep, owner_path};
use fleet::store::STORE_LOCK;
use terminal::*;
use world::*;

/// What `reconcile` says, and that text and exit code fit. The second time it
/// has nothing to do any more.
fn reconciled(world: &World, run: &RunId) -> RunReport {
    let out = world.fleet(&["reconcile", run.as_str(), "--json"]);
    let report: RunReport = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let exit = match report.state.unwrap() {
        RunState::Conflict => 5,
        state if state.is_final() => 0,
        _ => 6,
    };
    assert_eq!(out.status.code(), Some(exit), "{report:?}");
    if exit != 6 {
        let before = (world.state(), world.untouched());
        let (text, again) = world.both(&["reconcile", run.as_str()]);
        assert_eq!(again.status.code(), Some(exit));
        assert_eq!(decode::<RunReport>(&again.stdout).unwrap(), report);
        assert!(text.starts_with("This run was finished before."), "{text}");
        assert_eq!((world.state(), world.untouched()), before);
    }
    report
}

fn rolling_back(world: &World, run: &RunId) -> std::process::Command {
    world.command(&["rollback", run.as_str(), "--json"])
}

/// It works, without a terminal and without a question.
fn rolled_back(world: &World, run: &RunId) -> RunReport {
    let out = rolling_back(world, run).output().unwrap();
    let report: RunReport = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert_eq!(report.state, Some(RunState::Committed), "{out:?}");
    assert_eq!(out.status.code(), Some(0));
    let reverses = run.clone();
    assert_eq!(report.action, PlanAction::Rollback { reverses });
    report
}

/// Every reason why a rollback is refused. Nothing was written.
fn refused(world: &World, run: &RunId) -> Vec<(ErrorCode, String)> {
    let before = (world.state(), world.untouched());
    let (text, out) = world.both(&["rollback", run.as_str()]);
    assert_eq!((world.state(), world.untouched()), before);
    assert_eq!(out.status.code(), Some(5), "{text}");
    let answer: Answer = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let Outcome::Refused(refusals) = answer.outcome else {
        panic!("{answer:?}")
    };
    let told = refusals.into_iter().map(|refusal| {
        assert!(text.contains(&refusal.path), "{text}");
        assert!(text.contains(&refusal.reason.to_string()), "{text}");
        let line = format!("{}: {}", refusal.path, refusal.reason);
        (refusal.reason.code, line)
    });
    told.collect()
}

/// The same if there is only one reason.
fn refusal(world: &World, run: &RunId) -> (ErrorCode, String) {
    let [only] = &refused(world, run)[..] else {
        panic!("more than one reason")
    };
    only.clone()
}

/// The end of a command that must never wait for anything.
fn soon(mut command: std::process::Command) -> std::process::Output {
    let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(30) {
            child.kill().unwrap();
            panic!("it does not end");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output().unwrap()
}

/// Something else has the lock, so it stops at once.
fn is_busy(world: &World, run: &RunId) {
    let before = (world.state(), world.untouched());
    let out = soon(world.command(&["reconcile", run.as_str(), "--json"]));
    let Failure { error, action } = decode(&out.stdout).unwrap();
    assert_eq!(error.code, ErrorCode::Busy);
    let (began, can_repeat) = (Began::No, true);
    assert_eq!(action, Some(Action { began, can_repeat }));
    assert_eq!(out.status.code(), Some(5));
    assert_eq!((world.state(), world.untouched()), before);
}

fn state_of(world: &World, run: &RunId) -> Option<RunState> {
    let history = world.store().read_run(run).unwrap();
    history.map(|history| history.run().state)
}

/// The skill `other` alone, installed by a run of its own.
fn applied_other(world: &World) -> Plan {
    let mut args = PLAN;
    args[4] = "skill:example/other";
    let out = world.fleet(&[&args[..], &["--json"]].concat());
    let answer: Answer = decode(&out.stdout).unwrap();
    let Outcome::Planned(plan) = answer.outcome else {
        panic!("{answer:?}")
    };
    assert_eq!(apply(world, &plan.run).exit, Some(0));
    *plan
}

#[test]
fn a_rollback_puts_back_what_was_there_and_can_be_undone_itself() {
    let world = World::new();
    world.pin_alone("1.0.0");
    let first = applied(&world);
    let (links, records) = (untimed(&world), owner(&world, "format-note"));
    world.pin("2.0.0");
    let second = applied(&world);
    let newest = untimed(&world);
    // Going back needs nothing from outside.
    let [src, away] = ["src", "away"].map(|name| world.path(name));
    fs::rename(&src, &away).unwrap();
    fs::create_dir(&src).unwrap();

    let back = rolled_back(&world, &second.run);
    assert_eq!(untimed(&world), links);
    let record = owner(&world, "format-note").unwrap();
    assert_eq!(record.package, records.unwrap().package);
    assert_eq!(record.run, back.run);
    assert_eq!(owner(&world, "other"), None);
    let (text, _) = world.both(&["inspect", back.run.as_str()]);
    let title = format!(
        "Run {}, to roll back run {}, which was about example/format-note for codex on desk\n",
        back.run, second.run
    );
    assert!(text.starts_with(&title), "{text}");
    fs::rename(&away, &src).unwrap();
    let (text, _) = world.both(&["explain", "desk", "skill:example/other"]);
    let nothing = "nothing is there, and Fleet has no record of it";
    assert!(text.contains(nothing), "{text}");

    // Nothing left to do, and that is not an error.
    let before = (world.state(), world.untouched());
    let (text, out) = world.both(&["rollback", second.run.as_str()]);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        text.starts_with("Nothing to change: every link is as it was"),
        "{text}"
    );
    let answer: Answer = decode(&out.stdout).unwrap();
    assert_eq!(answer.outcome, Outcome::Unchanged(Vec::new()));
    assert_eq!((world.state(), world.untouched()), before);

    // Forward again, and then all the way back.
    fs::rename(&src, &away).unwrap();
    fs::create_dir(&src).unwrap();
    let forward = rolled_back(&world, &back.run);
    assert_eq!(untimed(&world), newest);
    rolled_back(&world, &forward.run);
    assert_eq!(untimed(&world), links);
    // Every later run is undone, so the first one can be undone as well.
    rolled_back(&world, &first.run);
    assert_eq!(untimed(&world), []);
}

#[test]
fn runs_can_be_undone_one_by_one_from_the_last_to_the_first() {
    let world = World::new();
    bystanders(&world);
    let own = untimed(&world);
    let mut runs = Vec::new();
    let mut seen = vec![own.clone()];
    // The last one leaves the link of `other` alone.
    for (version, other) in [("1.0.0", "1.0.0"), ("2.0.0", "2.0.0"), ("3.0.0", "2.0.0")] {
        world.pin_each(version, other);
        runs.push(applied(&world).run);
        seen.push(untimed(&world));
    }
    let kept = bystanders_now(&world.path("skills"));
    let names_later = |run: &RunId, later: [&RunId; 2]| {
        let told = refused(&world, run);
        assert_eq!(told.len(), 2, "{told:?}");
        for ((code, why), later) in told.iter().zip(later) {
            assert_eq!(*code, ErrorCode::OutdatedPlan);
            let advice =
                format!("run {later} changed it later; 'fleet rollback {later}' has to come first");
            assert!(why.ends_with(&advice), "{why}");
        }
    };
    names_later(&runs[0], [&runs[1], &runs[2]]);
    let (code, why) = refusal(&world, &runs[1]);
    assert_eq!(code, ErrorCode::OutdatedPlan);
    assert!(why.contains(runs[2].as_str()), "{why}");
    rolled_back(&world, &runs[2]);
    assert_eq!(untimed(&world), seen[2]);
    // The run in the record is undone now, but not the one before it.
    names_later(&runs[0], [&runs[1]; 2]);
    let back = rolled_back(&world, &runs[1]).run;
    assert_eq!(untimed(&world), seen[1]);

    // Half of the second run is back, by another run. It names the run that
    // undid the rest, and never one from before it.
    world.pin_each("2.0.0", "1.0.0");
    let half = applied(&world).run;
    names_later(&runs[1], [&back, &half]);
    rolled_back(&world, &half);

    rolled_back(&world, &runs[0]);
    assert_eq!(untimed(&world), own);
    assert_eq!(bystanders_now(&world.path("skills")), kept);
}

/// What the journals tell decides whose link it is, so nothing is guessed.
#[test]
fn a_run_is_not_undone_past_a_damaged_one() {
    let world = World::new();
    world.pin_alone("1.0.0");
    let first = applied(&world).run;
    world.pin_alone("2.0.0");
    let second = applied(&world).run;
    let back = rolled_back(&world, &second).run;
    let records = |run: &RunId| world.root().join(format!("runs/{run}"));
    let plan = |run: &RunId| world.root().join(format!("plans/{run}.json"));
    let away = world.path("away");
    for (gone, code) in [
        (records(&second), ErrorCode::DamagedJournal),
        (records(&back), ErrorCode::DamagedJournal),
        (plan(&second), ErrorCode::DamagedPlan),
        (plan(&back), ErrorCode::DamagedPlan),
    ] {
        fs::rename(&gone, &away).unwrap();
        let (found, why) = refusal(&world, &first);
        assert_eq!(found, code, "{why}");
        assert!(why.contains("docs/recovery.md"), "{why}");
        fs::rename(&away, &gone).unwrap();
    }

    // The second run says that the run that undid it made the link before it.
    let files = names(&records(&second)).into_iter();
    let mut files = files.map(|name| records(&second).join(name));
    let is_it = |path: &std::path::PathBuf| fs::read_to_string(path).unwrap().contains("previous");
    let file = files.find(is_it).unwrap();
    let text = fs::read_to_string(&file).unwrap();
    let forged = text.replace(first.as_str(), back.as_str());
    assert_ne!(forged, text);
    fs::write(&file, forged).unwrap();
    let out = soon(world.command(&["rollback", first.as_str(), "--json"]));
    let text = stdout(&out);
    assert!(text.contains("damaged-journal"), "{text}");
    assert_eq!(out.status.code(), Some(5));

    // A record in the name of the first run, of a version that it never made.
    let record = owner(&world, "format-note").unwrap();
    let package = world.package("format-note");
    let run = first.clone();
    let forged = OwnerRecord {
        run,
        package,
        ..record
    };
    world.write_record(&forged, "format-note");
    fs::remove_file(world.skill("format-note")).unwrap();
    symlink(world.release("format-note"), world.skill("format-note")).unwrap();
    let (code, why) = refusal(&world, &first);
    assert_eq!(code, ErrorCode::OutdatedPlan);
    assert!(why.contains("not what this run left there"), "{why}");
}

#[test]
fn a_link_that_a_run_removed_can_have_a_later_owner() {
    let world = World::new();
    world.pin_alone("1.0.0");
    let first = applied(&world).run;
    let back = rolled_back(&world, &first).run;
    let later = applied(&world).run;
    // Only the record of the last run is left.
    fs::remove_file(world.skill("format-note")).unwrap();
    let (code, why) = refusal(&world, &back);
    assert_eq!(code, ErrorCode::OutdatedPlan);
    assert!(why.contains(later.as_str()), "{why}");
}

/// A folder above the skills folder moved, and a link leads to it now.
#[test]
fn a_rollback_does_not_follow_a_folder_to_another_place() {
    let (world, skills) = below_home();
    let run = applied(&world).run;
    move_home(&world);
    let (code, why) = refusal(&world, &run);
    assert_eq!(code, ErrorCode::OutdatedPlan);
    assert!(why.starts_with(skills.to_str().unwrap()), "{why}");
}

/// Here the skills folder is `home/skills`.
fn below_home() -> (World, std::path::PathBuf) {
    let world = World::new();
    let skills = world.path("home/skills");
    fs::create_dir_all(&skills).unwrap();
    let was = world.path("skills");
    world.configure(&[(was.to_str().unwrap(), skills.to_str().unwrap())]);
    (world, skills)
}

fn move_home(world: &World) {
    fs::rename(world.path("home"), world.path("moved")).unwrap();
    symlink(world.path("moved"), world.path("home")).unwrap();
}

/// Links and folders, without the times of making them.
fn untimed(world: &World) -> Vec<(String, Option<String>)> {
    let folder = world.path("skills");
    let names = names(&folder).into_iter();
    names
        .map(|name| (name.clone(), link_text(&folder.join(name))))
        .collect()
}

#[test]
fn a_rollback_stops_at_whatever_changed_since() {
    type Break = fn(&World, &Plan);
    let cases: [(&str, Break, &[ErrorCode]); 9] = [
        (
            "an edit in the new version",
            |w, _| edit(&w.release("format-note").join("SKILL.md")),
            &[ErrorCode::ModifiedRelease],
        ),
        (
            "an edit in the old version",
            |_, p| {
                let tree = p.body.changes[1].before.as_ref().unwrap();
                edit(
                    &Path::new(&p.body.releases)
                        .join(tree.hex())
                        .join("SKILL.md"),
                );
            },
            &[ErrorCode::ModifiedRelease],
        ),
        (
            "another link",
            |w, _| {
                fs::remove_file(w.skill("other")).unwrap();
                symlink("mine", w.skill("other")).unwrap();
            },
            &[ErrorCode::NotManaged],
        ),
        (
            "a file in the place of a link",
            |w, _| {
                fs::remove_file(w.skill("format-note")).unwrap();
                fs::write(w.skill("format-note"), "mine").unwrap();
            },
            &[ErrorCode::NotManaged],
        ),
        (
            "a link that is gone",
            |w, _| fs::remove_file(w.skill("format-note")).unwrap(),
            &[ErrorCode::OutdatedPlan],
        ),
        (
            "one that is as before and one that is not",
            |w, _| fs::remove_file(w.skill("other")).unwrap(),
            &[ErrorCode::OutdatedPlan],
        ),
        (
            "a later run without a journal",
            |w, _| w.write_record(&w.record("format-note"), "format-note"),
            &[ErrorCode::DamagedJournal],
        ),
        (
            "everything at once",
            |w, _| {
                edit(&w.release("format-note").join("SKILL.md"));
                fs::remove_file(w.skill("other")).unwrap();
                fs::write(w.skill("other"), "mine").unwrap();
            },
            &[ErrorCode::NotManaged, ErrorCode::ModifiedRelease],
        ),
        (
            "no folder",
            |w, _| fs::rename(w.path("skills"), w.path("away")).unwrap(),
            &[ErrorCode::MissingFile],
        ),
    ];
    for (what, spoil, expected) in cases {
        let (world, first, back) = before_going_back();
        spoil(&world, &first);
        if what != "no folder" {
            let found: Vec<_> = refused(&world, &first.run)
                .into_iter()
                .map(|r| r.0)
                .collect();
            assert_eq!(found, expected, "{what}");
        } else {
            let (_, out) = world.both(&["rollback", first.run.as_str()]);
            assert_eq!(out.status.code(), Some(5));
            fs::create_dir(world.path("skills")).unwrap();
        }
        // The same if it happens after the plan was made.
        let before = world.untouched();
        let report = apply(&world, &back.run).report();
        assert_eq!(
            report.state,
            Some(RunState::Abandoned),
            "{what}: {report:?}"
        );
        assert_eq!(world.untouched(), before, "{what}");
    }
}

#[test]
fn a_rollback_never_leaves_a_skill_without_what_it_requires() {
    // A skill that stays needs what would go.
    let world = World::new();
    let other = applied_other(&world);
    let note = applied(&world);
    let [(code, why)] = &refused(&world, &other.run)[..] else {
        panic!()
    };
    assert_eq!(*code, ErrorCode::StillRequired);
    assert!(
        why.contains(world.skill("other").to_str().unwrap()),
        "{why}"
    );
    assert!(why.contains("example/format-note requires it"), "{why}");
    // Also when its files were edited: somebody still uses it.
    edit(&world.release("format-note").join("SKILL.md"));
    assert_eq!(refused(&world, &other.run)[0].0, ErrorCode::StillRequired);
    // Not when only a record is left of it.
    fs::remove_file(world.skill("format-note")).unwrap();
    rolled_back(&world, &other.run);
    assert_eq!(untimed(&world), []);
    assert_ne!(other.run, note.run);

    // The old version that would come back needs what would go.
    let world = World::new();
    world.install("format-note");
    world.pin("2.0.0");
    let run = applied(&world).run;
    let [(code, why)] = &refused(&world, &run)[..] else {
        panic!()
    };
    assert_eq!(*code, ErrorCode::StillRequired);
    assert!(why.contains("example/format-note requires it"), "{why}");

    // One that stays is a part of the plan.
    let world = World::new();
    applied(&world);
    world.pin_each("2.0.0", "1.0.0");
    let update = applied(&world);
    fs::remove_file(world.skill("other")).unwrap();
    let named = [world.skill("other").to_str().unwrap().to_owned()];
    let found = refused(&world, &update.run);
    assert_eq!(found[0].0, ErrorCode::StillRequired, "{found:?}");
    symlink(world.release("other"), world.skill("other")).unwrap();
    edit(&world.release("other").join("SKILL.md"));
    let (code, why) = refusal(&world, &update.run);
    assert_eq!(code, ErrorCode::ModifiedRelease);
    assert!(why.contains(named[0].as_str()), "{why}");
}

/// Somebody can put a plan in the state folder that is not what `rollback`
/// proposes.
#[test]
fn only_a_whole_rollback_is_carried_out() {
    let (world, _, back) = before_going_back();
    let mut body = back.body.clone();
    body.changes.pop();
    let run = RunId::from_random([3; 16]);
    let half = Plan::new(run, clock(), back.sources.clone(), body).unwrap();
    keep(&world.store(), &half).unwrap();
    let before = world.untouched();
    let report = apply(&world, &half.run).report();
    assert_eq!(report.state, Some(RunState::Abandoned));
    assert_eq!(report.reason.unwrap().code, ErrorCode::OutdatedPlan);
    assert_eq!(world.untouched(), before);
}

/// Something can happen after the plan was made. What was true then is checked again.
#[cfg(feature = "crash-test")]
mod crash_test_rollback {
    use super::*;

    #[test]
    fn a_rollback_looks_again_before_it_changes_something() {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        type Meanwhile = fn(&World);
        // The two that go, or an update of one of them while the other stays.
        let cases: [(bool, Meanwhile, ErrorCode); 3] = [
            // Another skill that needs it was installed.
            (
                false,
                |w| w.install("format-note"),
                ErrorCode::StillRequired,
            ),
            // Another run made the same link, and nobody can tell when.
            (
                false,
                |w| w.write_record(&w.record("other"), "other"),
                ErrorCode::DamagedJournal,
            ),
            // One that stays is a part of the plan.
            (
                true,
                |w| fs::remove_file(w.skill("other")).unwrap(),
                ErrorCode::OutdatedPlan,
            ),
        ];
        for (is_update, meanwhile, expected) in cases {
            let world = World::new();
            let run = if is_update {
                applied(&world);
                world.pin_each("2.0.0", "1.0.0");
                applied(&world).run
            } else {
                applied_other(&world).run
            };
            // The first step is storing the plan.
            let pause = [("FLEET_PAUSE_AT", "1".to_owned())];
            let terminal = quickly(rolling_back(&world, &run), &pause);
            assert!(terminal.pauses());
            // The identity of this record has to be the real one.
            let real = owner(&world, "other").unwrap().target;
            meanwhile(&world);
            for name in ["other", "format-note"] {
                if let Some(record) = owner(&world, name) {
                    let target = real.clone();
                    world.write_record(&OwnerRecord { target, ..record }, name);
                }
            }
            let before = world.untouched();
            terminal.answer("\n");
            let done = terminal.end();
            let report = done.report();
            assert_eq!(report.state, Some(RunState::Abandoned), "{report:?}");
            assert_eq!(report.reason.unwrap().code, expected);
            if is_update {
                let named = [world.skill("other").to_str().unwrap().to_owned()];
                assert_eq!(report.left_alone.paths, named);
            }
            assert_eq!(done.exit, Some(5));
            assert_eq!(world.untouched(), before);
        }
    }
}

#[test]
fn a_rollback_asks_nothing_and_says_what_it_did() {
    let (world, first, _) = before_going_back();
    let out = world.fleet(&["rollback", first.run.as_str()]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = stdout(&out);
    for part in [
        &format!(
            "to roll back run {}, which was about example/format-note",
            first.run
        ),
        "Outcome: committed.",
        "    planned: nothing",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("Type yes"), "{text}");
}

#[test]
fn only_a_committed_run_can_be_rolled_back() {
    let world = World::new();
    let plan = world.planned();
    let run = plan.run.as_str();
    let rollback = ["rollback", run];
    let nothing = (ErrorCode::NothingToRollBack, Some(5));
    assert_eq!(world.error(&rollback), nothing);
    claimed(&world, &plan);
    assert_eq!(world.error(&rollback), (ErrorCode::UnsettledRun, Some(6)));
    // The run is unfinished. But none of these commands began anything.
    for args in [&PLAN[..], &rollback, &["apply", run]] {
        let refused: Failure = decode(&world.both(args).1.stdout).unwrap();
        assert_eq!(refused.error.code, ErrorCode::UnsettledRun, "{args:?}");
        let (began, can_repeat) = (Began::No, true);
        assert_eq!(refused.action, Some(Action { began, can_repeat }));
    }
    let (text, _) = world.both(&rollback);
    assert!(
        text.contains(&format!("run 'fleet reconcile {run}'")),
        "{text}"
    );
    reconciled(&world, &plan.run);
    assert_eq!(world.error(&rollback), nothing);
    let (text, _) = world.both(&rollback);
    let rule = "Only a run that ended as committed can be rolled back";
    assert!(text.contains(rule), "{text}");

    // Another run has to be finished first.
    let done = applied(&world);
    world.pin("2.0.0");
    let open = world.planned();
    claimed(&world, &open);
    let (text, out) = world.both(&["rollback", done.run.as_str()]);
    assert_eq!(out.status.code(), Some(6));
    assert!(text.contains(open.run.as_str()), "{text}");
}

#[test]
fn a_plan_that_was_never_carried_out_is_taken_back() {
    let world = World::new();
    let plan = world.planned();
    let report = reconciled(&world, &plan.run);
    assert_eq!(report.state, Some(RunState::Abandoned));
    assert_eq!(report.reason.unwrap().code, ErrorCode::Withdrawn);
    // Too late, whoever has a grant.
    let done = apply(&world, &plan.run);
    assert_eq!(
        (done.exit, done.screen.contains(QUESTION)),
        (Some(5), false)
    );
    assert_eq!(untimed(&world), []);

    // One that has expired, too.
    let old = Plan::new(
        RunId::from_random([5; 16]),
        clock() - 2 * PLAN_MS,
        plan.sources.clone(),
        plan.body.clone(),
    );
    let old = old.unwrap();
    keep(&world.store(), &old).unwrap();
    assert_eq!(
        reconciled(&world, &old.run).state,
        Some(RunState::Abandoned)
    );

    // Another run comes first, and nobody knows a third one.
    let (one, two) = (world.planned(), world.planned());
    claimed(&world, &one);
    let error = world.error(&["reconcile", two.run.as_str()]);
    assert_eq!(error, (ErrorCode::UnsettledRun, Some(6)));
    assert_eq!(state_of(&world, &two.run), None);
    assert_eq!(world.error(&["reconcile", "abcd"]).0, ErrorCode::UnknownRun);
}

#[test]
fn a_run_that_was_only_claimed_needs_no_folder() {
    let world = World::new();
    let plan = world.planned();
    claimed(&world, &plan);
    fs::rename(world.path("skills"), world.path("away")).unwrap();
    let out = world.fleet(&["reconcile", plan.run.as_str(), "--json"]);
    let report: RunReport = decode(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(report.state, Some(RunState::Abandoned));
    assert_eq!(report.reason.unwrap().code, ErrorCode::Interrupted);
    fs::rename(world.path("away"), world.path("skills")).unwrap();
    assert_eq!(apply(&world, &plan.run).exit, Some(5));
    applied(&world);
}

#[test]
fn a_run_that_still_goes_on_is_left_alone() {
    let world = World::new();
    let plan = world.planned();
    claimed(&world, &plan);
    let store = world.store();
    let lock = store.lock(STORE_LOCK).unwrap();
    is_busy(&world, &plan.run);
    drop(lock);
    assert_eq!(
        reconciled(&world, &plan.run).state,
        Some(RunState::Abandoned)
    );
}

/// Follows the steps of `docs/recovery.md` for each file that can be damaged.
#[test]
fn a_damaged_file_is_named_and_the_manual_steps_work() {
    // A journal: by hand, everything of the run is moved away.
    let world = World::new();
    let plan = applied(&world);
    world.pin("2.0.0");
    let next = world.planned();
    claimed(&world, &next);
    let root = world.root();
    let record = root.join(format!("runs/{}/000001.json", next.run));
    fs::write(&record, "{}").unwrap();
    let before = (world.state(), world.untouched());
    let run = next.run.as_str();
    for command in [&["reconcile", run][..], &["inspect", run], &PLAN] {
        let (text, out) = world.both(command);
        let Failure { error, .. } = decode(&out.stdout).unwrap();
        assert_eq!(error.code, ErrorCode::DamagedJournal);
        for part in [record.to_str().unwrap(), "docs/recovery.md"] {
            assert!(text.contains(part), "{command:?}: {text}");
        }
    }
    assert_eq!((world.state(), world.untouched()), before);
    fs::create_dir(world.path("aside")).unwrap();
    fs::rename(root.join("open.json"), world.path("aside/open.json")).unwrap();
    fs::rename(record.parent().unwrap(), world.path("aside/run")).unwrap();
    let path = root.join(format!("plans/{run}.json"));
    fs::rename(path, world.path("aside/plan.json")).unwrap();
    assert_eq!(owner(&world, "other").unwrap().run, plan.run);
    applied(&world);

    // The name of the open run: its journal still tells.
    let world = World::new();
    let plan = world.planned();
    claimed(&world, &plan);
    let open = world.root().join("open.json");
    fs::write(&open, "{").unwrap();
    let run = plan.run.as_str();
    let (text, out) = world.both(&["reconcile", run]);
    let Failure { error, .. } = decode(&out.stdout).unwrap();
    assert_eq!(error.code, ErrorCode::DamagedJournal);
    for part in [
        open.to_str().unwrap(),
        "docs/recovery.md",
        &format!("not finished: {run}"),
    ] {
        assert!(text.contains(part), "{text}");
    }
    fs::remove_file(&open).unwrap();
    assert_eq!(
        reconciled(&world, &plan.run).state,
        Some(RunState::Abandoned)
    );
    applied(&world);

    // From a backup.
    let world = World::new();
    let plan = world.planned();
    claimed(&world, &plan);

    // Without its plan or with a damaged one, nothing is written.
    let path = world.root().join(format!("plans/{}.json", plan.run));
    let good = fs::read(&path).unwrap();
    let names_it = |path: &Path, code| {
        let before = (world.state(), world.untouched());
        for command in ["reconcile", "inspect"] {
            let (text, out) = world.both(&[command, plan.run.as_str()]);
            assert_eq!(decode::<Failure>(&out.stdout).unwrap().error.code, code);
            for part in [path.to_str().unwrap(), "docs/recovery.md"] {
                assert!(text.contains(part), "{text}");
            }
        }
        assert_eq!((world.state(), world.untouched()), before);
    };
    fs::write(&path, "{").unwrap();
    names_it(&path, ErrorCode::DamagedPlan);
    fs::remove_file(&path).unwrap();
    names_it(&path, ErrorCode::DamagedPlan);
    let (identity, away) = (world.root().join("identity.json"), world.path("away"));
    fs::rename(&identity, &away).unwrap();
    names_it(&identity, ErrorCode::DamagedPlan);
    fs::rename(&away, &identity).unwrap();

    // Another plan under this name is not what anybody approved.
    let mut body = plan.body.clone();
    body.changes.pop();
    let other = Plan::new(
        plan.run.clone(),
        plan.created_at_ms,
        plan.sources.clone(),
        body,
    );
    keep(&world.store(), &other.unwrap()).unwrap();
    for command in ["reconcile", "inspect"] {
        let (text, out) = world.both(&[command, plan.run.as_str()]);
        let Failure { error, .. } = decode(&out.stdout).unwrap();
        assert_eq!(error.code, ErrorCode::DamagedPlan);
        assert!(text.contains("is not the one that was approved"), "{text}");
        assert!(text.contains(path.to_str().unwrap()), "{text}");
    }
    assert_eq!(state_of(&world, &plan.run), Some(RunState::Authorized));
    fs::write(&path, good).unwrap();

    let record = world
        .root()
        .join(format!("runs/{run}/000001.json", run = plan.run));
    let good = fs::read(&record).unwrap();
    fs::write(&record, "").unwrap();
    assert_eq!(
        world.error(&["reconcile", plan.run.as_str()]).0,
        ErrorCode::DamagedJournal
    );
    fs::write(&record, good).unwrap();
    reconciled(&world, &plan.run);

    // An owner record: nobody can tell what else is needed.
    let (world, first, _) = before_going_back();
    let place = owner_path(world.skill("format-note").to_str().unwrap());
    fs::write(world.root().join(&place), "{").unwrap();
    let (text, out) = world.both(&["rollback", first.run.as_str()]);
    assert_eq!(out.status.code(), Some(3));
    assert!(
        text.contains(world.root().join(place).to_str().unwrap()),
        "{text}"
    );
}

/// What happens when a process is killed, a user does something, or a flush
/// fails. All kinds of run change two links:
///
/// - `Install` makes `other` and replaces `format-note`.
/// - `Back` puts the old `format-note` back and removes `other`.
/// - `TakeOver` is `Install` where `other` was a link of the user.
/// - `GiveBack` is `Back` that puts that link back.
/// - `Same` is `Install` where `other` was a folder of the user with the same files.
/// - `GiveSame` is `Back` that puts that folder back.
#[cfg(feature = "crash-test")]
mod crash_test {
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::process::Output;
    use std::sync::Mutex;

    use fleet::plan::{Ask, propose};
    use rustix::fs::{FlockOperation, flock};

    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Kind {
        Install,
        Back,
        TakeOver,
        GiveBack,
        Same,
        GiveSame,
    }

    const KINDS: [Kind; 6] = [
        Kind::Install,
        Kind::Back,
        Kind::TakeOver,
        Kind::GiveBack,
        Kind::Same,
        Kind::GiveSame,
    ];

    /// The link of the user, to one of the bystanders. Those never change.
    const THEIRS: &str = "own-skill";

    impl Kind {
        fn is_back(self) -> bool {
            matches!(self, Self::Back | Self::GiveBack | Self::GiveSame)
        }

        fn is_about_theirs(self) -> bool {
            matches!(self, Self::TakeOver | Self::GiveBack)
        }

        fn is_about_a_folder(self) -> bool {
            matches!(self, Self::Same | Self::GiveSame)
        }
    }

    /// What this is: the text of a link, or everything about a file or folder but its path.
    fn item(path: &Path) -> Option<String> {
        path.symlink_metadata().ok()?;
        let all = || {
            snapshot(path)
                .join("\n")
                .replace(path.to_str().unwrap(), "")
        };
        Some(link_text(path).unwrap_or_else(all))
    }

    /// What has the name, and who made it.
    type Side = (Option<String>, Option<(RunId, Digest)>);

    struct Case {
        kind: Kind,
        world: World,
        plan: Plan,
        before: Vec<Side>,
        others: Vec<String>,
        /// The folder of the user, for the kinds that are about one.
        folder: Option<String>,
    }

    impl Case {
        fn new(kind: Kind) -> Self {
            fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
            let world = World::new();
            world.pin_alone("1.0.0");
            world.install("format-note");
            world.pin("2.0.0");
            bystanders(&world);
            if kind.is_about_theirs() {
                symlink(THEIRS, world.skill("other")).unwrap();
            }
            if kind.is_about_a_folder() {
                same_folder(&world, "other");
            }
            let folder = item(&world.skill("other")).filter(|_| kind.is_about_a_folder());
            let mut plan = wanted(kind, &world).expect("something to do");
            if kind.is_back() {
                assert_eq!(quick(&world, &plan, &[]).end().exit, Some(0));
                plan = going_back(&world, &plan);
            }
            assert_eq!(plan.body.changes.len(), 2);
            let others = bystanders_now(&world.path("skills"));
            let mut case = Self {
                kind,
                world,
                plan,
                before: Vec::new(),
                others,
                folder,
            };
            case.before = case.now();
            case
        }

        fn now(&self) -> Vec<Side> {
            let changes = self.plan.body.changes.iter();
            let side = |change: &LinkChange| {
                let name = change.name.as_str();
                let record = owner(&self.world, name).map(|r| (r.run, r.package.tree));
                (item(&self.world.skill(name)), record)
            };
            changes.map(side).collect()
        }

        fn after(&self) -> Vec<Side> {
            let changes = self.plan.body.changes.iter();
            let side = |change: &LinkChange| {
                let [_, after] = change.sides(&self.plan.body.releases);
                let there = match after {
                    fleet::model::Side::Nothing => None,
                    fleet::model::Side::Link(text) => Some(text),
                    fleet::model::Side::Kept(_) => self.folder.clone(),
                };
                let tree = change.after.as_ref();
                (there, tree.map(|t| (self.plan.run.clone(), t.clone())))
            };
            changes.map(side).collect()
        }

        /// Everything that Fleet took over and keeps.
        fn kept(&self) -> Vec<Option<String>> {
            let kept = self.world.root().join("kept");
            let runs = fs::read_dir(kept).into_iter().flatten();
            let items = runs.flat_map(|run| fs::read_dir(run.unwrap().path()).unwrap());
            items.map(|found| item(&found.unwrap().path())).collect()
        }

        fn history(&self) -> Option<History> {
            self.world.store().read_run(&self.plan.run).unwrap()
        }

        fn state(&self) -> Option<RunState> {
            self.history().map(|history| history.run().state)
        }

        /// Carries the run out until it is killed. `disturb` makes it fail first.
        fn kill(&self, disturb: Option<(usize, Act)>, at: usize) {
            let mut variables = vec![("FLEET_CRASH_AT", at.to_string())];
            if let Some((pause, _)) = disturb {
                variables.push(("FLEET_PAUSE_AT", pause.to_string()));
            }
            let terminal = quick(&self.world, &self.plan, &variables);
            if let Some((_, what)) = disturb {
                assert!(terminal.pauses());
                act(&self.world, &self.plan, what);
                terminal.answer("\n");
            }
            let done = terminal.end();
            assert_eq!(done.signal, Some(9), "{done:?}");
        }

        /// Carries it out and calls this at every step.
        fn watch(&self, mut at: impl FnMut(&str, Option<&History>)) -> Done {
            let terminal = quick(&self.world, &self.plan, &[("FLEET_PAUSE_AT", "1-".into())]);
            while let Some(name) = terminal.pause() {
                at(&name, self.history().as_ref());
                terminal.answer("\n");
            }
            terminal.end()
        }

        /// Settles it and calls this at every step.
        fn watch_reconcile(&self, mut at: impl FnMut(&str, &History)) -> Done {
            let command = self
                .world
                .command(&["reconcile", self.plan.run.as_str(), "--json"]);
            let terminal = quickly(command, &[("FLEET_PAUSE_AT", "1-".into())]);
            while let Some(name) = terminal.pause() {
                at(&name, &self.history().unwrap());
                terminal.answer("\n");
            }
            terminal.end()
        }

        fn spare(&self, number: usize) -> PathBuf {
            self.world
                .skill(&format!(".fleet-{}-{number}", self.plan.run))
        }

        fn reconcile(&self, variables: &[(&str, String)]) -> Output {
            let run = self.plan.run.as_str();
            let mut command = self.world.command(&["reconcile", run, "--json"]);
            command.env("FLEET_NO_FLUSH", "1");
            command.envs(variables.iter().map(|(name, value)| (name, value)));
            command.output().unwrap()
        }

        /// What has to be true when a run is settled. `at` is where the user did
        /// something, if anybody did.
        fn check(&self, what: Option<(Act, &Path)>) -> RunState {
            let (world, plan) = (&self.world, &self.plan);
            let folder = world.path("skills");
            assert_eq!(bystanders_now(&folder), self.others);
            assert_eq!(names(&world.root().join("staging")), [""; 0]);
            assert_eq!(world.store().unsettled_run(), Ok(None));
            let (report, _) = inspected(world, &plan.run);
            let state = report.state.unwrap();
            assert!(state.is_final());
            let left: Vec<_> = report.left_alone.paths.iter().map(PathBuf::from).collect();
            let is_left = |path: &Path| left.iter().any(|p| p == path);

            // All old or all new, except for what is named.
            let now = self.now();
            let expected = match state {
                RunState::Committed => self.after(),
                _ => self.before.clone(),
            };
            let mut is_complete = true;
            // What is there is not its business before that.
            let mut changes = report.links.iter();
            let has_begun = changes.any(|l| l.change != ChangeState::NotStarted);
            for (number, change) in plan.body.changes.iter().enumerate() {
                let place = world.skill(change.name.as_str());
                let is_free = place.symlink_metadata().is_err();
                let is_right =
                    now[number].0 == expected[number].0 && (now[number].0.is_some() || is_free);
                is_complete &= is_right;
                if is_right {
                    assert_eq!(now[number], expected[number], "the record of {place:?}");
                } else {
                    assert!(what.is_some() && state != RunState::Committed);
                    assert!(
                        is_left(&place) || !has_begun,
                        "{place:?} is not named: {report:?}"
                    );
                    if now[number].0 == self.after()[number].0 && now[number].0.is_some() {
                        assert_eq!(now[number].1, self.after()[number].1);
                    }
                }
            }
            // The folder of the user is in one place, as it was, and nothing else is kept.
            let mut kept = self.kept();
            let own = [world.skill("other"), world.path("bin")];
            kept.extend(
                own.iter()
                    .map(|path| item(path))
                    .filter(|i| *i == self.folder),
            );
            if self.folder.is_some() {
                assert_eq!(kept, vec![self.folder.clone()], "{report:?}");
            }
            // Each outcome says what it means.
            let was_made = report.links.iter().any(|l| {
                matches!(
                    l.change,
                    ChangeState::Done | ChangeState::UndoIntended | ChangeState::Undone
                )
            });
            match state {
                RunState::Committed => assert!(is_complete && was_made),
                RunState::Abandoned => assert!(!was_made),
                RunState::RolledBack => assert!(was_made),
                _ => assert!(what.is_some(), "{report:?}"),
            }
            if state != RunState::Committed {
                assert!(report.reason.is_some());
            }

            // No name of Fleet is left, unless the user has it.
            let mine = mine(&folder);
            for name in names(&folder) {
                let path = folder.join(&name);
                if name.starts_with(".fleet-") && name != ".fleet-hidden" {
                    assert!(mine.contains(&path), "{name}");
                    let shown = report.temporary.as_ref().unwrap();
                    assert!(shown.iter().any(|t| Path::new(t) == path), "{name}");
                }
            }
            match what {
                None => assert!(mine.is_empty()),
                Some((Act::EditOld | Act::EditNew(_), at)) => {
                    assert_eq!(fs::read(at).unwrap(), MINE.as_bytes());
                    if state != RunState::Committed && has_begun {
                        assert!(is_left(at.parent().unwrap()), "the edit is not named");
                    }
                }
                Some((Act::Remove(_), _)) => {}
                Some((_, at)) => {
                    assert_eq!(mine.len(), 1, "{mine:?}");
                    assert!(is_left(&mine[0]) || mine[0] == at, "{mine:?}");
                }
            }
            state
        }

        /// Fleet works again, and has not lost the old version.
        fn go_on(&self) {
            let world = &self.world;
            if let Some(plan) = wanted(self.kind, world) {
                let done = quick(world, &plan, &[]).end();
                assert_eq!(done.exit, Some(0), "{done:?}");
            }
            for change in &self.plan.body.changes {
                for tree in [&change.before, &change.after].into_iter().flatten() {
                    let package = self.plan.body.package(&change.name, tree).unwrap();
                    world.store().verify_release(tree, &package.files).unwrap();
                }
            }
        }
    }

    /// A plan to install what the configuration asks for, if anything is missing.
    fn wanted(kind: Kind, world: &World) -> Option<Plan> {
        let checked = world.checked();
        let ask = Ask {
            target: "desk".parse().unwrap(),
            product: Some("codex".parse().unwrap()),
            skill: SKILL.parse().unwrap(),
            take_over: kind.is_about_theirs(),
            same: kind.is_about_a_folder(),
            remove: false,
        };
        let (sources, desired) = (checked.folder.to_str(), checked.desired.unwrap());
        let answer = propose(&world.root(), &desired, sources, ask, clock).unwrap();
        match answer.outcome {
            Outcome::Planned(plan) => Some(*plan),
            Outcome::Unchanged(_) => None,
            other => panic!("{other:?}"),
        }
    }

    /// The steps just before a change.
    const CHANGES: [&str; 3] = [
        "before changing a link",
        "before taking something over",
        "before giving something back",
    ];
    /// And right after it.
    const CHANGED: [&str; 3] = [
        "after moving a link",
        "after taking something over",
        "after giving something back",
    ];

    /// All steps of one run with their names, and all that recovery can see there.
    fn steps(kind: Kind, disturb: Option<(usize, Act)>) -> Vec<(String, String)> {
        let case = Case::new(kind);
        let mut steps = Vec::new();
        case.watch(|name, history| {
            if let Some((at, what)) = disturb
                && steps.len() + 1 == at
            {
                act(&case.world, &case.plan, what);
            }
            let known = history.map(|h| (h.run().state, h.changes().to_vec()));
            // Every link, also under a temporary name, and every record.
            let there = (untimed(&case.world), case.now(), case.kept());
            let run = case.plan.run.as_str();
            let seen = format!("{known:?} {there:?}").replace(run, "RUN");
            let releases = case.plan.body.releases.as_str();
            steps.push((name.to_owned(), seen.replace(releases, "")));
        });
        steps
    }

    /// Ways to make a run fail, so that it is undone: before its second change,
    /// and when everything is changed.
    fn disturbances(kind: Kind, steps: &[(String, String)]) -> [(usize, Act); 2] {
        let mut changing = steps.iter().enumerate();
        let second = changing
            .by_ref()
            .filter(|(_, s)| CHANGES.contains(&s.0.as_str()));
        let second = second.map(|(index, _)| index + 1).nth(1).unwrap();
        let verifying = steps
            .iter()
            .position(|s| s.1.starts_with("Some((Verifying"))
            .unwrap()
            + 1;
        // Not at the link itself: a file there would stop the undo as well.
        let edited = match kind.is_back() {
            false => Act::Remove(1),
            true => Act::File(2),
        };
        [(second, Act::File(2)), (verifying, edited)]
    }

    fn is_all() -> bool {
        std::env::var_os("FLEET_TEST_ALL").is_some()
    }

    /// The step at which a run is killed, and what makes it fail before that.
    type Moment = (Kind, Option<(usize, Act)>, usize);

    /// With `is_every` all of them, otherwise only the first of those at which
    /// recovery finds the same journal, links and records.
    fn moments(is_every: bool) -> Vec<Moment> {
        static UNIQUE: std::sync::OnceLock<Vec<Moment>> = std::sync::OnceLock::new();
        static EVERY: std::sync::OnceLock<Vec<Moment>> = std::sync::OnceLock::new();
        let cell = if is_every { &EVERY } else { &UNIQUE };
        cell.get_or_init(|| {
            let mut found = Vec::new();
            let mut lists = Vec::new();
            let mut disturbed = Vec::new();
            for kind in KINDS {
                let all = steps(kind, None);
                let [one, two] = disturbances(kind, &all);
                lists.push((kind, None, all));
                disturbed.extend([(kind, Some(one)), (kind, Some(two))]);
            }
            let extra = Mutex::new(Vec::new());
            each(&disturbed, |&(kind, disturb)| {
                let steps = steps(kind, disturb);
                extra.lock().unwrap().push((kind, disturb, steps));
            });
            lists.extend(extra.into_inner().unwrap());
            for (kind, disturb, steps) in lists {
                let mut seen = BTreeSet::new();
                let first = disturb.map_or(1, |(at, _)| at + 1);
                for (index, step) in steps.iter().enumerate().skip(first - 1) {
                    if is_every || seen.insert(&step.1) {
                        found.push((kind, disturb, index + 1));
                    }
                }
            }
            found
        })
        .clone()
    }

    /// Runs all of these, and shows the first failures with what they were.
    fn all<T: Sync + std::fmt::Debug>(work: &[T], job: impl Fn(&T) + Sync) {
        let failed = Mutex::new(Vec::new());
        each(work, |item| {
            let run = || job(item);
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err() {
                failed.lock().unwrap().push(format!("{item:?}"));
            }
        });
        let failed = failed.into_inner().unwrap();
        let shown = failed[..failed.len().min(12)].join("\n");
        assert!(
            failed.is_empty(),
            "{} of {}:\n{shown}",
            failed.len(),
            work.len()
        );
    }

    fn found<'a>(case: &'a Case, disturb: Option<(usize, Act)>) -> Option<(Act, PathBuf)> {
        disturb.map(|(_, what)| {
            let (Act::File(number) | Act::Remove(number)) = what else {
                panic!("{what:?}")
            };
            let name: &'a str = case.plan.body.changes[number - 1].name.as_str();
            (what, case.world.skill(name))
        })
    }

    /// Kills the run at every distinct recovery state (or every step with
    /// `FLEET_TEST_ALL`), and settles it with one command.
    #[test]
    fn one_command_settles_a_run_that_was_killed_at_any_step() {
        let work = moments(is_all());
        let least = if is_all() { 350 } else { 60 };
        assert!(work.len() > least, "{}", work.len());
        let seen = Mutex::new(Vec::new());
        all(&work, |&(kind, disturb, kill)| {
            let case = Case::new(kind);
            case.kill(disturb, kill);
            let what = found(&case, disturb);
            let was = case.state();
            let out = case.reconcile(&[]);
            let state = case.check(what.as_ref().map(|(act, at)| (*act, at.as_path())));
            let exit = if state == RunState::Conflict { 5 } else { 0 };
            assert_eq!(out.status.code(), Some(exit), "{out:?}");
            if was.is_none_or(|s| matches!(s, RunState::Authorized | RunState::Prepared)) {
                assert_eq!(state, RunState::Abandoned);
            }
            if disturb.is_none() {
                case.go_on();
            }
            // Asking for it again changes nothing.
            let now = case.now();
            let again = quick(&case.world, &case.plan, &[]).end();
            assert!(!again.screen.contains(QUESTION), "{again:?}");
            assert_eq!(case.now(), now);
            seen.lock().unwrap().push(state);
        });
        let seen = seen.into_inner().unwrap();
        for state in [
            RunState::Committed,
            RunState::Abandoned,
            RunState::RolledBack,
            RunState::Conflict,
        ] {
            assert!(seen.contains(&state), "{state:?}");
        }
    }

    /// The command that repairs can be killed too. Each time one step later, on
    /// what the last one left, until it finishes. With `FLEET_TEST_ALL`, also
    /// every step on a run that was killed once.
    #[test]
    fn a_kill_during_recovery_can_be_recovered_from() {
        let work = moments(is_all());
        assert!(work.len() > 60, "{}", work.len());
        let kills = std::sync::atomic::AtomicUsize::new(0);
        let stride = if is_all() { 1 } else { 3 };
        let settle = |case: &Case, disturb, first: usize| {
            let mut at = first;
            loop {
                let out = case.reconcile(&[("FLEET_CRASH_AT", at.to_string())]);
                if out.status.code().is_some() {
                    break;
                }
                kills.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                at += stride;
            }
            let out = case.reconcile(&[]);
            let what = found(case, disturb);
            let state = case.check(what.as_ref().map(|(act, at)| (*act, at.as_path())));
            let exit = if state == RunState::Conflict { 5 } else { 0 };
            assert_eq!(out.status.code(), Some(exit), "{out:?}");
        };
        all(&work, |&(kind, disturb, kill)| {
            let case = Case::new(kind);
            case.kill(disturb, kill);
            // Nothing happens before the second step.
            settle(&case, disturb, 2);
            if !is_all() {
                return;
            }
            for at in 2.. {
                let case = Case::new(kind);
                case.kill(disturb, kill);
                if case
                    .reconcile(&[("FLEET_CRASH_AT", at.to_string())])
                    .status
                    .code()
                    .is_some()
                {
                    break;
                }
                let out = case.reconcile(&[]);
                let what = found(&case, disturb);
                let state = case.check(what.as_ref().map(|(act, at)| (*act, at.as_path())));
                assert_eq!(out.status.code() == Some(5), state == RunState::Conflict);
            }
        });
        let kills = kills.into_inner();
        let least = if is_all() { 1000 } else { 300 };
        assert!(kills > least, "{kills}");
    }

    /// Between the end of the process and the recovery, a user can do anything.
    #[test]
    fn what_a_user_did_before_recovery_is_kept() {
        let acts = [
            Act::File(1),
            Act::File(2),
            Act::Folder(1),
            Act::Folder(2),
            Act::Link(1),
            Act::Link(2),
            Act::Remove(1),
            Act::Remove(2),
            Act::SpareFile(1),
            Act::SpareFile(2),
            Act::SpareLink(1),
            Act::SpareLink(2),
            Act::ProbeFile,
            Act::EditOld,
            Act::EditNew(1),
            Act::EditNew(2),
        ];
        let mut work = Vec::new();
        for (index, (kind, disturb, kill)) in moments(is_all()).into_iter().enumerate() {
            for (number, act) in acts.into_iter().enumerate() {
                let has_release = !kind.is_back() || act != Act::EditNew(2);
                let is_taken = is_all() || (index + number) % 2 == 0;
                if disturb.is_none() && has_release && is_taken {
                    work.push((kind, kill, act));
                }
            }
        }
        assert!(work.len() > 280, "{}", work.len());
        let seen = Mutex::new(Vec::new());
        all(&work, |&(kind, kill, what)| {
            let case = Case::new(kind);
            case.kill(None, kill);
            if case.state().is_some_and(RunState::is_final) {
                return;
            }
            let at = act(&case.world, &case.plan, what);
            let out = case.reconcile(&[]);
            let state = case.check(at.as_ref().map(|at| (what, at.as_path())));
            let exit = if state == RunState::Conflict { 5 } else { 0 };
            assert_eq!(out.status.code(), Some(exit), "{out:?}");
            seen.lock().unwrap().push(state);
        });
        assert!(seen.into_inner().unwrap().contains(&RunState::Conflict));
    }

    /// The earlier process can have died just before it waited for the disk.
    #[test]
    fn what_was_done_before_is_flushed_before_anything_is_written() {
        for kind in KINDS {
            let mut told = String::new();
            for number in 1.. {
                let case = Case::new(kind);
                kill_when(&case, |name, h| {
                    h.run().state == RunState::Verifying && name == "after flushing the folder"
                });
                let before = case.history();
                let out = case.reconcile(&[("FLEET_FAIL_AT", number.to_string())]);
                if case.history() != before {
                    break;
                }
                told += &String::from_utf8(out.stdout).unwrap();
            }
            for part in ["the folder cannot be flushed", "owners: "] {
                assert!(told.contains(part), "{told}");
            }

            // Again after it removed a temporary link, before the journal counts
            // the change as made.
            let mut failed = 0;
            for number in 1.. {
                let case = Case::new(kind);
                kill_when(&case, is_halfway);
                let before = case.history();
                let out = case.reconcile(&[("FLEET_FAIL_AT", number.to_string())]);
                if case.history() != before {
                    break;
                }
                failed += u32::from(stdout(&out).contains("the folder cannot be flushed"));
            }
            // The state folder is one more, if that took part.
            assert_eq!(failed, if kind == Kind::GiveSame { 3 } else { 2 });
        }

        // The plan of a run that is only taken back.
        let world = World::new();
        let run = world.planned().run;
        let mut command = world.command(&["reconcile", run.as_str(), "--json"]);
        let out = command.env("FLEET_FAIL_AT", "1").output().unwrap();
        let Failure { error, .. } = decode(&out.stdout).unwrap();
        assert!(error.to_string().starts_with("plans: "), "{error:?}");
        assert_eq!(state_of(&world, &run), None);
    }

    /// The user put a file in the place of a link, the run moved it to the
    /// temporary name, and then it was killed. The answer is the place.
    fn move_mine_away(case: &Case, number: usize) -> PathBuf {
        let mut mine = None;
        kill_when(case, |name, history| {
            let is_turn = history.change(number as u32) == ChangeState::Intended;
            if is_turn && name == "before changing a link" {
                mine = act(&case.world, &case.plan, Act::File(number));
            }
            is_turn && name == "after moving a link"
        });
        mine.unwrap()
    }

    /// All of these are about the second change of an install, or about a name
    /// that is not a change.
    #[test]
    fn whatever_takes_the_temporary_name_is_kept_and_told() {
        let is_kept = |case: &Case, report: &RunReport, path: &Path| {
            assert_eq!(fs::read(path).unwrap(), MINE.as_bytes());
            let is_told = report.left_alone.paths.iter().any(|p| Path::new(p) == path);
            assert!(is_told, "{report:?}");
            assert_eq!(bystanders_now(&case.world.path("skills")), case.others);
        };
        // Before the link was moved.
        let case = Case::new(Kind::Install);
        kill_when(&case, |name, h| {
            let is_turn = h.change(2) == ChangeState::Intended;
            is_turn && name == "after making a link under a temporary name"
        });
        let mine = act(&case.world, &case.plan, Act::SpareFile(2)).unwrap();
        let report = reconciled(&case.world, &case.plan.run);
        assert_eq!(report.state, Some(RunState::Conflict));
        is_kept(&case, &report, &mine);

        // Just before the recovery removes what it saw there.
        let case = Case::new(Kind::Install);
        kill_when(&case, is_halfway);
        let mut mine = None;
        let mut removals = 0;
        let done = case.watch_reconcile(|name, _| {
            removals += u32::from(name == "before removing a link");
            // Four are for the links that try the file system.
            if removals == 5 && mine.is_none() {
                assert!(link_text(&case.spare(2)).is_some());
                mine = act(&case.world, &case.plan, Act::SpareFile(2));
            }
        });
        let report = done.report();
        assert_eq!(report.state, Some(RunState::Conflict));
        is_kept(&case, &report, &mine.unwrap());

        // It goes back to its own place, also if our link there is gone.
        let case = Case::new(Kind::Install);
        let place = move_mine_away(&case, 2);
        fs::remove_file(&place).unwrap();
        let report = reconciled(&case.world, &case.plan.run);
        assert_eq!(report.state, Some(RunState::RolledBack));
        is_kept(&case, &report, &place);
        assert!(case.spare(2).symlink_metadata().is_err());

        // Under the name of a link that tries the file system.
        let case = Case::new(Kind::Install);
        kill_when(&case, |name, _| name == "while trying the file system");
        let mine = act(&case.world, &case.plan, Act::ProbeFile).unwrap();
        let report = reconciled(&case.world, &case.plan.run);
        assert_eq!(report.state, Some(RunState::Abandoned));
        assert_eq!(report.left_alone.paths, [mine.to_str().unwrap()]);
        assert_eq!(fs::read(mine).unwrap(), MINE.as_bytes());
    }

    /// An error of the system says nothing about whose item it is.
    #[test]
    fn a_name_that_cannot_be_read_keeps_the_run_open() {
        // Before anything is looked at, and before a temporary link is removed.
        for (kind, turn) in [(Kind::Install, 1), (Kind::Back, 1), (Kind::Back, 5)] {
            let case = Case::new(kind);
            // Only this change can say that something is not right.
            kill_when(&case, |name, h| {
                let is_made = ["after making a link", "after moving a link"].contains(&name);
                is_made && h.change(1) == ChangeState::Intended
            });
            let skills = case.world.path("skills");
            let mut removals = 0;
            let done = case.watch_reconcile(|name, _| {
                removals += u32::from(name == "before removing a link");
                if removals == turn {
                    chmod(&skills, 0o400);
                }
            });
            chmod(&skills, 0o755);
            assert_eq!(case.state(), Some(RunState::Unknown), "{done:?}");
            assert_eq!(done.exit, Some(6));
            assert_eq!(case.reconcile(&[]).status.code(), Some(0));
            case.check(None);
        }
    }

    /// The user has the file open while its version goes away.
    #[test]
    fn an_edit_after_the_undo_is_told() {
        let case = Case::new(Kind::Install);
        kill_when(&case, |_, h| h.change(1) == ChangeState::Done);
        let mut edited = None;
        let done = case.watch_reconcile(|_, history| {
            if history.change(1) == ChangeState::Undone && edited.is_none() {
                edited = act(&case.world, &case.plan, Act::EditNew(1));
            }
        });
        let release = edited.unwrap().parent().unwrap().to_owned();
        let report = done.report();
        assert_eq!(report.state, Some(RunState::Conflict));
        assert_eq!(report.left_alone.paths, [release.to_str().unwrap()]);
    }

    /// Two people or programs can repair at the same time.
    #[test]
    fn a_run_that_another_process_has_just_finished_is_not_finished_again() {
        let case = Case::new(Kind::Install);
        kill_when(&case, is_halfway);
        let run = case.plan.run.as_str();
        let terminal = quickly(
            case.world.command(&["reconcile", run]),
            &[("FLEET_PAUSE_AT", "1".into())],
        );
        assert_eq!(terminal.pause().unwrap(), "before taking the lock");
        assert_eq!(case.reconcile(&[]).status.code(), Some(0));
        let before = (case.world.state(), case.world.untouched());
        terminal.answer("\n");
        let done = terminal.end();
        assert_eq!(done.exit, Some(0));
        let text = done.text();
        assert!(text.starts_with("This run was finished before."), "{text}");
        assert_eq!((case.world.state(), case.world.untouched()), before);
    }

    /// A folder above it moved. The records are about the old path.
    #[test]
    fn recovery_does_not_follow_a_folder_to_another_place() {
        let (world, skills) = below_home();
        let plan = world.planned();
        let case = Case {
            kind: Kind::Install,
            world,
            plan,
            before: Vec::new(),
            others: Vec::new(),
            folder: None,
        };
        kill_when(&case, |_, h| h.change(1) == ChangeState::Done);
        move_home(&case.world);
        let before = (case.world.state(), snapshot(&case.world.path("moved")));
        let (text, out) = case.world.both(&["reconcile", case.plan.run.as_str()]);
        let Failure { error, action } = decode(&out.stdout).unwrap();
        assert_eq!(error.code, ErrorCode::OutcomeUnknown);
        let (began, can_repeat) = (Began::Unknown, false);
        assert_eq!(action, Some(Action { began, can_repeat }));
        assert!(text.contains(skills.to_str().unwrap()), "{text}");
        // An empty folder would not help here.
        assert!(!text.contains("empty folder"), "{text}");
        let after = (case.world.state(), snapshot(&case.world.path("moved")));
        assert_eq!(after, before);
        fs::remove_file(case.world.path("home")).unwrap();
        fs::rename(case.world.path("moved"), case.world.path("home")).unwrap();
        assert_eq!(case.reconcile(&[]).status.code(), Some(0));
        assert_eq!(case.state(), Some(RunState::RolledBack));
        assert_eq!(names(&skills), [""; 0]);
    }

    /// A run that ended as a conflict stands in the way, and nobody is sent to a
    /// rollback that is not possible.
    #[test]
    fn a_conflict_is_never_offered_a_rollback() {
        let world = World::new();
        let first = applied_other(&world).run;
        world.pin("2.0.0");
        let plan = world.planned();
        let case = Case {
            kind: Kind::Install,
            world,
            plan,
            before: Vec::new(),
            others: Vec::new(),
            folder: None,
        };
        kill_when(&case, |_, h| h.change(1) == ChangeState::Done);
        let (world, run) = (&case.world, &case.plan.run);
        let file = world.release("other").join("SKILL.md");
        let was = fs::read(&file).unwrap();
        edit(&file);
        assert_eq!(reconciled(world, run).state, Some(RunState::Conflict));
        mend(&file, &was);
        let inspect = format!("'fleet inspect {run}'");
        let (text, out) = world.both(&["rollback", run.as_str()]);
        assert_eq!(out.status.code(), Some(5));
        assert!(text.contains(&inspect), "{text}");
        let (code, why) = refusal(world, &first);
        assert_eq!(code, ErrorCode::OutdatedPlan);
        for part in [run.as_str(), "cannot be rolled back", &inspect] {
            assert!(why.contains(part), "{why}");
        }
        assert!(!why.contains("fleet rollback"), "{why}");
    }

    /// Puts the contents back that a release had.
    fn mend(file: &Path, was: &[u8]) {
        force(file.parent().unwrap(), || {
            fs::remove_file(file).unwrap();
            fs::write(file, was).unwrap();
            chmod(file, 0o444);
        });
    }

    /// Going back would take our own link away, and with it the only way to an
    /// edit that somebody made in the new version.
    #[test]
    fn an_edited_version_stays_in_sight() {
        for kind in KINDS {
            // The second change of a rollback leaves no version behind.
            let number = if kind.is_back() { 1 } else { 2 };
            let case = Case::new(kind);
            let place = move_mine_away(&case, number);
            let new = link_text(&place).unwrap();
            let edited = act(&case.world, &case.plan, Act::EditNew(number)).unwrap();
            let report = reconciled(&case.world, &case.plan.run);
            assert_eq!(report.state, Some(RunState::Conflict));
            assert_eq!(link_text(&place), Some(new.clone()));
            assert_eq!(fs::read(edited).unwrap(), MINE.as_bytes());
            let spare = case.spare(number);
            assert_eq!(fs::read(&spare).unwrap(), MINE.as_bytes());
            for path in [place.to_str().unwrap(), spare.to_str().unwrap(), &new] {
                assert!(
                    report.left_alone.paths.iter().any(|p| p == path),
                    "{path}: {report:?}"
                );
            }
        }
    }

    /// A flush that fails is never called a success, and the next try works.
    #[test]
    fn a_failed_flush_during_recovery_is_told_and_can_be_tried_again() {
        let work: Vec<_> = moments(false)
            .into_iter()
            .step_by(if is_all() { 1 } else { 10 })
            .collect();
        let failures = std::sync::atomic::AtomicUsize::new(0);
        all(&work, |&(kind, disturb, kill)| {
            for rest in ["", "-"] {
                // The one that only removes the name of a run that is over.
                let mut quiet = 0;
                for number in 1.. {
                    let case = Case::new(kind);
                    case.kill(disturb, kill);
                    let was_final = case.state().is_some_and(RunState::is_final);
                    let out = case.reconcile(&[("FLEET_FAIL_AT", format!("{number}{rest}"))]);
                    if !stderr(&out).contains("a flush failed") {
                        assert!(matches!(out.status.code(), Some(0 | 5)), "{out:?}");
                        break;
                    }
                    assert!(!was_final);
                    failures.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    match out.status.code() {
                        Some(0 | 5) if case.state().unwrap().is_final() => {
                            let report: RunReport = decode(&out.stdout).unwrap();
                            // A record that could not be written: then everything
                            // was put back, for that reason.
                            let is_told = report.reason.is_some_and(|reason| {
                                let is_undone = report.state == Some(RunState::RolledBack);
                                is_undone && reason.code == ErrorCode::Internal
                            });
                            quiet += u32::from(!is_told);
                        }
                        code => {
                            let Failure { error, .. } = decode(&out.stdout).unwrap();
                            assert_eq!(code, Some(error.code.exit_code().into()));
                            assert!(matches!(code, Some(1 | 6)), "{out:?}");
                        }
                    }
                    case.reconcile(&[]);
                    let what = found(&case, disturb);
                    case.check(what.as_ref().map(|(act, at)| (*act, at.as_path())));
                }
                assert!(quiet <= 1, "{quiet} failures were not told");
            }
        });
        let failures = failures.into_inner();
        let least = if is_all() { 300 } else { 140 };
        assert!(failures > least, "{failures}");
    }

    /// Stops the process for good at the first step for which this is true.
    fn kill_when(case: &Case, mut is_there: impl FnMut(&str, &History) -> bool) {
        let mut terminal = quick(&case.world, &case.plan, &[("FLEET_PAUSE_AT", "1-".into())]);
        loop {
            let name = terminal.pause().expect("the step was not there");
            if case
                .history()
                .is_some_and(|history| is_there(&name, &history))
            {
                break;
            }
            terminal.answer("\n");
        }
        terminal.child.kill().unwrap();
        terminal.end();
    }

    /// The second link has just been moved.
    fn is_halfway(name: &str, history: &History) -> bool {
        history.change(2) == ChangeState::Intended && CHANGED.contains(&name)
    }

    #[test]
    fn a_folder_that_is_away_keeps_the_run_open() {
        for kind in KINDS {
            let case = Case::new(kind);
            kill_when(&case, is_halfway);
            let [skills, away] = ["skills", "away"].map(|name| case.world.path(name));
            let run = case.plan.run.as_str();
            fs::rename(&skills, &away).unwrap();
            let before = (case.world.state(), snapshot(&away));
            let (text, out) = case.world.both(&["reconcile", run]);
            let Failure { error, .. } = decode(&out.stdout).unwrap();
            let expected = (ErrorCode::OutcomeUnknown, Some(6));
            assert_eq!((error.code, out.status.code()), expected);
            for part in [
                skills.to_str().unwrap(),
                "connect that",
                "make an empty folder",
                run,
            ] {
                assert!(text.contains(part), "{text}");
            }
            assert_eq!((case.world.state(), snapshot(&away)), before);
            fs::rename(&away, &skills).unwrap();
            // All of it was made, so nothing has to be put back.
            assert_eq!(case.reconcile(&[]).status.code(), Some(0));
            assert_eq!(case.check(None), RunState::Committed);
            case.go_on();
        }
        // It is gone for good.
        let case = Case::new(Kind::Install);
        kill_when(&case, is_halfway);
        fs::rename(case.world.path("skills"), case.world.path("away")).unwrap();
        fs::create_dir(case.world.path("skills")).unwrap();
        let report = reconciled(&case.world, &case.plan.run);
        assert_eq!(report.state, Some(RunState::Conflict));
        assert_eq!(untimed(&case.world), []);
        assert_eq!(
            quick(&case.world, &case.world.planned(), &[]).end().exit,
            Some(0)
        );
    }

    /// Restored from a backup, or on a disk with another number since a restart.
    #[test]
    fn the_same_folder_with_another_inode_is_recovered() {
        for kind in KINDS {
            for is_early in [true, false] {
                let case = Case::new(kind);
                kill_when(&case, |name, history| match is_early {
                    true => history.change(1) == ChangeState::Done,
                    false => is_halfway(name, history),
                });
                let [skills, copy, old] =
                    ["skills", "copy", "old"].map(|name| case.world.path(name));
                let mut copied = std::process::Command::new("cp");
                let copied = copied.arg("-RpP").args([&skills, &copy]).status().unwrap();
                assert!(copied.success());
                fs::rename(&skills, &old).unwrap();
                fs::rename(&copy, &skills).unwrap();
                let kept = snapshot(&old);
                // The times of the user's items in a copy can be rounded.
                let case = Case {
                    others: bystanders_now(&skills),
                    ..case
                };
                // The folder that was given back is another one now, so it stays.
                if kind == Kind::GiveSame && !is_early {
                    let place = skills.join("other");
                    let was = snapshot(&place);
                    assert_eq!(case.reconcile(&[]).status.code(), Some(5));
                    assert_eq!(case.state(), Some(RunState::Conflict));
                    assert_eq!((snapshot(&place), snapshot(&old)), (was, kept));
                    continue;
                }
                assert_eq!(case.reconcile(&[]).status.code(), Some(0));
                let expected = match is_early {
                    true => RunState::RolledBack,
                    false => RunState::Committed,
                };
                assert_eq!(case.check(None), expected);
                assert_eq!(snapshot(&old), kept);
                case.go_on();
            }
        }
    }

    /// Somebody took the place of a link, and nothing tells any more whether it
    /// was made. That is never "no link was changed".
    #[test]
    fn what_nobody_can_tell_ends_as_a_conflict() {
        // Of a folder of the user, the state folder tells it.
        for kind in KINDS.into_iter().filter(|kind| *kind != Kind::Same) {
            let case = Case::new(kind);
            kill_when(&case, |_, history| {
                history.change(1) == ChangeState::Intended
            });
            let at = act(&case.world, &case.plan, Act::File(1)).unwrap();
            let report = reconciled(&case.world, &case.plan.run);
            assert_eq!(report.state, Some(RunState::Conflict));
            assert_eq!(report.left_alone.paths, [at.to_str().unwrap()]);
            assert_eq!(fs::read(at).unwrap(), MINE.as_bytes());
            let why = report.reason.unwrap().to_string();
            for part in ["the run was interrupted before", "not of this run"] {
                assert!(why.contains(part), "{why}");
            }
        }
    }

    /// The folder was compared, and then somebody was faster than the switch, or wrote in
    /// it right after that. This also happens to a run that is killed at that moment.
    #[test]
    fn a_folder_that_changes_during_the_switch_goes_back() {
        let kept = |case: &Case| case.world.root().join("kept").join(case.plan.run.as_str());
        let steps = [
            "after making a link in the state folder",
            "after taking something over",
        ];
        for (step, is_killed, is_replaced) in [
            (steps[0], false, false),
            (steps[0], false, true),
            (steps[1], false, false),
            (steps[1], true, false),
        ] {
            let case = Case::new(Kind::Same);
            let place = case.world.skill("other");
            let there = match step == steps[0] {
                true => place.clone(),
                false => kept(&case).join("other"),
            };
            let mut now = None;
            let mut disturb = |name: &str| {
                if name != step || now.is_some() {
                    return;
                }
                match is_replaced {
                    true => drop(act(&case.world, &case.plan, Act::Folder(1))),
                    false => fs::write(there.join("SKILL.md"), MINE).unwrap(),
                }
                now = item(&there);
            };
            let report = if is_killed {
                kill_when(&case, |name, _| name == step);
                disturb(step);
                reconciled(&case.world, &case.plan.run)
            } else {
                case.watch(|name, _| disturb(name)).report()
            };
            assert_eq!(report.state, Some(RunState::Conflict), "{report:?}");
            let why = report.reason.unwrap().to_string();
            assert!(why.contains("it was put back"), "{why}");
            assert_eq!((now.is_some(), item(&place)), (true, now));
            assert_eq!(case.now()[1], case.before[1]);
            assert_eq!(case.now()[0].1, None);
            assert!(!kept(&case).exists());
            assert_eq!(item(&case.world.path("bin")).is_some(), is_replaced);
        }
    }

    /// Something new got the name. That stays, and the folder stays where it is kept.
    #[test]
    fn nothing_is_overwritten_when_a_folder_goes_back() {
        let looks = "before giving something back";
        let looked = "after looking where something goes back to";
        for (step, is_moved) in [(looks, false), (looked, false), (looks, true)] {
            let case = Case::new(Kind::GiveSame);
            let run = case.plan.body.changes[1].kept.clone().unwrap().run.unwrap();
            let there = case.world.root().join(format!("kept/{run}/other"));
            let (was, place) = (item(&there), case.world.skill("other"));
            assert_eq!(was, case.folder);
            let report = if is_moved {
                // Fleet was killed right after it moved both.
                kill_when(&case, |name, _| name == step);
                fs::remove_file(&place).unwrap();
                fs::rename(&there, &place).unwrap();
                fs::write(&there, MINE).unwrap();
                reconciled(&case.world, &case.plan.run)
            } else {
                let mut turns = 0;
                let done = case.watch(|name, _| {
                    if name == step && turns == 0 {
                        act(&case.world, &case.plan, Act::File(2)).unwrap();
                        turns += 1;
                    }
                });
                done.report()
            };
            // It was in the wrong place for a moment, or was not touched.
            let state = match is_moved || step == looked {
                true => RunState::Conflict,
                false => RunState::RolledBack,
            };
            assert_eq!(report.state, Some(state), "{report:?}");
            let why = report.reason.as_ref().unwrap().to_string();
            assert!(why.contains(there.to_str().unwrap()), "{why}");
            assert_eq!(fs::read(&place).unwrap(), MINE.as_bytes());
            assert_eq!(item(&there), was);
            let told = place.to_str().unwrap().to_owned();
            assert!(report.left_alone.paths.contains(&told), "{report:?}");
            assert_eq!(case.now()[0], case.before[0]);
        }
    }

    /// The name was taken between the plan and the first step.
    #[test]
    fn a_rollback_that_cannot_start_says_where_the_folder_is() {
        let case = Case::new(Kind::GiveSame);
        let run = case.plan.body.changes[1].kept.clone().unwrap().run.unwrap();
        let there = case.world.root().join(format!("kept/{run}/other"));
        let place = act(&case.world, &case.plan, Act::File(2)).unwrap();
        let report = quick(&case.world, &case.plan, &[]).end().report();
        assert_eq!(report.state, Some(RunState::Abandoned), "{report:?}");
        let why = report.reason.unwrap().to_string();
        assert!(why.contains(there.to_str().unwrap()), "{why}");
        assert_eq!(fs::read(&place).unwrap(), MINE.as_bytes());
        assert_eq!(item(&there), case.folder);
    }

    /// After the switch, before the run is committed: the folder was taken out of the state
    /// folder, or something new got the name.
    #[test]
    fn a_run_does_not_commit_if_the_folder_or_the_link_is_gone() {
        for is_taken in [true, false] {
            let case = Case::new(Kind::Same);
            let there = case.world.root().join("kept").join(case.plan.run.as_str());
            let there = there.join("other");
            let (bin, place) = (case.world.path("bin"), case.world.skill("other"));
            let mut turns = 0;
            let done = case.watch(|_, history| {
                let is_switched = history.is_some_and(|h| h.run().state == RunState::Verifying);
                if !is_switched || turns > 0 {
                    return;
                }
                turns += 1;
                match is_taken {
                    true => fs::rename(&there, &bin).unwrap(),
                    false => drop(act(&case.world, &case.plan, Act::File(1))),
                }
            });
            let report = done.report();
            assert_eq!(
                (turns, report.state),
                (1, Some(RunState::Conflict)),
                "{report:?}"
            );
            let why = report.reason.as_ref().unwrap().to_string();
            let told = there.to_str().unwrap().to_owned();
            let is_told = report.left_alone.paths.contains(&told);
            if is_taken {
                assert!(why.contains("not in the state folder any more"), "{why}");
                assert_eq!((is_told, item(&bin)), (false, case.folder.clone()));
            } else {
                assert!(is_told && why.contains(&told), "{report:?}");
                assert_eq!(fs::read(&place).unwrap(), MINE.as_bytes());
                assert_eq!(item(&there), case.folder);
            }
        }
    }

    /// Fleet moved a file that got the name just before that, and was killed.
    #[test]
    fn a_file_that_was_taken_by_mistake_goes_back() {
        let case = Case::new(Kind::Same);
        kill_when(&case, |name, _| {
            name == "after making a link in the state folder"
        });
        let place = act(&case.world, &case.plan, Act::File(1)).unwrap();
        let there = case.world.root().join("kept").join(case.plan.run.as_str());
        let there = there.join("other");
        let link = fs::read_link(&there).unwrap();
        fs::rename(&place, &there).unwrap();
        symlink(link, &place).unwrap();
        let report = reconciled(&case.world, &case.plan.run);
        assert_eq!(report.state, Some(RunState::Conflict), "{report:?}");
        assert_eq!(fs::read(&place).unwrap(), MINE.as_bytes());
        assert!(!there.parent().unwrap().exists());
    }

    /// The steps of `docs/recovery.md` for a journal that no backup has.
    #[test]
    fn a_damaged_journal_of_a_half_made_run_can_be_moved_away() {
        let case = Case::new(Kind::Install);
        kill_when(&case, is_halfway);
        let (world, run) = (&case.world, case.plan.run.as_str());
        let records = world.root().join("runs").join(run);
        fs::write(records.join(names(&records).last().unwrap()), "{}").unwrap();
        let before = (world.state(), world.untouched());
        let error = world.error(&["reconcile", run]);
        assert_eq!(error, (ErrorCode::DamagedJournal, Some(5)));
        assert_eq!((world.state(), world.untouched()), before);

        let aside = world.path("aside");
        fs::create_dir(&aside).unwrap();
        for (number, from) in [
            records,
            world.root().join(format!("plans/{run}.json")),
            world.root().join("open.json"),
        ]
        .iter()
        .enumerate()
        {
            fs::rename(from, aside.join(number.to_string())).unwrap();
        }
        let skills = world.path("skills");
        let left = names(&skills);
        for name in left
            .iter()
            .filter(|n| n.starts_with(&format!(".fleet-{run}-")))
        {
            assert!(link_text(&skills.join(name)).is_some());
            fs::remove_file(skills.join(name)).unwrap();
        }
        // Fleet cannot prove any more that it made these.
        let Outcome::Refused(refusals) = world.outcome() else {
            panic!()
        };
        assert_eq!(refusals.len(), 2);
        for refusal in refusals {
            assert_eq!(refusal.reason.code, ErrorCode::NotManaged);
            assert!(link_text(Path::new(&refusal.path)).is_some());
            fs::remove_file(refusal.path).unwrap();
        }
        assert_eq!(quick(world, &world.planned(), &[]).end().exit, Some(0));
        assert_eq!(bystanders_now(&skills), case.others);
        let old = case.plan.body.changes[1].before.as_ref().unwrap();
        let package = case.plan.body.package(&case.plan.body.changes[1].name, old);
        world
            .store()
            .verify_release(old, &package.unwrap().files)
            .unwrap();
    }

    /// Nothing shows that the last record is gone. Fleet then does not know that it
    /// began the change, but it still says that the link is not as before.
    #[test]
    fn what_a_lost_last_record_hides_is_still_named() {
        let case = Case::new(Kind::Install);
        kill_when(&case, is_halfway);
        let records = case.world.root().join("runs").join(case.plan.run.as_str());
        fs::remove_file(records.join(names(&records).last().unwrap())).unwrap();
        let report = reconciled(&case.world, &case.plan.run);
        assert_eq!(report.state, Some(RunState::RolledBack));
        let place = case.world.skill("format-note");
        let named = [place, case.spare(2)].map(|path| path.to_str().unwrap().to_owned());
        assert_eq!(report.left_alone.paths, named);
    }

    /// Another state folder can be used for the same skills folder.
    #[test]
    fn a_folder_that_another_process_changes_is_left_alone() {
        let case = Case::new(Kind::Install);
        kill_when(&case, is_halfway);
        let folder = fs::File::open(case.world.path("skills")).unwrap();
        flock(&folder, FlockOperation::LockExclusive).unwrap();
        is_busy(&case.world, &case.plan.run);
        drop(folder);
        assert_eq!(case.reconcile(&[]).status.code(), Some(0));
        assert_eq!(case.check(None), RunState::Committed);
    }

    /// As long as nothing can be put back, the run stays open, and a new try does
    /// not write that down again.
    #[test]
    fn an_unknown_outcome_can_be_settled_later() {
        for kind in KINDS {
            let case = Case::new(kind);
            kill_when(&case, |_, history| history.change(1) == ChangeState::Done);
            let skills = case.world.path("skills");
            // Nobody can tell whether there is an edit in a release that Fleet
            // cannot read.
            let release = |number: usize| {
                let change: &LinkChange = &case.plan.body.changes[number];
                let tree = change.after.as_ref().unwrap();
                Path::new(&case.plan.body.releases).join(tree.hex())
            };
            chmod(&release(0), 0o000);
            let links = snapshot(&skills);
            assert_eq!(case.reconcile(&[]).status.code(), Some(6));
            assert_eq!(case.state(), Some(RunState::Unknown));
            assert_eq!(snapshot(&skills), links);
            let state = case.history();
            let (text, out) = case.world.both(&["reconcile", case.plan.run.as_str()]);
            let Failure { error, .. } = decode(&out.stdout).unwrap();
            assert_eq!(error.code, ErrorCode::OutcomeUnknown);
            let link = case.world.skill(case.plan.body.changes[0].name.as_str());
            let why = format!("{} was not put back", link.display());
            for part in ["is still not finished", &why] {
                assert!(text.contains(part), "{text}");
            }
            assert_eq!(case.history(), state);
            chmod(&release(0), 0o555);
            assert_eq!(case.reconcile(&[]).status.code(), Some(0));
            assert_eq!(case.check(None), RunState::RolledBack);
            case.go_on();
        }
    }

    /// The second change was made, but its old link could not be removed. The
    /// first one was undone already, so the second one has to go back too.
    #[test]
    fn a_change_that_seemed_to_fail_is_taken_back() {
        for (kind, is_edited) in [
            (Kind::Install, false),
            (Kind::Back, false),
            (Kind::TakeOver, false),
            (Kind::GiveBack, false),
            (Kind::Same, false),
            (Kind::Install, true),
        ] {
            let case = Case::new(kind);
            let skills = case.world.path("skills");
            let mut turns = 0;
            let done = case.watch(|name, history| {
                let is_changing = history.is_some_and(|h| h.change(2) == ChangeState::Intended);
                match (turns, name) {
                    (0, "before removing a link") if is_changing => chmod(&skills, 0o555),
                    (1, _) => chmod(&skills, 0o755),
                    _ => return,
                }
                turns += 1;
            });
            assert_eq!(turns, 2);
            assert_eq!(done.report().state, Some(RunState::Unknown), "{done:?}");
            let states = case.history().unwrap().changes().to_vec();
            assert_eq!(states, [ChangeState::Undone, ChangeState::Intended]);
            if is_edited {
                // It cannot be taken back, and that is no success.
                act(&case.world, &case.plan, Act::EditNew(2)).unwrap();
                let report = reconciled(&case.world, &case.plan.run);
                assert_eq!(report.state, Some(RunState::Conflict));
                assert_eq!(case.now()[1], case.after()[1]);
                continue;
            }
            // Killed at every step of it.
            for at in 1.. {
                assert!(at < 100, "it never ends");
                if case
                    .reconcile(&[("FLEET_CRASH_AT", at.to_string())])
                    .status
                    .success()
                {
                    break;
                }
            }
            assert_eq!(case.check(None), RunState::RolledBack);
            case.go_on();
        }
    }

    /// One story over everything: versions come and go, every process dies once,
    /// and a user edits something in between.
    #[test]
    fn nothing_is_lost_or_done_twice_over_many_runs() {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut world = World::new();
        world.pin_alone("1.0.0");
        bystanders(&world);
        let others = bystanders_now(&world.path("skills"));
        let own = untimed(&world);
        let mut versions = vec![(applied(&world), untimed(&world))];
        for (number, version) in ["2.0.0", "3.0.0", "4.0.0"].into_iter().enumerate() {
            world.pin(version);
            // It dies after the first change, so all of it is put back.
            let plan = world.planned();
            let case = Case {
                kind: Kind::Install,
                before: Vec::new(),
                others: others.clone(),
                folder: None,
                world,
                plan,
            };
            kill_when(&case, |_, history| history.change(1) == ChangeState::Done);
            let report = reconciled(&case.world, &case.plan.run);
            assert_eq!(report.state, Some(RunState::RolledBack));
            world = case.world;
            assert_eq!(untimed(&world), versions[number].1);
            // The same approval does nothing any more.
            let again = apply(&world, &report.run);
            assert_eq!(
                (again.exit, untimed(&world)),
                (Some(5), versions[number].1.clone())
            );
            let plan = applied(&world);
            versions.push((plan, untimed(&world)));
        }

        // An edit in the newest version stops the way back, until it is undone.
        let file = world.release("format-note").join("SKILL.md");
        let was = fs::read(&file).unwrap();
        edit(&file);
        let edited = fs::read(&file).unwrap();
        let mut run = versions[3].0.run.clone();
        assert_eq!(refused(&world, &run)[0].0, ErrorCode::ModifiedRelease);
        assert_eq!(fs::read(&file).unwrap(), edited);
        mend(&file, &was);

        // Back and forth between the last two versions, and then back through all
        // of them. Each rollback dies when all links are changed, and is then
        // finished.
        for turn in 0..6 {
            if turn > 2 {
                run = versions[5 - turn].0.run.clone();
            }
            let mut terminal = quickly(
                rolling_back(&world, &run),
                &[("FLEET_PAUSE_AT", "1-".into())],
            );
            let new = loop {
                terminal.pause().expect("the step was not there");
                let open = world.store().unsettled_run().unwrap();
                let open = open.filter(|r| state_of(&world, r) == Some(RunState::Verifying));
                if let Some(new) = open {
                    break new;
                }
                terminal.answer("\n");
            };
            terminal.child.kill().unwrap();
            terminal.end();
            assert_eq!(world.error(&PLAN).0, ErrorCode::UnsettledRun);
            assert_eq!(reconciled(&world, &new).state, Some(RunState::Committed));
            let expected = match turn {
                0..3 => &versions[2 + turn % 2].1,
                5 => &own,
                _ => &versions[4 - turn].1,
            };
            assert_eq!(untimed(&world), *expected);
            run = new;
        }
        assert_eq!(bystanders_now(&world.path("skills")), others);
        // Every version is still there.
        for (plan, _) in &versions {
            for package in &plan.body.packages {
                let store = world.store();
                store.verify_release(&package.tree, &package.files).unwrap();
            }
        }
    }
}
