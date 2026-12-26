//! `fleet sync --only`: some skills on some computers, after a yes to exactly that. And
//! `fleet syncs`, which finds it again.

use fleet::config::Location;
use fleet::review::{Review, choose};
use fleet::sync::Goal;
use fleet::syncs::{Did, Syncs};

use super::*;

const DESK: &str = "desk/codex/example/other";
const LAPTOP: &str = "laptop/codex/example/other";

fn args<'a>(goals: &[&'a str], more: &[&'a str]) -> Vec<&'a str> {
    let goals = goals.iter().flat_map(|goal| ["--only", *goal]);
    [&["sync"], &goals.collect::<Vec<_>>()[..], more].concat()
}

fn review(world: &World, goals: &[&str]) -> Review {
    let out = world.fleet(&args(goals, &["--review", "--json"]));
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    decode(&out.stdout).unwrap()
}

fn confirm(world: &World, goals: &[&str], review: &Review) -> Output {
    let code = review.approval_code.as_ref().unwrap();
    world.fleet(&args(goals, &["--yes", code, "--json"]))
}

fn code_of(out: &Output) -> ErrorCode {
    decode::<Error>(&out.stdout).unwrap().code
}

fn syncs(world: &World) -> Syncs {
    decode(&world.fleet(&["syncs", "--json"]).stdout).unwrap()
}

/// Newer files for both skills, which nobody pinned yet.
fn edit(world: &World) {
    for name in ["format-note", "other"] {
        let file = world.path(&format!("src/{name}/SKILL.md"));
        fs::write(file, format!("{name} 2.0.0 SKILL.md\n")).unwrap();
    }
}

#[test]
fn only_what_was_chosen_goes_to_the_computer_that_was_chosen() {
    let two = two();
    assert_eq!(sync(&two.desk).0, Some(0));
    edit(&two.desk);
    let kept = |world: &World| {
        let mut found = snapshot(&world.path("."));
        found.retain(|file| !file.contains("/ssh/"));
        found
    };
    let before = [&two.desk, &two.laptop].map(kept);
    let shown = review(&two.desk, &[LAPTOP]);
    assert_eq!([&two.desk, &two.laptop].map(kept), before);
    let question = shown.question.as_ref().unwrap();
    assert!(
        question.contains("laptop\n  place: example/other for codex"),
        "{question}"
    );
    assert!(question.contains("fleet.lock gets the new files of example/other."));
    assert!(!question.contains("format-note"), "{question}");

    let (exit, done) = read(&confirm(&two.desk, &[LAPTOP], &shown));
    assert_eq!((exit, outcomes(&done)), (Some(0), vec![Outcome::Changed]));
    assert_eq!(done.pinned.len(), 1);
    let [old, new] = ["1.0.0", "2.0.0"].map(|v| Some(v.to_owned()));
    assert_eq!(versions(&two.laptop), [old.clone(), new.clone()]);
    assert_eq!(versions(&two.desk), [old.clone(), old.clone()]);
    // Nothing is left to ask about, and an old yes is worth nothing.
    let again = review(&two.desk, &[LAPTOP]);
    assert_eq!((again.question, again.approval_code), (None, None));
    let out = confirm(&two.desk, &[LAPTOP], &shown);
    assert_eq!(code_of(&out), ErrorCode::NotApproved);

    // It can be found again and undone.
    let all = syncs(&two.desk);
    assert_eq!(Some(&all.syncs[0].id), done.id.as_ref());
    assert!(all.syncs[0].at_ms >= all.syncs[1].at_ms && all.syncs[1].at_ms.is_some());
    let [run] = &all.syncs[0].runs[..] else {
        panic!("{all:?}")
    };
    assert_eq!((run.target.as_str(), run.did), ("laptop", Some(Did::Place)));
    let (exit, undone) = undo(&two.desk, &done.id);
    assert_eq!(exit, Some(0), "{undone:?}");
    assert_eq!(versions(&two.laptop), [old.clone(), old]);
    let all = syncs(&two.desk);
    assert_eq!(all.syncs[0].runs[0].did, Some(Did::Undo));
    assert_eq!(all.syncs[1].undone_by, undone.id);
    assert_eq!(all.syncs[2].undone_by, None);
}

#[test]
fn a_yes_is_only_for_what_was_shown() {
    let world = one();
    let out = world.fleet(&args(&[DESK], &["--json"]));
    assert_eq!(
        (code_of(&out), out.status.code()),
        (ErrorCode::ApprovalRequired, Some(4))
    );
    let shown = review(&world, &[DESK]);
    edit(&world);
    let before = snapshot(&world.path("."));
    let out = confirm(&world, &[DESK], &shown);
    assert_eq!(
        (code_of(&out), out.status.code()),
        (ErrorCode::NotApproved, Some(4))
    );
    assert_eq!(snapshot(&world.path(".")), before);
    // Not for another choice either.
    let shown = review(&world, &[DESK]);
    let out = confirm(&world, &["desk/codex/example/format-note"], &shown);
    assert_eq!(code_of(&out), ErrorCode::NotApproved);
    // What is changed next to it does not matter.
    fs::write(world.path("src/format-note/SKILL.md"), "3").unwrap();
    assert_eq!(read(&confirm(&world, &[DESK], &shown)).0, Some(0));
    assert_eq!(versions(&world), [None, Some("2.0.0".into())]);
}

/// Between the yes and the lock file.
#[test]
fn files_that_change_at_the_last_moment_are_not_pinned() {
    let world = one();
    edit(&world);
    let config = world.path("fleet.toml").into();
    let location = Location::choose(Some(config), None, None).unwrap();
    let goal: Goal = (
        "desk".parse().unwrap(),
        "codex".parse().unwrap(),
        "example/other".parse().unwrap(),
    );
    let chosen = choose(&location, &[goal].into()).unwrap();
    let lock = fs::read(world.path("fleet.lock")).unwrap();
    fs::write(world.path("src/other/SKILL.md"), "worse").unwrap();
    let pinned = chosen.pin(&location).unwrap();
    assert!(pinned.checked.desired.is_none());
    assert_eq!(fs::read(world.path("fleet.lock")).unwrap(), lock);
}

#[test]
fn what_somebody_edited_stays_and_the_rest_goes_on() {
    let world = one();
    assert_eq!(sync(&world).0, Some(0));
    edit(&world);
    let file = world.release("other").join("SKILL.md");
    chmod(&file, 0o644);
    fs::write(&file, "mine").unwrap();
    let shown = review(&world, &[DESK]);
    let [skill] = &shown.computers[0].skills[..] else {
        panic!("{shown:?}")
    };
    assert_eq!(skill.outcome, Outcome::Refused);
    assert_eq!(
        skill.reason.as_ref().unwrap().code,
        ErrorCode::ModifiedRelease
    );
    assert!(shown.approval_code.is_none());
    let out = world.fleet(&args(&[DESK], &["--json"]));
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine");

    // One that requires it cannot be placed without it.
    let world = World::new();
    assert_eq!(sync(&world).0, Some(0));
    edit(&world);
    fs::remove_file(world.skill("other")).unwrap();
    fs::create_dir(world.skill("other")).unwrap();
    let shown = review(&world, &["desk/codex/example/format-note"]);
    let [skill] = &shown.computers[0].skills[..] else {
        panic!("{shown:?}")
    };
    assert_eq!(skill.outcome, Outcome::Refused);
    assert_eq!(skill.reason.as_ref().unwrap().code, ErrorCode::NotManaged);
}

#[test]
fn a_computer_that_is_off_keeps_nobody_waiting() {
    let two = two();
    configure(&two, "no-such-program");
    let goals = [DESK, LAPTOP];
    let shown = review(&two.desk, &goals);
    let [desk, laptop] = &shown.computers[..] else {
        panic!("{shown:?}")
    };
    assert_eq!(desk.skills[0].outcome, Outcome::Planned);
    assert!(laptop.error.is_some() && laptop.skills.is_empty());
    // If it is back it would get something too, and nobody said yes to that.
    configure(&two, "fleet");
    let out = confirm(&two.desk, &goals, &shown);
    assert_eq!(code_of(&out), ErrorCode::NotApproved);
    configure(&two, "no-such-program");
    let (exit, done) = read(&confirm(&two.desk, &goals, &shown));
    assert_eq!(exit, Some(0), "{done:?}");
    let targets: Vec<_> = done.computers.iter().map(|c| c.target.as_str()).collect();
    assert_eq!(targets, ["desk"]);
    assert_eq!(versions(&two.laptop), [None, None]);
}

#[test]
fn a_skill_that_others_need_goes_with_them() {
    let world = World::new();
    let shown = review(&world, &[DESK]);
    let [skill] = &shown.computers[0].skills[..] else {
        panic!("{shown:?}")
    };
    assert_eq!(skill.skill.to_string(), SKILL);
    assert_eq!(skill.items.len(), 2);
    assert_eq!(read(&confirm(&world, &[DESK], &shown)).0, Some(0));
    assert_eq!(versions(&world), all_at("1.0.0"));
}

#[test]
fn instructions_can_be_chosen_for_one_program() {
    let world = instructed();
    let goal = ["desk/codex/alice/instructions"];
    let shown = review(&world, &goal);
    assert!(!format!("{shown:?}").contains("Be kind"));
    assert_eq!(read(&confirm(&world, &goal, &shown)).0, Some(0));
    let there = |n| home(&world, n).exists();
    assert_eq!([there(0), there(1)], [false, true]);
}

#[test]
fn what_makes_no_sense_is_refused() {
    let world = one();
    let before = snapshot(&world.path("."));
    for (more, code) in [
        (&["--only", "desk/codex"][..], ErrorCode::Usage),
        (
            &["--only", "desk/codex/example/none"],
            ErrorCode::InvalidValue,
        ),
        (
            &["--only", "desk/claude/example/other"],
            ErrorCode::InvalidValue,
        ),
        (&["--only", DESK, "--dry-run"], ErrorCode::Usage),
        (&["--only", DESK, "--take-over"], ErrorCode::Usage),
        (&["--only", DESK, "--target", "desk"], ErrorCode::Usage),
        (
            &["--only", DESK, "--review", "--yes", "12345678"],
            ErrorCode::Usage,
        ),
        (&["--review"], ErrorCode::Usage),
        (&["--yes", "12345678"], ErrorCode::Usage),
    ] {
        let out = world.fleet(&[&["sync", "--json"], more].concat());
        assert_eq!(code_of(&out), code, "{more:?} {out:?}");
    }
    assert!(
        !world
            .fleet(&["sync", "--only", DESK, "--review"])
            .status
            .success()
    );
    assert_eq!(snapshot(&world.path(".")), before);
}

#[test]
fn a_damaged_record_does_not_hide_the_others() {
    let world = one();
    assert!(syncs(&world).syncs.is_empty());
    assert!(!world.root().exists());
    let (_, done) = sync(&world);
    let damaged = world
        .root()
        .join("syncs/0123456789abcdef0123456789abcdef.json");
    fs::write(damaged, "{").unwrap();
    let all = syncs(&world);
    assert_eq!(Some(&all.syncs[0].id), done.id.as_ref());
    assert_eq!(all.syncs[0].runs.len(), 2);
    assert_eq!(
        all.syncs[1].error.as_ref().unwrap().code,
        ErrorCode::DamagedPlan
    );
}
