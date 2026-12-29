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
    decode::<Failure>(&out.stdout).unwrap().error.code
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
    let error = chosen.pin(&location).err().unwrap();
    assert_eq!(error.code, ErrorCode::NotApproved);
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
    // It is done on the one, and that is not all that was asked.
    assert_eq!(exit, Some(5), "{done:?}");
    assert_eq!(outcomes(&done), [Outcome::Changed]);
    let [desk, laptop] = &done.computers[..] else {
        panic!("{done:?}")
    };
    assert!(desk.error.is_none() && laptop.error.is_some());
    assert_eq!((laptop.target.as_str(), laptop.not_tried), ("laptop", 1));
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

#[test]
fn what_was_left_alone_is_in_the_answer() {
    let two = two();
    assert_eq!(sync(&two.desk).0, Some(0));
    edit(&two.desk);
    let file = two.desk.release("other").join("SKILL.md");
    chmod(&file, 0o644);
    fs::write(&file, "mine").unwrap();
    let goals = [DESK, "desk/codex/example/format-note", LAPTOP];
    let shown = review(&two.desk, &goals);
    let (exit, done) = read(&confirm(&two.desk, &goals, &shown));
    assert_eq!(exit, Some(5), "{done:?}");
    let [desk, laptop] = &done.computers[..] else {
        panic!("{done:?}")
    };
    let of = |computer: &fleet::sync::Computer| -> Vec<_> {
        let skills = computer.skills.iter();
        skills.map(|s| (s.skill.to_string(), s.outcome)).collect()
    };
    assert_eq!(
        of(desk),
        [
            (SKILL.into(), Outcome::Changed),
            ("example/other".into(), Outcome::Refused)
        ]
    );
    let why = desk.skills[1].reason.as_ref().unwrap();
    assert_eq!(why.code, ErrorCode::ModifiedRelease);
    assert_eq!(of(laptop), [("example/other".into(), Outcome::Changed)]);
    assert_eq!(fs::read_to_string(&file).unwrap(), "mine");
}

/// The list only names a skill that gets its first pin on the way.
#[test]
fn a_yes_is_also_for_the_files_of_every_pin() {
    let world = World::new();
    world.configure(&[BOTH]);
    let config = world.path("mine/fleet.toml");
    let write = |name: &str, text: &str| {
        let folder = world.path("mine/skills").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("SKILL.md"), text).unwrap();
    };
    write("format-note", "format-note 1");
    write("other", "other 1");
    fs::rename(world.path("fleet.toml"), &config).unwrap();
    let ask = |more: &[&str]| {
        let config = ["--config", config.to_str().unwrap(), "--json"];
        world.fleet(&args(&[DESK], &[&config, more].concat()))
    };
    let shown: Review = decode(&ask(&["--review"]).stdout).unwrap();
    assert_eq!(shown.pinned.len(), 2);
    let code = shown.approval_code.unwrap();
    write("format-note", "worse");
    let out = ask(&["--yes", &code]);
    assert_eq!(code_of(&out), ErrorCode::NotApproved);
    assert!(!world.path("mine/fleet.lock").exists());
    write("format-note", "format-note 1");
    assert_eq!(read(&ask(&["--yes", &code])).0, Some(0));
}

#[test]
fn a_configuration_that_changes_at_the_last_moment_gets_no_pin() {
    let world = one();
    edit(&world);
    let config = world.path("fleet.toml");
    let location = Location::choose(Some(config.clone().into()), None, None).unwrap();
    let goal: Goal = (
        "desk".parse().unwrap(),
        "codex".parse().unwrap(),
        "example/other".parse().unwrap(),
    );
    let chosen = choose(&location, &[goal].into()).unwrap();
    let lock = fs::read(world.path("fleet.lock")).unwrap();
    let text = fs::read_to_string(&config).unwrap();
    let skills = world.path("skills").display().to_string();
    assert!(text.contains(&skills));
    // Another folder, and a name that does not exist.
    for (old, new) in [
        (&skills[..], &format!("{skills}-2")[..]),
        ("example/other\"]", "example/other\", \"example/typo\"]"),
    ] {
        assert!(text.contains(old));
        fs::write(&config, text.replace(old, new)).unwrap();
        let error = chosen.pin(&location).err().unwrap();
        assert_eq!(error.code, ErrorCode::NotApproved);
        assert_eq!(fs::read(world.path("fleet.lock")).unwrap(), lock);
    }
}

#[test]
fn the_last_undo_of_a_sync_is_the_one_that_is_named() {
    let world = one();
    let (_, done) = sync(&world);
    let link = world.skill("other");
    let to = fs::read_link(&link).unwrap();
    fs::remove_file(&link).unwrap();
    fs::create_dir(&link).unwrap();
    let (exit, first) = undo(&world, &done.id);
    assert_eq!(exit, Some(5), "{first:?}");
    fs::remove_dir(&link).unwrap();
    std::os::unix::fs::symlink(to, &link).unwrap();
    let (exit, second) = undo(&world, &done.id);
    assert_eq!(exit, Some(0), "{second:?}");
    assert!(first.id.is_some() && second.id.is_some() && first.id != second.id);
    let all = syncs(&world);
    let old = all
        .syncs
        .iter()
        .find(|one| one.id == *done.id.as_ref().unwrap());
    assert_eq!(old.unwrap().undone_by, second.id);
}

#[test]
fn a_lock_file_that_is_behind_by_itself_can_be_brought_in_line() {
    let world = one();
    let old = fs::read(world.path("fleet.lock")).unwrap();
    edit(&world);
    assert_eq!(sync(&world).0, Some(0));
    let new = fs::read(world.path("fleet.lock")).unwrap();
    assert_ne!(old, new);
    fs::write(world.path("fleet.lock"), old).unwrap();
    let goals = [DESK, "desk/codex/example/format-note"];
    let shown = review(&world, &goals);
    assert_eq!(shown.computers[0].skills[0].outcome, Outcome::Unchanged);
    let (exit, done) = read(&confirm(&world, &goals, &shown));
    assert_eq!(exit, Some(0), "{done:?}");
    assert_eq!(outcomes(&done), [Outcome::Unchanged; 2]);
    assert_eq!((done.id, done.pinned), (None, shown.pinned));
    assert_eq!(fs::read(world.path("fleet.lock")).unwrap(), new);
}

/// Another computer has its own clock, and this one can be set right in between.
#[test]
fn an_undo_is_found_in_any_order() {
    let world = one();
    let (_, done) = sync(&world);
    let (_, undone) = undo(&world, &done.id);
    let (done, undone) = (done.id.unwrap(), undone.id.unwrap());
    let ids = |all: &Syncs| -> Vec<RunId> { all.syncs.iter().map(|s| s.id.clone()).collect() };
    let all = syncs(&world);
    assert_eq!(ids(&all), [undone.clone(), done.clone()]);
    assert!(all.syncs[0].at_ms >= all.syncs[1].at_ms);

    let file = world.root().join(format!("syncs/{done}.json"));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    record["data"]["at_ms"] = (all.now_ms + 60_000).into();
    fs::write(&file, record.to_string()).unwrap();
    let all = syncs(&world);
    assert_eq!(ids(&all), [done, undone.clone()]);
    assert_eq!(all.syncs[0].undone_by, Some(undone));
}

#[test]
fn a_sync_with_too_many_runs_is_named_without_them() {
    let world = one();
    let (_, done) = sync(&world);
    let file = world
        .root()
        .join(format!("syncs/{}.json", done.id.as_ref().unwrap()));
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let mut run = record["data"]["runs"][0].clone();
    run[0]["skill"] = format!("example/{}", "a".repeat(60)).into();
    run[0]["target"] = "a".repeat(60).into();
    record["data"]["runs"] = vec![run; 3600].into();
    let text = record.to_string();
    assert!(
        text.len() < fleet::contract::MAX_MESSAGE_BYTES,
        "{}",
        text.len()
    );
    fs::write(&file, text).unwrap();
    let all = syncs(&world);
    assert_eq!((Some(&all.syncs[0].id), all.omitted), (done.id.as_ref(), 0));
    assert!(all.syncs[0].runs.is_empty());
    let why = all.syncs[0].error.as_ref().unwrap();
    assert_eq!(why.code, ErrorCode::MessageTooLarge);
}

#[test]
fn a_yes_is_only_for_the_installation_that_was_seen() {
    let two = two();
    let location = Location::choose(Some(two.desk.path("fleet.toml").into()), None, None);
    let checked = fleet::config::load(&location.unwrap());
    let goals: std::collections::BTreeSet<Goal> = [(
        "laptop".parse().unwrap(),
        "codex".parse().unwrap(),
        "example/other".parse().unwrap(),
    )]
    .into();
    let paired = [("laptop".parse().unwrap(), "0".repeat(32))].into();
    let wish = fleet::sync::Wish {
        these: Some(&goals),
        paired: Some(&paired),
        ..Default::default()
    };
    let sources = checked.folder.to_string_lossy();
    let desired = checked.desired.as_ref().unwrap();
    let store = two.desk.store();
    let done = fleet::sync::sync(&two.desk.root(), &store, desired, &sources, wish, &|_| {});
    let done = done.unwrap();
    let why = done.computers[0].error.as_ref().unwrap();
    assert_eq!(
        (why.code, done.computers[0].not_tried),
        (ErrorCode::NotApproved, 1)
    );
    assert_eq!(versions(&two.laptop), [None, None]);
}
