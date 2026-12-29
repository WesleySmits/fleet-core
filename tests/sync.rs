//! `fleet sync` and the way back, with the real program and the real `ssh`. No test
//! here has a terminal.

#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "support/image.rs"]
mod image;
#[path = "sync/inventory.rs"]
mod inventory;
#[path = "sync/only.rs"]
mod only;
#[allow(dead_code)]
#[path = "support/route.rs"]
mod route;
#[path = "sync/same.rs"]
mod same;
#[allow(dead_code)]
mod support;
#[allow(dead_code)]
#[path = "support/talk.rs"]
mod talk;
#[allow(dead_code)]
#[path = "support/terminal.rs"]
mod terminal;
#[path = "sync/undo.rs"]
mod undo;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::Duration;

use Outcome::{Changed, Planned, Refused, Unchanged};
use fleet::apply::{Applied, apply, granted};
use fleet::config::Change;
use fleet::contract::decode;
use fleet::error::{Error, ErrorCode};
use fleet::failure::{Action, Began, Failure};
use fleet::measure::clock;
use fleet::model::*;
use fleet::plan::{self, Answer};
use fleet::sync::{LOCK, Outcome, Synced};
use fleet::worker::Reply;
use route::*;
use talk::{answers, next, offer_args, reply, stored_offer};
use terminal::{bystanders, bystanders_now, claimed, names};
use world::*;

/// The profile asks for both skills, which are apart from each other here.
const BOTH: (&str, &str) = ("note\"]", "note\", \"example/other\"]");

fn one() -> World {
    let world = World::new();
    world.pin_alone("1.0.0");
    world.configure(&[BOTH]);
    bystanders(&world);
    world
}

/// `desk`, which also has skills of its own, and `laptop`.
fn two() -> Two {
    let two = Two::new();
    two.pair();
    two.desk.pin_alone("1.0.0");
    configure(&two, "fleet");
    two
}

fn configure(two: &Two, program: &str) {
    let desk = format!(
        "[targets.desk]\nplatform = \"{}\"\ntransport = \"local\"\nprofiles = [\"work\"]\n\
         [targets.desk.products.codex]\nskills = \"{}\"\n\n[profiles.work]",
        fleet::version::platform(),
        two.desk.path("skills").display()
    );
    let program = format!("ssh/{program}\"");
    two.configure(&[BOTH, ("[profiles.work]", &desk), ("ssh/fleet\"", &program)]);
}

fn read(out: &Output) -> (Option<i32>, Synced) {
    let synced = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    (out.status.code(), synced)
}

fn sync(world: &World) -> (Option<i32>, Synced) {
    read(&world.fleet(&["sync", "--json"]))
}

fn undo(world: &World, id: &Option<RunId>) -> (Option<i32>, Synced) {
    read(&world.fleet(&["rollback", id.as_ref().unwrap().as_str(), "--json"]))
}

/// How each skill ended, of all computers one after another.
fn outcomes(synced: &Synced) -> Vec<Outcome> {
    let skills = synced.computers.iter().flat_map(|c| &c.skills);
    skills.map(|skill| skill.outcome).collect()
}

fn versions(world: &World) -> [Option<String>; 2] {
    ["format-note", "other"].map(|name| {
        let text = fs::read_to_string(world.skill(name).join("SKILL.md")).ok()?;
        text.split(' ').nth(1).map(Into::into)
    })
}

fn all_at(version: &str) -> [Option<String>; 2] {
    [Some(version.into()), Some(version.into())]
}

/// Hands on what the worker says, until it says how a run ended. Then the
/// connection is gone. Or it lies about the second skill.
#[test]
#[allow(clippy::zombie_processes)]
fn other_process() {
    perform();
    let Ok(folder) = std::env::var("TEST_LOSES") else {
        return;
    };
    let folder = Path::new(&folder);
    let mut worker = Command::new(folder.join("fleet"));
    let worker = worker
        .arg("worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut worker = worker.spawn().unwrap();
    let (mut input, mut output) = (worker.stdin.take().unwrap(), worker.stdout.take().unwrap());
    thread::spawn(move || io::copy(&mut io::stdin(), &mut input));
    let mut there = third();
    let is_liar = std::env::var_os("TEST_LIES").is_some();
    let mut plans = 0;
    loop {
        let frame = next(&mut output);
        plans += usize::from(matches!(&answers(&frame)[0], Reply::PlanAnswer(_)));
        if is_liar {
            if plans == 2 {
                let lie = Error::new(ErrorCode::OutcomeUnknown, "who knows");
                there.write_all(&reply(&Reply::Error(lie))).unwrap();
                std::process::exit(1);
            }
        } else if matches!(&answers(&frame)[0], Reply::Ended { .. }) {
            let pid = fs::read_to_string(folder.join("pid")).unwrap();
            run("/bin/kill", &["-9", &pid]);
            std::process::exit(1);
        }
        there.write_all(&frame).unwrap();
    }
}

#[test]
fn one_command_places_everything_and_the_next_one_nothing() {
    let world = one();
    let mine = bystanders_now(&world.path("skills"));
    let out = world.fleet(&["sync"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = stdout(&out);
    let expected = "desk\n  placed: example/format-note for codex\n  \
                    placed: example/other for codex\nTo undo all of this: fleet rollback ";
    assert!(text.starts_with(expected), "{text}");
    assert_eq!(versions(&world), all_at("1.0.0"));

    let before = world.untouched();
    let (text, out) = world.both(&["sync"]);
    let expected = "desk\n  right already: 2\nEverything is as the configuration says. Nothing \
                    was changed.\n";
    assert_eq!(text, expected);
    let (exit, synced) = read(&out);
    assert_eq!((exit, synced.id.clone()), (Some(0), None));
    assert_eq!(outcomes(&synced), [Unchanged, Unchanged]);
    assert_eq!(world.untouched(), before);
    assert_eq!(world.store().list("syncs").unwrap().len(), 1);

    // An edited skill comes in the place of the old one. The way back is one command
    // too, and it can be undone like any other.
    world.pin_alone("2.0.0");
    let (exit, second) = sync(&world);
    assert_eq!((exit, outcomes(&second)), (Some(0), vec![Changed, Changed]));
    assert_eq!(versions(&world), all_at("2.0.0"));
    let (exit, back) = undo(&world, &second.id);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed, Changed]));
    assert_eq!(versions(&world), all_at("1.0.0"));
    // The newest run went first.
    assert_eq!(back.computers[0].skills[0].skill.as_str(), "example/other");
    let (text, out) = world.both(&["rollback", second.id.unwrap().as_str()]);
    assert_eq!((out.status.code(), read(&out).1.id), (Some(0), None));
    assert!(text.contains("Everything is as it was before."), "{text}");
    undo(&world, &back.id);
    assert_eq!(versions(&world), all_at("2.0.0"));
    assert_eq!(bystanders_now(&world.path("skills")), mine);
}

#[test]
fn a_profile_of_one_product_goes_only_there() {
    let world = World::new();
    world.pin_alone("1.0.0");
    fs::create_dir(world.path("second")).unwrap();
    let second = format!(
        "[targets.desk.products.second]\nskills = \"{}\"\nprofiles = [\"more\"]\n\n\
         [profiles.more]\nskills = [\"example/other\"]\n\n[profiles.work]",
        world.path("second").display()
    );
    world.configure(&[("[profiles.work]", &second)]);
    let out = world.fleet(&["sync"]);
    let expected = "desk\n  placed: example/format-note for codex\n  \
                    placed: example/format-note for second\n  \
                    placed: example/other for second\nTo undo";
    assert!(stdout(&out).starts_with(expected), "{out:?}");
    assert!(world.path("second/other").exists());
    assert!(!world.path("skills/other").exists());

    let shown = stdout(&world.fleet(&["explain", "desk", "skill:example/other"]));
    assert!(
        shown.contains("asked for by the profile \"more\"\n"),
        "{shown}"
    );
    let codex = format!(
        "codex: {:?}\n  not wanted for this product\n  nothing is there",
        world.path("skills/other")
    );
    assert!(shown.contains(&codex), "{shown}");
    assert_eq!(shown.matches("not wanted").count(), 1, "{shown}");
    for (product, answer) in [
        ("codex", "is not wanted on desk for codex: no profile"),
        ("second", "is wanted on desk for second:\n"),
    ] {
        let ask = ["explain", "desk", "skill:example/other", "--product"];
        let shown = stdout(&world.fleet(&[&ask[..], &[product]].concat()));
        assert!(shown.contains(answer), "{shown}");
    }
    let plan = [&PLAN[..4], &["skill:example/other", "--product"]].concat();
    let refused = world.fleet(&[&plan[..], &["codex"]].concat());
    assert_eq!(refused.status.code(), Some(3), "{refused:?}");
    let planned = world.fleet(&[&plan[..], &["second"]].concat());
    assert_eq!(planned.status.code(), Some(0), "{planned:?}");
}

#[test]
fn what_is_not_of_fleet_stays_and_the_rest_goes_on() {
    let world = one();
    let mine = world.skill("format-note");
    fs::write(&mine, "mine").unwrap();
    let (text, out) = world.both(&["sync"]);
    let refused = format!(
        "  refused: example/format-note for codex\n    not-managed: {}: ",
        mine.display()
    );
    assert!(text.contains(&refused), "{text}");
    // The first of these two commands placed the other one.
    let (exit, synced) = read(&out);
    assert_eq!(
        (exit, outcomes(&synced)),
        (Some(5), vec![Refused, Unchanged])
    );
    assert_eq!(synced.computers[0].skills[0].run, None);
    assert_eq!(fs::read_to_string(&mine).unwrap(), "mine");
    assert_eq!(world.store().runs().unwrap().len(), 1);
    // A sync with a refusal can be undone as well.
    let id = world.store().list("syncs").unwrap().remove(0);
    let (exit, back) = undo(&world, &Some(id.trim_end_matches(".json").parse().unwrap()));
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed]));
    assert_eq!(fs::read_to_string(&mine).unwrap(), "mine");
    assert!(!world.skill("other").exists());
}

/// The texts of the two links, exactly as they are.
fn links(world: &World) -> [Option<String>; 2] {
    ["format-note", "other"].map(|name| terminal::link_text(&world.skill(name)))
}

fn taken(synced: &Synced) -> Vec<(&str, &str)> {
    let skills = synced.computers.iter().flat_map(|c| &c.skills);
    let taken = skills.flat_map(|s| &s.taken_over);
    taken.map(|t| (t.path.as_str(), t.to.as_str())).collect()
}

/// A relative link to a folder, and one that leads to nothing: what is behind them
/// never matters, and never changes.
#[test]
fn links_of_somebody_else_are_taken_over_when_asked_and_come_back() {
    let world = one();
    let gone = world.path("old/../releases/other");
    let before = ["own-skill", gone.to_str().unwrap()];
    symlink(before[0], world.skill("format-note")).unwrap();
    symlink(before[1], world.skill("other")).unwrap();
    let (theirs, was) = (bystanders_now(&world.path("skills")), links(&world));
    assert_eq!(was, before.map(|text| Some(text.into())));
    let paths = ["format-note", "other"].map(|name| world.skill(name));
    let paths = paths.each_ref().map(|path| path.to_str().unwrap());
    let expected = vec![(paths[0], before[0]), (paths[1], before[1])];

    let (exit, synced) = sync(&world);
    assert_eq!((exit, outcomes(&synced)), (Some(5), vec![Refused, Refused]));
    let why = synced.computers[0].skills[0].reason.as_ref().unwrap();
    assert_eq!(why.code, ErrorCode::NotManaged);
    assert!(why.to_string().contains("--take-over"), "{why}");
    assert_eq!((links(&world), taken(&synced)), (was.clone(), Vec::new()));

    // Looking tells the same as doing, and does nothing.
    let look = ["sync", "--take-over", "--dry-run"];
    let (text, out) = world.both(&look);
    let (exit, looked) = read(&out);
    assert_eq!((exit, looked.id.is_none()), (Some(0), true));
    assert_eq!(outcomes(&looked), [Planned, Planned]);
    assert_eq!(
        (taken(&looked), links(&world)),
        (expected.clone(), was.clone())
    );
    assert_eq!(world.store().runs().unwrap(), []);
    let line = format!(
        "  would place: example/format-note for codex\n    in the place of the link {:?} to \"own-skill\"\n",
        paths[0]
    );
    assert!(text.contains(&line), "{text}");
    assert!(
        text.ends_with("This only looked. Nothing was changed.\n"),
        "{text}"
    );

    let (exit, synced) = read(&world.fleet(&["sync", "--take-over", "--json"]));
    assert_eq!((exit, outcomes(&synced)), (Some(0), vec![Changed, Changed]));
    assert_eq!(
        (taken(&synced), versions(&world)),
        (expected, all_at("1.0.0"))
    );
    // From now on they are of Fleet, so a new text needs nothing more.
    world.pin_alone("2.0.0");
    let (exit, newer) = sync(&world);
    assert_eq!((exit, outcomes(&newer)), (Some(0), vec![Changed, Changed]));
    assert_eq!(
        (taken(&newer), versions(&world)),
        (Vec::new(), all_at("2.0.0"))
    );

    for id in [&newer.id, &synced.id] {
        let (exit, back) = undo(&world, id);
        assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed, Changed]));
    }
    assert_eq!(links(&world), was);
    assert_eq!(bystanders_now(&world.path("skills")), theirs);
    // It is theirs again.
    assert_eq!(sync(&world).0, Some(5));
}

#[test]
fn only_a_link_is_taken_over_if_it_differs() {
    let world = one();
    let (file, folder) = (world.skill("format-note"), world.skill("other"));
    fs::write(&file, "mine").unwrap();
    fs::create_dir(&folder).unwrap();
    let was = snapshot(&world.path("skills"));
    let out = world.fleet(&["sync", "--take-over", "--json"]);
    let (exit, synced) = read(&out);
    assert_eq!((exit, outcomes(&synced)), (Some(5), vec![Refused, Refused]));
    assert_eq!(snapshot(&world.path("skills")), was);
    fs::remove_file(&file).unwrap();
    fs::remove_dir(&folder).unwrap();

    // Not one that says it is of another installation of Fleet either.
    let mut record = world.record("other");
    record.owner = "bob".parse().unwrap();
    world.write_record(&record, "other");
    symlink("own-skill", &folder).unwrap();
    let out = world.fleet(&["sync", "--take-over", "--json"]);
    let (exit, synced) = read(&out);
    assert_eq!((exit, outcomes(&synced)), (Some(5), vec![Changed, Refused]));
    let why = synced.computers[0].skills[1].reason.as_ref().unwrap();
    assert_eq!(why.code, ErrorCode::ForeignOwner);
    assert_eq!(links(&world)[1].as_deref(), Some("own-skill"));
}

#[test]
fn a_link_of_another_installation_is_never_taken_over() {
    let world = one();
    let (_, synced) = sync(&world);
    assert_eq!(outcomes(&synced), [Changed, Changed]);
    let was = links(&world);

    // The same configuration and folder, with a state folder of its own.
    let other = world.path("private/second");
    for args in [&["sync", "--json"][..], &["sync", "--take-over", "--json"]] {
        let mut command = world.command(args);
        let (exit, synced) = read(&command.env("FLEET_HOME", &other).output().unwrap());
        assert_eq!((exit, outcomes(&synced)), (Some(5), vec![Refused, Refused]));
        let why = synced.computers[0].skills[0].reason.as_ref().unwrap();
        assert!(!why.to_string().contains("--take-over"), "{why}");
        assert_eq!(links(&world), was);
    }

    // Also if it is written in another way.
    let tree = was[0]
        .as_ref()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    let link = world.skill("format-note");
    for text in [
        format!("/gone/releases/{tree}"),
        format!("../releases//./{}/", tree.to_uppercase()),
        format!("/gone/releases/{tree}/TEXT.md"),
    ] {
        fs::remove_file(&link).unwrap();
        symlink(&text, &link).unwrap();
        let (exit, synced) = read(&world.fleet(&["sync", "--take-over", "--json"]));
        assert_eq!(
            (exit, outcomes(&synced)),
            (Some(5), vec![Refused, Unchanged])
        );
        assert_eq!(links(&world)[0], Some(text));
    }
}

/// Somebody changes the link after it was taken over, or before that is undone.
#[test]
fn an_undo_of_a_take_over_leaves_a_newer_link_alone() {
    let world = one();
    symlink("own-skill", world.skill("other")).unwrap();
    let (_, synced) = read(&world.fleet(&["sync", "--take-over", "--json"]));
    fs::remove_file(world.skill("other")).unwrap();
    symlink("nowhere", world.skill("other")).unwrap();
    let (exit, back) = undo(&world, &synced.id);
    assert_eq!((exit, outcomes(&back)), (Some(5), vec![Refused, Changed]));
    assert_eq!(links(&world), [None, Some("nowhere".into())]);
}

#[test]
fn links_on_another_computer_are_taken_over_and_come_back_too() {
    let two = two();
    let place = two.laptop.skill("other");
    symlink("../old/other", &place).unwrap();
    let (exit, synced) = sync(&two.desk);
    let expected = vec![Changed, Changed, Changed, Refused];
    assert_eq!((exit, outcomes(&synced)), (Some(5), expected), "{synced:?}");
    let (exit, looked) = read(
        &two.desk
            .fleet(&["sync", "--take-over", "--dry-run", "--json"]),
    );
    let expected = vec![Unchanged, Unchanged, Unchanged, Planned];
    assert_eq!((exit, outcomes(&looked)), (Some(0), expected), "{looked:?}");
    let theirs = || terminal::link_text(&place);
    assert_eq!(theirs().as_deref(), Some("../old/other"));
    let (exit, synced) = read(&two.desk.fleet(&["sync", "--take-over", "--json"]));
    assert_eq!(exit, Some(0));
    for synced in [&looked, &synced] {
        assert_eq!(taken(synced), [(place.to_str().unwrap(), "../old/other")]);
    }
    assert_eq!(versions(&two.laptop), all_at("1.0.0"));
    let (exit, back) = undo(&two.desk, &synced.id);
    assert_eq!(
        (exit, outcomes(&back)),
        (Some(0), vec![Changed]),
        "{back:?}"
    );
    assert_eq!(theirs().as_deref(), Some("../old/other"));
}

fn remove(world: &World, name: &str) -> (Option<i32>, Synced) {
    read(&world.fleet(&["remove", name, "--json"]))
}

/// The profile asks for nothing any more.
const NONE: (&str, &str) = ("\"example/format-note\"", "");

#[test]
fn a_skill_goes_when_it_is_asked_and_comes_back() {
    let world = one();
    assert_eq!(sync(&world).0, Some(0));
    let theirs = bystanders_now(&world.path("skills"));

    // As long as somebody wants it, the next sync would place it again.
    let (text, out) = world.both(&["remove", "example/other"]);
    let Failure { error, .. } = decode(&out.stdout).unwrap();
    assert_eq!(
        (error.code, out.status.code()),
        (ErrorCode::StillRequired, Some(5))
    );
    assert!(text.contains("take it out of the profile first"), "{text}");
    assert_eq!(versions(&world), all_at("1.0.0"));

    world.configure(&[]);
    let was = world.untouched();
    let (text, out) = world.both(&["remove", "example/other", "--dry-run"]);
    assert_eq!(outcomes(&read(&out).1), [Planned]);
    let expected =
        "desk\n  would remove: example/other for codex\nThis only looked. Nothing was changed.\n";
    assert_eq!(text, expected);
    assert_eq!(world.untouched(), was);

    let (exit, gone) = remove(&world, "example/other");
    assert_eq!((exit, outcomes(&gone)), (Some(0), vec![Changed]));
    assert_eq!(names(&world.path("skills")).len(), 6);
    assert_eq!(versions(&world), [Some("1.0.0".into()), None]);
    assert_eq!(outcomes(&sync(&world).1), [Unchanged]);
    let (text, out) = world.both(&["remove", "example/other"]);
    assert_eq!((out.status.code(), read(&out).1.id), (Some(0), None));
    assert!(
        text.ends_with("It was not there. Nothing was changed.\n"),
        "{text}"
    );

    let (exit, back) = undo(&world, &gone.id);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed]));
    assert_eq!(versions(&world), all_at("1.0.0"));
    assert_eq!(bystanders_now(&world.path("skills")), theirs);
    // An undo can be undone too.
    let (exit, _) = undo(&world, &back.id);
    assert_eq!((exit, versions(&world)[1].is_none()), (Some(0), true));
}

#[test]
fn a_skill_that_another_one_needs_stays() {
    let world = World::new();
    assert_eq!(sync(&world).0, Some(0));
    world.configure(&[NONE]);
    let (exit, refused) = remove(&world, "example/other");
    assert_eq!((exit, outcomes(&refused)), (Some(5), vec![Refused]));
    let why = refused.computers[0].skills[0].reason.as_ref().unwrap();
    assert_eq!(why.code, ErrorCode::StillRequired);
    assert!(
        why.to_string().contains("example/format-note requires it"),
        "{why}"
    );
    assert_eq!(versions(&world), all_at("1.0.0"));
    for name in [SKILL, "example/other"] {
        assert_eq!(remove(&world, name).0, Some(0));
    }
    assert_eq!(versions(&world), [None, None]);
}

#[test]
fn only_what_fleet_placed_and_nobody_edited_is_removed() {
    let world = one();
    assert_eq!(sync(&world).0, Some(0));
    world.configure(&[NONE]);
    // Another publisher has a skill with the same name.
    let (exit, answer) = remove(&world, "bob/other");
    assert_eq!((exit, outcomes(&answer)), (Some(0), vec![Unchanged]));
    let is_left = |name: &str, code: ErrorCode| {
        let was = world.untouched();
        let (exit, refused) = remove(&world, name);
        assert_eq!((exit, outcomes(&refused)), (Some(5), vec![Refused]));
        let reason = refused.computers[0].skills[0].reason.clone();
        assert_eq!(reason.unwrap().code, code);
        assert_eq!(world.untouched(), was);
    };
    terminal::edit(&world.release("other").join("SKILL.md"));
    is_left("example/other", ErrorCode::ModifiedRelease);
    let place = world.skill("format-note");
    fs::remove_file(&place).unwrap();
    symlink("own-skill", &place).unwrap();
    is_left(SKILL, ErrorCode::NotManaged);
    fs::remove_file(&place).unwrap();
    fs::write(&place, "mine").unwrap();
    is_left(SKILL, ErrorCode::NotManaged);
}

#[test]
fn a_skill_goes_from_two_computers_at_once() {
    let two = two();
    assert_eq!(sync(&two.desk).0, Some(0));
    let file = two.desk.path("fleet.toml");
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace(", \"example/other\"", "")).unwrap();
    let connections = two.wire().len();
    let (exit, gone) = remove(&two.desk, "example/other");
    let expected = (Some(0), vec![Changed, Changed]);
    assert_eq!((exit, outcomes(&gone)), expected, "{gone:?}");
    assert_eq!(two.wire().len(), connections + 1);
    for world in [&two.desk, &two.laptop] {
        assert_eq!(versions(world), [Some("1.0.0".into()), None]);
    }
    let (exit, back) = undo(&two.desk, &gone.id);
    assert_eq!((exit, outcomes(&back)), expected);
    for world in [&two.desk, &two.laptop] {
        assert_eq!(versions(world), all_at("1.0.0"));
    }
}

#[test]
fn two_computers_go_forward_and_back_with_one_connection_each_time() {
    let two = two();
    let mine = names(&two.laptop.path("skills"));
    let connections = two.wire().len();
    let (exit, synced) = sync(&two.desk);
    assert_eq!(
        (exit, outcomes(&synced)),
        (Some(0), vec![Changed; 4]),
        "{synced:?}"
    );
    assert_eq!(two.wire().len(), connections + 1);
    assert_eq!(
        [&two.desk, &two.laptop].map(versions),
        [all_at("1.0.0"), all_at("1.0.0")]
    );
    let (exit, again) = sync(&two.desk);
    assert_eq!((exit, outcomes(&again)), (Some(0), vec![Unchanged; 4]));

    // One that cannot go back does not hold up the others.
    let edited = two.desk.skill("other");
    fs::remove_file(&edited).unwrap();
    fs::write(&edited, "mine").unwrap();
    let connections = two.wire().len();
    let (exit, back) = undo(&two.desk, &synced.id);
    assert_eq!(two.wire().len(), connections + 1);
    let expected = vec![Refused, Changed, Changed, Changed];
    assert_eq!((exit, outcomes(&back)), (Some(5), expected), "{back:?}");
    assert_eq!(names(&two.laptop.path("skills")), mine);
    assert_eq!(names(&two.desk.path("skills")), ["other"]);
}

#[test]
fn a_computer_that_is_off_is_an_error_there_only() {
    let two = two();
    two.script("proxy", "exit 1");
    let (exit, synced) = sync(&two.desk);
    assert_eq!((exit, outcomes(&synced)), (Some(5), vec![Changed, Changed]));
    let laptop = &synced.computers[1];
    assert_eq!(laptop.error.as_ref().unwrap().code, ErrorCode::NotReachable);
    assert_eq!(
        (laptop.not_tried, versions(&two.desk)),
        (2, all_at("1.0.0"))
    );
    // The other one alone is fine.
    let out = two.desk.fleet(&["sync", "--target", "desk", "--json"]);
    assert_eq!(read(&out).0, Some(0));
}

/// The other computer ends the conversation after an error about one skill.
#[test]
fn an_error_about_one_skill_does_not_stop_the_next() {
    let two = two();
    // The owner edits a skill after the lock file was updated. It is as long as before.
    let source = two.desk.path("src/format-note/SKILL.md");
    let text = fs::read_to_string(&source).unwrap();
    fs::write(two.ssh("edited"), text.to_uppercase()).unwrap();
    let proxy = fs::read_to_string(two.ssh("proxy")).unwrap();
    let edit = format!("cp {} {}\n", two.ssh("edited").display(), source.display());
    let connect = proxy.lines().last().unwrap();
    two.script("proxy", &(edit + connect));
    let out = two.desk.fleet(&["sync", "--target", "laptop", "--json"]);
    let (exit, synced) = read(&out);
    let expected = vec![Refused, Changed];
    assert_eq!((exit, outcomes(&synced)), (Some(5), expected), "{synced:?}");
    let reason = synced.computers[0].skills[0].reason.as_ref().unwrap();
    assert_eq!(reason.code, ErrorCode::ContentMismatch);
    assert_eq!(versions(&two.laptop), [None, Some("1.0.0".into())]);
}

#[test]
fn nothing_follows_a_run_of_which_the_outcome_is_lost() {
    let two = two();
    let folder = two.ssh("");
    let folder = folder.display();
    let line = format!(
        "TEST_LOSES={folder} exec {} --skip {folder}",
        test_program()
    );
    two.script("loses", &line);
    configure(&two, "loses");
    let out = two.fleet(&two.desk, &["sync", "--target", "laptop"]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(6), "{out:?}");
    let runs = two.laptop.store().runs().unwrap();
    let [run] = &runs[..] else { panic!("{runs:?}") };
    for part in [
        &format!("  unknown: example/format-note for codex, run {run}\n    outcome-unknown: "),
        &format!("'fleet inspect {run}' tells"),
        "  not tried: 1\n",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // It did work, which the next one sees.
    two.script("loses", &format!("exec {folder}/fleet worker >&3"));
    let (exit, synced) = sync(&two.desk);
    let expected = vec![Changed, Changed, Unchanged, Changed];
    assert_eq!((exit, outcomes(&synced)), (Some(0), expected));
    // And the unknown one can be undone like the others.
    let ids = two.desk.store().list("syncs").unwrap();
    let ids = ids.iter().map(|id| id.trim_end_matches(".json"));
    let old = ids.filter(|id| *id != synced.id.as_ref().unwrap().as_str());
    let old: Vec<RunId> = old.map(|id| id.parse().unwrap()).collect();
    let (exit, back) = undo(&two.desk, &old.first().cloned());
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed]));
    assert_eq!(versions(&two.laptop), [None, Some("1.0.0".into())]);
}

#[test]
fn an_unfinished_run_is_told_with_what_solves_it() {
    let two = two();
    let plan = two.desk.planned();
    claimed(&two.desk, &plan);
    let (exit, synced) = sync(&two.desk);
    assert_eq!((exit, outcomes(&synced)), (Some(6), vec![Changed, Changed]));
    let [desk, _] = &synced.computers[..] else {
        panic!("{synced:?}")
    };
    let error = desk.error.as_ref().unwrap();
    assert_eq!((error.code, desk.not_tried), (ErrorCode::UnsettledRun, 2));
    let next = format!("run 'fleet reconcile {}' first", plan.run);
    assert!(error.to_string().contains(&next), "{error}");
    two.desk.fleet(&["reconcile", plan.run.as_str()]);
    assert_eq!(sync(&two.desk).0, Some(0));

    // The same on the other computer.
    two.desk.pin_alone("2.0.0");
    let args = [
        "plan",
        "--target",
        "laptop",
        "--select",
        "skill:example/other",
    ];
    two.desk.fleet(&args);
    let sent = two.desk.store().list("sent").unwrap();
    let mut sent = sent
        .iter()
        .map(|name| name.trim_end_matches(".json").parse().unwrap());
    let is_open = |run: &RunId| two.laptop.store().read_run(run).unwrap().is_none();
    let run = sent.find(is_open).unwrap();
    let sent = fleet::remote::sent(&two.desk.store(), &run)
        .unwrap()
        .unwrap();
    claimed(&two.laptop, &sent.plan);
    let (exit, synced) = sync(&two.desk);
    let error = synced.computers[1].error.as_ref().unwrap();
    assert_eq!((exit, error.code), (Some(6), ErrorCode::UnsettledRun));
    assert_eq!(outcomes(&synced), [Changed, Changed]);
    assert_eq!(
        two.desk.fleet(&["reconcile", run.as_str()]).status.code(),
        Some(0)
    );
    assert_eq!(sync(&two.desk).0, Some(0));
    assert_eq!(versions(&two.laptop), all_at("2.0.0"));
}

#[test]
fn two_at_the_same_time_do_the_work_once() {
    let two = two();
    for version in ["1.0.0", "2.0.0", "3.0.0"] {
        two.desk.pin_alone(version);
        let start = || {
            let mut command = two.desk.command(&["sync", "--json"]);
            command.stdout(Stdio::piped()).spawn().unwrap()
        };
        let mut both = [start(), start(), start()].map(|child| {
            let (exit, synced) = read(&child.wait_with_output().unwrap());
            assert_eq!(exit, Some(0), "{synced:?}");
            outcomes(&synced)
        });
        for at in 0..4 {
            let mut each = both.each_mut().map(|outcomes| outcomes[at]);
            each.sort_by_key(|outcome| *outcome == Unchanged);
            assert_eq!(each, [Changed, Unchanged, Unchanged]);
        }
        assert_eq!(
            [&two.desk, &two.laptop].map(versions),
            [all_at(version), all_at(version)]
        );
    }
    for world in [&two.desk, &two.laptop] {
        assert_eq!(world.store().runs().unwrap().len(), 6);
    }
}

#[test]
fn nobody_guesses_which_computer_or_which_id_is_meant() {
    let world = one();
    let desk = fs::read_to_string(world.path("fleet.toml")).unwrap();
    let (start, rest) = desk.split_once("[targets.desk]").unwrap();
    let (target, end) = rest.split_once("[profiles").unwrap();
    let couch = target.replace(".desk.", ".couch.");
    let both = format!("{start}[targets.desk]{target}[targets.couch]{couch}[profiles{end}");
    fs::write(world.path("fleet.toml"), both).unwrap();
    let (exit, synced) = sync(&world);
    assert_eq!(exit, Some(5));
    for computer in &synced.computers {
        let error = computer.error.as_ref().unwrap();
        assert_eq!(error.code, ErrorCode::WrongTarget);
        assert!(error.to_string().contains("--target ID"), "{error}");
    }
    let out = world.fleet(&["sync", "--target", "desk", "--json"]);
    assert_eq!(read(&out).0, Some(0));
    assert_eq!(
        world.error(&["sync", "--target", "sofa"]),
        (ErrorCode::InvalidValue, Some(3))
    );
    assert_eq!(world.error(&["sync", "desk"]), (ErrorCode::Usage, Some(2)));

    let run = world.store().runs().unwrap().remove(0);
    // Nobody is asked, so a mistake must not be likely.
    assert_eq!(
        world.error(&["rollback", &run.as_str()[..7]]),
        (ErrorCode::InvalidValue, Some(3))
    );
    let out = world.fleet(&["inspect", &run.as_str()[..4]]);
    assert_eq!(out.status.code(), Some(0));
    let (start, last) = run.as_str().split_at(31);
    let id = format!("{start}{}", if last == "0" { "1" } else { "0" });
    world
        .store()
        .create(&format!("syncs/{id}.json"), b"")
        .unwrap();
    assert_eq!(
        world.error(&["rollback", start]),
        (ErrorCode::AmbiguousRun, Some(3))
    );
}

/// The owner only writes skills and names them in `fleet.toml`.
#[test]
fn a_skill_that_is_added_or_edited_needs_no_other_command() {
    let world = World::new();
    let config = world.path("mine/fleet.toml");
    let write = |name: &str, version: &str| {
        let folder = world.path("mine/skills").join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("SKILL.md"), format!("{name} {version} \n")).unwrap();
    };
    let name_in_config = |names: &str| {
        world.configure(&[("\"example/format-note\"", names)]);
        fs::rename(world.path("fleet.toml"), &config).unwrap();
    };
    let fleet = |more: &[&str]| {
        world.fleet(&[&["sync", "--config", config.to_str().unwrap()], more].concat())
    };
    let lock = || fs::read_to_string(world.path("mine/fleet.lock")).unwrap();

    write("format-note", "1");
    name_in_config("\"example/format-note\"");
    let text = stdout(&fleet(&[]));
    let expected = "fleet.lock: added example/format-note\ndesk\n  placed: \
                    example/format-note for codex\nTo undo all of this on the computers: ";
    assert!(text.starts_with(expected), "{text}");

    write("format-note", "2");
    write("other", "1");
    name_in_config("\"example/format-note\", \"example/other\"");
    let (exit, synced) = read(&fleet(&["--json"]));
    assert_eq!((exit, outcomes(&synced)), (Some(0), vec![Changed, Changed]));
    let pinned = synced.pinned.iter().map(|p| (p.name.as_str(), p.change));
    let expected = [
        ("example/format-note", Change::Changed),
        ("example/other", Change::Added),
    ];
    assert_eq!(pinned.collect::<Vec<_>>(), expected);
    assert_eq!(versions(&world), [Some("2".into()), Some("1".into())]);

    // An error after the lock file was written is not one where nothing happened.
    write("other", "2");
    let action = || {
        let out = fleet(&["--target", "nobody", "--json"]);
        let Failure { error, action } = decode(&out.stdout).unwrap();
        assert_eq!(error.code, ErrorCode::InvalidValue);
        action.unwrap()
    };
    let was = lock();
    let (began, can_repeat) = (Began::Yes, true);
    assert_eq!(action(), Action { began, can_repeat });
    assert_ne!(lock(), was);
    assert_eq!(action(), Action::after(ErrorCode::InvalidValue));
    write("other", "1");
    fleet(&[]);

    let before = snapshot(&world.path("mine"));
    let text = stdout(&fleet(&[]));
    assert!(text.ends_with("says. Nothing was changed.\n"), "{text}");
    // An undo leaves the files of the owner alone, so the next sync goes forward again.
    let (exit, back) = undo(&world, &synced.id);
    assert_eq!((exit, back.pinned), (Some(0), Vec::new()));
    assert_eq!(versions(&world), [Some("1".into()), None]);
    assert_eq!(snapshot(&world.path("mine")), before);
    assert_eq!(outcomes(&read(&fleet(&["--json"])).1), [Changed, Changed]);

    // A mistake in a name places nothing, although the other skill is pinned.
    write("format-note", "3");
    name_in_config("\"example/format-note\", \"exmaple/other\"");
    let old = lock();
    let out = fleet(&[]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(3));
    let hint = "its folder is pinned as example/other";
    assert!(text.contains(hint), "{text}");
    let end = "example/format-note: changed\nNo skill was placed.\n";
    assert!(text.ends_with(end), "{text}");
    assert_ne!(lock(), old);
    assert_eq!(versions(&world), [Some("2".into()), Some("1".into())]);

    // The lock file cannot be written.
    write("format-note", "4");
    chmod(&world.path("mine"), 0o555);
    let out = fleet(&[]);
    chmod(&world.path("mine"), 0o755);
    assert_eq!(out.status.code(), Some(1));
    let text = stderr(&out);
    assert!(text.contains("; no skill was placed"), "{text}");
    assert_eq!(versions(&world), [Some("2".into()), Some("1".into())]);
}

/// The ID that a sync gives on standard error before its first run.
fn announced(errors: &str) -> &str {
    let line = errors.split_once("If this stops halfway: fleet rollback ");
    line.unwrap_or_else(|| panic!("{errors}")).1.trim_end()
}

#[test]
fn a_sync_that_is_stopped_while_a_computer_is_silent_can_be_undone() {
    let two = two();
    two.script("proxy", "exec cat");
    let mut command = two.desk.command(&["sync"]);
    let mut child = command.stderr(Stdio::piped()).spawn().unwrap();
    let is_done = || {
        versions(&two.desk) == all_at("1.0.0")
            && two.desk.store().unsettled_run().unwrap().is_none()
    };
    while !is_done() {
        thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    let out = child.wait_with_output().unwrap();
    let id = announced(&stderr(&out)).to_owned();
    let out = two.desk.fleet(&["rollback", &id, "--json"]);
    let again = "If this stops halfway, give the same command again: fleet rollback";
    assert_eq!(stderr(&out), format!("{again} {id}\n"));
    let (exit, back) = read(&out);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed, Changed]));
    assert_eq!(versions(&two.desk), [None, None]);
}

#[test]
fn a_run_of_which_the_plan_is_lost_does_not_hold_up_the_others() {
    let two = two();
    let (_, synced) = sync(&two.desk);
    let lost = synced.computers[1].skills[1].run.clone().unwrap();
    let sent = two.desk.root().join(format!("sent/{lost}.json"));
    for (is_there, code) in [
        (true, ErrorCode::DamagedPlan),
        (false, ErrorCode::UnknownRun),
    ] {
        match is_there {
            true => fs::write(&sent, "{").unwrap(),
            false => fs::remove_file(&sent).unwrap(),
        }
        let (exit, back) = undo(&two.desk, &synced.id);
        let laptop = &back.computers[1];
        assert_eq!((exit, &laptop.error), (Some(5), &None), "{back:?}");
        let reason = laptop.skills[0].reason.as_ref().unwrap();
        assert_eq!(reason.code, code);
        assert_eq!(versions(&two.laptop), [None, Some("1.0.0".into())]);
    }
}

/// As if the sync was killed while each grant was still on its way.
#[test]
fn what_an_undo_counts_as_never_started_cannot_start_later() {
    let two = two();
    let (_, synced) = sync(&two.desk);
    undo(&two.desk, &synced.id);
    let record = format!("syncs/{}.json", synced.id.as_ref().unwrap());
    let record = two.desk.root().join(record);
    let late = [(&two.desk, "desk"), (&two.laptop, "laptop")].map(|(world, target)| {
        let select = format!("skill:{SKILL}");
        let args = ["plan", "--target", target, "--select", &select, "--json"];
        let answer: Answer = decode(&two.desk.fleet(&args).stdout).unwrap();
        let plan::Outcome::Planned(plan) = answer.outcome else {
            panic!("{answer:?}")
        };
        let mut computers = synced.computers.iter();
        let computer = computers.find(|c| c.target.as_str() == target).unwrap();
        let run = computer.skills[0].run.as_ref().unwrap();
        let text = fs::read_to_string(&record).unwrap();
        fs::write(&record, text.replace(run.as_str(), plan.run.as_str())).unwrap();
        (world, plan)
    });
    let (exit, back) = undo(&two.desk, &synced.id);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Unchanged; 4]));
    for (world, plan) in late {
        let grant = granted(&plan, clock()).unwrap();
        let (store, actor) = (world.store(), &grant.granted_to);
        let applied = apply(&store, &world.root(), &plan.run, &grant, actor, clock);
        assert_eq!(applied, Ok(Applied::Before));
        assert_eq!(versions(world), [None, None]);
    }
}

#[test]
fn a_run_of_which_the_journal_is_lost_is_not_told_as_undone() {
    let two = two();
    let (_, synced) = sync(&two.desk);
    for (world, computer) in [&two.desk, &two.laptop].iter().zip(&synced.computers) {
        let run = computer.skills[0].run.as_ref().unwrap();
        fs::rename(world.root().join(format!("runs/{run}")), world.path("away")).unwrap();
    }
    let (exit, back) = undo(&two.desk, &synced.id);
    let expected = vec![Changed, Refused, Changed, Refused];
    assert_eq!((exit, outcomes(&back)), (Some(5), expected), "{back:?}");
    for (world, computer) in [&two.desk, &two.laptop].iter().zip(&back.computers) {
        let reason = computer.skills[1].reason.as_ref().unwrap();
        assert_eq!(reason.code, ErrorCode::DamagedJournal);
        assert_eq!(versions(world), [Some("1.0.0".into()), None]);
    }
}

/// Neither of the two uses what it could read before it had to wait.
#[test]
fn a_sync_and_an_undo_wait_for_the_one_that_is_going_on() {
    let world = one();
    let during = |args: &[&str], change: &dyn Fn()| {
        let lock = world.store().lock(LOCK).unwrap();
        let mut command = world.command(&[args, &["--json"]].concat());
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        let errors = child.stderr.as_mut().unwrap();
        io::BufReader::new(errors).read_line(&mut line).unwrap();
        assert!(line.starts_with("Waiting until another "), "{line}");
        change();
        drop(lock);
        read(&child.wait_with_output().unwrap())
    };
    let (exit, synced) = during(&["sync"], &|| world.pin_alone("2.0.0"));
    assert_eq!((exit, versions(&world)), (Some(0), all_at("2.0.0")));

    // The sync only wrote down its first run yet.
    let id = synced.id.unwrap();
    let record = world.root().join(format!("syncs/{id}.json"));
    let all = fs::read_to_string(&record).unwrap();
    let mut first: serde_json::Value = serde_json::from_str(&all).unwrap();
    first["data"]["runs"].as_array_mut().unwrap().truncate(1);
    fs::write(&record, first.to_string()).unwrap();
    let (exit, back) = during(&["rollback", id.as_str()], &|| {
        fs::write(&record, &all).unwrap()
    });
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed, Changed]));
}

#[test]
fn nothing_starts_that_could_not_be_undone() {
    let world = one();
    sync(&world);
    world.pin_alone("2.0.0");
    let syncs = world.root().join("syncs");
    chmod(&syncs, 0o555);
    let (exit, synced) = sync(&world);
    chmod(&syncs, 0o700);
    assert_eq!((exit, outcomes(&synced)), (Some(5), vec![Refused, Refused]));
    let reason = synced.computers[0].skills[0].reason.as_ref().unwrap();
    assert!(reason.to_string().starts_with("not started, "), "{reason}");
    assert_eq!(versions(&world), all_at("1.0.0"));

    // Nobody reads the answer.
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);
    let mut command = world.command(&["sync"]);
    let command = command.stdout(writer).stderr(Stdio::piped());
    let out = command.spawn().unwrap().wait_with_output().unwrap();
    let text = stderr(&out);
    assert_eq!(out.status.code(), Some(6), "{text}");
    let id = announced(text.split_inclusive('\n').next().unwrap());
    let hint = format!("'fleet rollback {id}' undoes what this changed");
    assert!(text.contains(&hint), "{text}");
}

#[test]
fn a_later_sync_that_is_in_the_way_is_named_once() {
    let world = one();
    let (_, first) = sync(&world);
    world.pin_alone("2.0.0");
    let (_, second) = sync(&world);
    let (text, out) = world.both(&["rollback", first.id.unwrap().as_str()]);
    let (exit, back) = read(&out);
    assert_eq!((exit, outcomes(&back)), (Some(5), vec![Refused, Refused]));
    let later = second.id.unwrap();
    assert_eq!(back.undo_first, vec![later.clone()]);
    let line = format!(
        "First undo the later sync: fleet rollback {}\n",
        &later.as_str()[..8]
    );
    assert_eq!(text.matches(&line).count(), 1, "{text}");
}

#[test]
fn a_run_is_never_told_about_another_skill() {
    let two = two();
    let folder = two.ssh("");
    let folder = folder.display();
    let line = format!(
        "TEST_LIES=1 TEST_LOSES={folder} exec {} --skip {folder}",
        test_program()
    );
    two.script("lies", &line);
    configure(&two, "lies");
    let out = two.desk.fleet(&["sync", "--target", "laptop", "--json"]);
    let (exit, synced) = read(&out);
    assert_eq!(
        (exit, outcomes(&synced)),
        (Some(6), vec![Changed, Outcome::Unknown])
    );
    assert_eq!(synced.computers[0].skills[1].run, None);
}

/// Kills this command at every step. What was not finished has to be settled first,
/// and then one command puts everything back.
#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    fn undone_after_every_kill(args: &[&str], start: impl Fn() -> World + Sync) -> usize {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let probe = start();
        let steps = pause_points(probe.command(args), &probe.path(""));
        let kills = std::sync::atomic::AtomicUsize::new(0);
        terminal::each(&steps, |&at| {
            let world = start();
            let syncs = || match world.root().exists() {
                true => world.store().list("syncs").unwrap(),
                false => Vec::new(),
            };
            let (was, before) = (versions(&world), syncs());
            let mut command = world.command(args);
            command.env("FLEET_CRASH_AT", at.to_string());
            let out = command.env("FLEET_NO_FLUSH", "1").output().unwrap();
            assert!(!out.status.success(), "{at}: {out:?}");
            kills.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let made = syncs().into_iter().filter(|name| !before.contains(name));
            let made: Vec<_> = made
                .filter_map(|name| Some(name.strip_suffix(".json")?.to_owned()))
                .collect();
            let [id] = &made[..] else {
                assert_eq!((made.len(), versions(&world)), (0, was));
                return;
            };
            if let Some(run) = world.store().unsettled_run().unwrap() {
                world.fleet(&["reconcile", run.as_str()]);
            }
            let out = world.fleet(&["rollback", id]);
            assert_eq!(out.status.code(), Some(0), "{at}: {out:?}");
            assert_eq!(versions(&world), was, "{at}");
        });
        kills.into_inner()
    }

    #[test]
    fn a_sync_that_was_killed_anywhere_can_be_undone() {
        let kills = undone_after_every_kill(&["sync"], one);
        let least = if std::env::var_os("FLEET_TEST_ALL").is_some() {
            60
        } else {
            15
        };
        assert!(kills > least, "{kills}");
    }

    #[test]
    fn a_removal_that_was_killed_anywhere_can_be_undone() {
        let placed = || {
            let world = one();
            assert_eq!(sync(&world).0, Some(0));
            world.configure(&[]);
            world
        };
        let kills = undone_after_every_kill(&["remove", "example/other"], placed);
        let least = if std::env::var_os("FLEET_TEST_ALL").is_some() {
            30
        } else {
            10
        };
        assert!(kills > least, "{kills}");
    }

    #[test]
    fn a_conflict_is_told_with_what_shows_it() {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let world = World::new();
        let mut command = world.command(&["sync"]);
        command.env("FLEET_PAUSE_AT", "1-");
        let terminal = terminal::Terminal::start(command);
        let mine = world.skill("other");
        let is_checking = || {
            let store = fleet::store::Store::open_existing(&world.root()).unwrap()?;
            let run = store.runs().unwrap().pop()?;
            let state = store.read_run(&run).unwrap()?.run().state;
            (state == RunState::Verifying).then_some(())
        };
        while terminal.pause().is_some() {
            if is_checking().is_some() && mine.is_symlink() {
                fs::remove_file(&mine).unwrap();
                fs::write(&mine, "mine").unwrap();
            }
            terminal.answer("\n");
        }
        let done = terminal.end();
        let text = String::from_utf8(done.stdout).unwrap();
        assert_eq!(done.exit, Some(5), "{text}");
        let run = world.store().runs().unwrap().remove(0);
        let start = format!("desk\n  conflict: {SKILL} for codex, run {run}\n    not-managed: ");
        assert!(text.starts_with(&start), "{text}");
        let end = format!("; 'fleet inspect {run}' says what it left\n");
        assert!(text.ends_with(&end), "{text}");
        assert_eq!(fs::read_to_string(&mine).unwrap(), "mine");
    }
}

/// Three programs that each read their instructions under a name of their own.
const PROGRAMS: [(&str, &str); 3] = [
    ("claude", "CLAUDE.md"),
    ("codex", "AGENTS.md"),
    ("gemini", "GEMINI.md"),
];

/// Where the program on this computer reads its instructions.
fn home(world: &World, program: usize) -> PathBuf {
    let (product, name) = PROGRAMS[program];
    world.path("home").join(product).join(name)
}

/// The part for all of them, and one for this program.
fn write_parts(world: &World, general: &str) {
    fs::create_dir_all(world.path("texts")).unwrap();
    fs::write(world.path("texts/general.md"), format!("{general}\n\n")).unwrap();
    for (product, _) in PROGRAMS {
        let own = world.path("texts").join(format!("{product}.md"));
        fs::write(own, format!("Only for {product}.\n")).unwrap();
    }
}

/// The programs of this target with instructions. Only `codex` has a skill.
fn programs(target: &str, world: &World) -> String {
    let mut text = String::new();
    for (number, (product, _)) in PROGRAMS.into_iter().enumerate() {
        let file = home(world, number);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let mut skills = world.path("home").join(product).join("skills");
        if product == "codex" {
            skills = world.path("skills");
            text += &format!("[targets.{target}.products.codex]\nprofiles = [\"work\"]\n");
        } else {
            fs::create_dir_all(&skills).unwrap();
            text += &format!("[targets.{target}.products.{product}]\n");
        }
        text += &format!(
            "skills = {skills:?}\n[targets.{target}.products.{product}.instructions]\n\
             file = {file:?}\nparts = [\"texts/general.md\", \"texts/{product}.md\"]\n"
        );
    }
    text
}

fn instructed() -> World {
    let world = World::new();
    world.pin_alone("1.0.0");
    write_parts(&world, "Be kind.");
    configure_programs(&world);
    world
}

fn configure_programs(world: &World) {
    let text = format!(
        "schema = 1\nowner = \"alice\"\n[targets.desk]\nplatform = \"{}\"\n\
         transport = \"local\"\n{}[profiles.work]\nskills = [\"{SKILL}\"]\n",
        fleet::version::platform(),
        programs("desk", world)
    );
    fs::write(world.path("fleet.toml"), text).unwrap();
}

/// What each program reads now.
fn read_by_programs(world: &World) -> [Option<String>; 3] {
    [0, 1, 2].map(|program| fs::read_to_string(home(world, program)).ok())
}

fn all_say(general: &str) -> [Option<String>; 3] {
    PROGRAMS.map(|(product, _)| Some(format!("{general}\n\nOnly for {product}.\n")))
}

#[test]
fn each_program_gets_its_own_instructions_and_an_undo_brings_the_old_ones_back() {
    let world = instructed();
    let out = world.fleet(&["sync"]);
    let expected = "desk\n  placed: alice/instructions for claude\n  \
                    placed: example/format-note for codex\n  \
                    placed: alice/instructions for codex\n  \
                    placed: alice/instructions for gemini\nTo undo";
    assert!(stdout(&out).starts_with(expected), "{out:?}");
    assert_eq!(read_by_programs(&world), all_say("Be kind."));
    // A link to one read-only file, which has a folder of its own.
    let release = home(&world, 1).canonicalize().unwrap();
    assert!(release.starts_with(world.root().join("releases")));
    assert_eq!(names(release.parent().unwrap()), ["AGENTS.md"]);
    let mode = fs::metadata(&release).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o444);

    let before = snapshot(&world.path("home"));
    let (exit, again) = sync(&world);
    assert_eq!((exit, outcomes(&again)), (Some(0), vec![Unchanged; 4]));
    assert_eq!((again.id, snapshot(&world.path("home"))), (None, before));

    // Only the part that all of them have.
    write_parts(&world, "Be brief.");
    let (exit, second) = sync(&world);
    let expected = vec![Changed, Unchanged, Changed, Changed];
    assert_eq!((exit, outcomes(&second)), (Some(0), expected));
    assert_eq!(read_by_programs(&world), all_say("Be brief."));

    // The text of now is no part of what an undo needs.
    fs::remove_dir_all(world.path("texts")).unwrap();
    let (exit, back) = undo(&world, &second.id);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed; 3]));
    assert_eq!(read_by_programs(&world), all_say("Be kind."));
    let (exit, _) = undo(&world, &back.id);
    assert_eq!(exit, Some(0));
    assert_eq!(read_by_programs(&world), all_say("Be brief."));
}

/// Instructions can be private.
#[test]
fn the_text_of_instructions_is_only_where_contents_are() {
    let world = instructed();
    write_parts(&world, "PRIVATE");
    symlink("nowhere", home(&world, 0)).unwrap();
    let mut said = Vec::new();
    for args in [
        &["sync", "--dry-run"][..],
        &["sync"],
        &["sync", "--take-over"],
        &["config", "check"],
    ] {
        let (text, out) = world.both(args);
        said.extend([text.into_bytes(), out.stdout, out.stderr]);
    }
    assert!(said.iter().all(|said| !terminal::contains(said, "PRIVATE")));
    let holds = |folder: &Path| {
        let all = Command::new("/usr/bin/grep")
            .args(["-rl", "PRIVATE"])
            .arg(folder)
            .output();
        let all = String::from_utf8(all.unwrap().stdout).unwrap();
        all.lines().map(PathBuf::from).collect::<Vec<_>>()
    };
    let (objects, releases) = (world.root().join("objects"), world.root().join("releases"));
    let found = holds(&world.root());
    assert_eq!(found.len(), 6, "{found:?}");
    assert!(
        found
            .iter()
            .all(|f| f.starts_with(&objects) || f.starts_with(&releases))
    );
}

#[test]
fn links_to_instructions_are_taken_over_and_come_back_as_they_were() {
    let world = instructed();
    fs::write(world.path("home/own.md"), "mine").unwrap();
    let own = world.path("home/own.md");
    let before = ["../own.md", own.to_str().unwrap(), "../nowhere.md"];
    for (program, text) in before.into_iter().enumerate() {
        symlink(text, home(&world, program)).unwrap();
    }
    let was = snapshot(&world.path("home"));
    let (exit, synced) = sync(&world);
    let expected = vec![Refused, Changed, Refused, Refused];
    assert_eq!((exit, outcomes(&synced)), (Some(5), expected));
    assert_eq!(snapshot(&world.path("home")), was);

    let (exit, synced) = read(&world.fleet(&["sync", "--take-over", "--json"]));
    let expected = vec![Changed, Unchanged, Changed, Changed];
    assert_eq!((exit, outcomes(&synced)), (Some(0), expected));
    let paths = [0, 1, 2].map(|program| home(&world, program));
    let told = paths.iter().map(|path| path.to_str().unwrap()).zip(before);
    assert_eq!(taken(&synced), told.collect::<Vec<_>>());
    assert_eq!(read_by_programs(&world), all_say("Be kind."));

    let (exit, back) = undo(&world, &synced.id);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed; 3]));
    let now = paths.each_ref().map(|path| terminal::link_text(path));
    assert_eq!(now, before.map(|text| Some(text.into())));
    assert_eq!(fs::read_to_string(&own).unwrap(), "mine");
}

/// Before the first sync, and after it: an editor often puts a new file in the place of
/// a link.
#[test]
fn instructions_that_somebody_wrote_there_stay() {
    let world = instructed();
    fs::write(home(&world, 0), "mine").unwrap();
    fs::create_dir(home(&world, 1)).unwrap();
    let refused = |expected: &[Outcome], codes: &[ErrorCode]| {
        let (exit, synced) = read(&world.fleet(&["sync", "--take-over", "--json"]));
        assert_eq!((exit, outcomes(&synced)), (Some(5), expected.to_vec()));
        let skills = synced.computers.iter().flat_map(|c| &c.skills);
        let reasons = skills.filter_map(|skill| skill.reason.as_ref());
        assert_eq!(reasons.map(|e| e.code).collect::<Vec<_>>(), codes);
    };
    let not_managed = ErrorCode::NotManaged;
    refused(
        &[Refused, Changed, Refused, Changed],
        &[not_managed, not_managed],
    );
    assert_eq!(fs::read_to_string(home(&world, 0)).unwrap(), "mine");
    assert_eq!(names(&home(&world, 1)), [""; 0]);

    fs::remove_file(home(&world, 2)).unwrap();
    fs::write(home(&world, 2), "mine too").unwrap();
    // This one is behind a link of Fleet, and was made writable for it.
    fs::remove_dir(home(&world, 1)).unwrap();
    refused(
        &[Refused, Unchanged, Changed, Refused],
        &[not_managed, not_managed],
    );
    let release = home(&world, 1).canonicalize().unwrap();
    chmod(&release, 0o644);
    fs::write(&release, "edited").unwrap();
    write_parts(&world, "Be brief.");
    refused(
        &[Refused, Unchanged, Refused, Refused],
        &[not_managed, ErrorCode::ModifiedRelease, not_managed],
    );
    let expected = ["mine", "edited", "mine too"].map(|text| Some(text.into()));
    assert_eq!(read_by_programs(&world), expected);
}

/// At every step: the old text or the new one, and a next sync finishes the work.
#[cfg(feature = "crash-test")]
mod crash_test_instructions {
    use super::*;

    #[test]
    fn new_instructions_that_were_interrupted_anywhere_are_settled() {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let ready = || {
            let world = instructed();
            assert!(
                world
                    .command(&["sync"])
                    .env("FLEET_NO_FLUSH", "1")
                    .status()
                    .unwrap()
                    .success()
            );
            fs::write(world.path("texts/codex.md"), "New.").unwrap();
            world
        };
        let probe = ready();
        let steps = pause_points(probe.command(&["sync"]), &probe.path(""));
        let kills = std::sync::atomic::AtomicUsize::new(0);
        terminal::each(&steps, |&at| {
            let world = ready();
            let sync = |at: Option<usize>| {
                let mut command = world.command(&["sync"]);
                if let Some(at) = at {
                    command.env("FLEET_CRASH_AT", at.to_string());
                }
                command.env("FLEET_NO_FLUSH", "1").status().unwrap()
            };
            let is_done = sync(Some(at)).success();
            let now = fs::read_to_string(home(&world, 1)).unwrap();
            let texts = ["Only for codex.", "New."].map(|own| format!("Be kind.\n\n{own}\n"));
            assert!(texts.contains(&now), "{at}: {now:?}");
            assert!(!is_done, "{at}");
            kills.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(run) = world.store().unsettled_run().unwrap() {
                let out = world.fleet(&["reconcile", run.as_str()]);
                assert_eq!(out.status.code(), Some(0), "{at}: {out:?}");
            }
            assert!(sync(None).success(), "{at}");
            assert_eq!(fs::read_to_string(home(&world, 1)).unwrap(), texts[1]);
        });
        let kills = kills.into_inner();
        let least = if std::env::var_os("FLEET_TEST_ALL").is_some() {
            40
        } else {
            10
        };
        assert!(kills > least, "{kills}");
    }
}

/// Offers and accepts a pairing with these instruction files on the laptop.
fn pair_for(two: &Two, files: &[(&str, &Path)]) {
    let mut args = offer_args(&two.laptop);
    for (product, _) in PROGRAMS
        .into_iter()
        .filter(|(product, _)| *product != "codex")
    {
        let folder = two.laptop.path("home").join(product).join("skills");
        args.extend([
            "--product".into(),
            format!("{product}={}", folder.display()),
        ]);
    }
    for (product, file) in files {
        args.extend([
            "--instructions".into(),
            format!("{product}={}", file.display()),
        ]);
    }
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let done = two.typed(&two.laptop, &args, "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    for (product, file) in files {
        let line = format!("      {product}: {file:?}\r\n");
        assert!(done.screen.contains(&line), "{line} {}", done.screen);
    }
    let asks = done.screen.contains("the general instructions");
    assert_eq!(asks, !files.is_empty(), "{}", done.screen);
    let code = stored_offer(&two.laptop).unwrap().code;
    two.hide(code.shown());
    two.accept(&code).unwrap();
}

#[test]
fn another_computer_only_gets_the_instructions_that_it_agreed_to() {
    let two = Two::new();
    two.desk.pin_alone("1.0.0");
    write_parts(&two.desk, "Be kind.");
    let products = programs("laptop", &two.laptop);
    let config = fs::read_to_string(two.desk.path("fleet.toml")).unwrap();
    let start = config.find("profiles = [\"work\"]\n\n[targets").unwrap();
    let end = config.find("[profiles.work]").unwrap();
    let config = [&config[..start], &products, &config[end..]].concat();
    fs::write(two.desk.path("fleet.toml"), &config).unwrap();

    // A pairing from before this existed: the skills arrive all the same.
    pair_for(&two, &[]);
    let (exit, synced) = sync(&two.desk);
    let of = |synced: &Synced, outcome| {
        let skills = synced.computers[0].skills.iter();
        let these = skills.filter(|skill| skill.outcome == outcome);
        let mut these: Vec<_> = these
            .map(|s| (s.product.to_string(), s.skill.to_string()))
            .collect();
        these.sort();
        these
    };
    let text = |product: &str| (product.to_owned(), "alice/instructions".to_owned());
    let skill = || ("codex".to_owned(), SKILL.to_owned());
    assert_eq!(exit, Some(5), "{synced:?}");
    assert_eq!(of(&synced, Changed), [skill()]);
    assert_eq!(
        of(&synced, Refused),
        ["claude", "codex", "gemini"].map(text)
    );
    let reasons = synced.computers[0]
        .skills
        .iter()
        .filter_map(|s| s.reason.as_ref());
    for reason in reasons {
        assert_eq!(reason.code, ErrorCode::NotPermitted, "{reason}");
        let text = reason.to_string();
        assert!(
            text.contains("--instructions") && text.contains("fleet pair accept laptop"),
            "{text}"
        );
    }
    assert_eq!(read_by_programs(&two.laptop), [None, None, None]);

    // Two of the three, and one of those is another file than the configuration has.
    let elsewhere = two.laptop.path("home/AGENTS.md");
    let first = home(&two.laptop, 0);
    pair_for(&two, &[("claude", &first), ("codex", &elsewhere)]);
    let (exit, synced) = sync(&two.desk);
    assert_eq!(exit, Some(5), "{synced:?}");
    assert_eq!(of(&synced, Changed), [text("claude")]);
    assert_eq!(of(&synced, Refused), ["codex", "gemini"].map(text));
    assert!(!elsewhere.exists());

    // All of them. The source can be gone by the time that it is needed there.
    let files = [0, 1, 2].map(|program| home(&two.laptop, program));
    let files: Vec<_> = PROGRAMS
        .iter()
        .map(|(p, _)| *p)
        .zip(files.iter().map(PathBuf::as_path))
        .collect();
    pair_for(&two, &files);
    let (exit, _) = sync(&two.desk);
    assert_eq!(exit, Some(0));
    assert_eq!(read_by_programs(&two.laptop), all_say("Be kind."));
    write_parts(&two.desk, "Be brief.");
    let (exit, second) = sync(&two.desk);
    assert_eq!((exit, of(&second, Changed).len()), (Some(0), 3));
    assert_eq!(read_by_programs(&two.laptop), all_say("Be brief."));
    let (exit, _) = undo(&two.desk, &second.id);
    assert_eq!(exit, Some(0));
    assert_eq!(read_by_programs(&two.laptop), all_say("Be kind."));
}

/// Only an undo takes instructions away.
#[test]
fn instructions_are_not_removed_like_a_skill() {
    let world = instructed();
    let (_, placed) = sync(&world);
    let refused = |world: &World, more: &[&str]| {
        let now = || (world.store().runs().unwrap(), world.untouched());
        let was = now();
        let (text, out) = world.both(&[&["remove", "alice/instructions"], more].concat());
        let Failure { error, .. } = decode(&out.stdout).unwrap();
        assert_eq!(error.code, ErrorCode::InvalidValue);
        assert!(text.contains("'fleet rollback'"), "{text}");
        assert_eq!(now(), was);
    };
    for more in [&[][..], &["--dry-run"], &["--target", "desk"]] {
        refused(&world, more);
    }
    assert_eq!(read_by_programs(&world), all_say("Be kind."));
    // Not one computer is asked.
    let two = two();
    let connections = two.wire().len();
    refused(&two.desk, &[]);
    assert_eq!(two.wire().len(), connections);

    // A skill goes and comes back without them.
    let file = world.path("fleet.toml");
    let text = fs::read_to_string(&file).unwrap();
    let without = text.replace(&format!("skills = [\"{SKILL}\"]"), "skills = []");
    fs::write(&file, without).unwrap();
    let (exit, gone) = remove(&world, SKILL);
    let expected = vec![Unchanged, Changed, Unchanged];
    assert_eq!((exit, outcomes(&gone)), (Some(0), expected));
    assert_eq!(read_by_programs(&world), all_say("Be kind."));
    assert_eq!(undo(&world, &gone.id).0, Some(0));

    let (exit, back) = undo(&world, &placed.id);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed; 4]));
    assert_eq!(read_by_programs(&world), [None, None, None]);
}

/// All instructions of an owner have one name, also those in the same folder.
#[test]
fn two_programs_can_have_their_instructions_in_one_folder() {
    let world = instructed();
    let [codex, gemini] = ["AGENTS.md", "GEMINI.md"].map(|name| world.path("skills").join(name));
    let file = world.path("fleet.toml");
    let mut text = fs::read_to_string(&file).unwrap();
    for (program, new) in [(1, &codex), (2, &gemini)] {
        text = text.replace(&format!("{:?}", home(&world, program)), &format!("{new:?}"));
    }
    fs::write(&file, text).unwrap();
    assert_eq!(sync(&world).0, Some(0));
    let was = fs::read_to_string(&codex).unwrap();

    fs::write(world.path("texts/codex.md"), "Something else.").unwrap();
    let (exit, second) = sync(&world);
    let expected = vec![Unchanged, Unchanged, Changed, Unchanged];
    assert_eq!((exit, outcomes(&second)), (Some(0), expected));
    let (exit, back) = undo(&world, &second.id);
    let expected = (Some(0), vec![Changed]);
    assert_eq!((exit, outcomes(&back)), expected, "{back:?}");
    assert_eq!(fs::read_to_string(&codex).unwrap(), was);
    assert!(gemini.exists());
}

#[test]
fn instructions_of_another_installation_are_never_taken_over() {
    let world = instructed();
    assert_eq!(sync(&world).0, Some(0));
    let was = snapshot(&world.path("home"));
    let mut command = world.command(&["sync", "--take-over", "--json"]);
    command.env("FLEET_HOME", world.path("private/second"));
    let (exit, refused) = read(&command.output().unwrap());
    assert_eq!((exit, outcomes(&refused)), (Some(5), vec![Refused; 4]));
    for skill in &refused.computers[0].skills {
        let why = skill.reason.as_ref().unwrap();
        assert_eq!(why.code, ErrorCode::ForeignOwner, "{why}");
    }
    assert_eq!(snapshot(&world.path("home")), was);
}

/// Otherwise each sync would replace the text of one program with that of another.
#[test]
fn two_programs_never_get_the_same_file_under_two_paths() {
    let world = instructed();
    symlink(world.path(""), world.path("around")).unwrap();
    let file = world.path("fleet.toml");
    let text = fs::read_to_string(&file).unwrap();
    let mut pairs = vec![("home/codex", "around/home/codex")];
    if cfg!(target_os = "macos") {
        // One folder for a Mac: composed and decomposed, and in capitals.
        pairs.push(("home/caf\u{e9}", "home/cafe\u{301}"));
        pairs.push(("home/caf\u{e9}", "home/caf\u{c9}"));
    }
    for (codex, claude) in pairs {
        fs::create_dir_all(world.path(codex)).unwrap();
        let mut text = text.clone();
        for (program, folder) in [(0, claude), (1, codex)] {
            let old = home(&world, program);
            let new = format!("\"{}/AGENTS.md\"", world.path(folder).display());
            text = text.replace(&format!("{old:?}"), &new);
        }
        fs::write(&file, &text).unwrap();
        let check = world.fleet(&["config", "check"]);
        assert_eq!(check.status.code(), Some(0), "{check:?}");
        let was = (world.untouched(), snapshot(&world.path("home")));
        for more in [&[][..], &["--dry-run"], &["--take-over"]] {
            let (exit, refused) = read(&world.fleet(&[&["sync", "--json"], more].concat()));
            let computer = &refused.computers[0];
            let error = computer.error.as_ref().unwrap();
            assert_eq!(error.code, ErrorCode::NameConflict, "{claude}: {error}");
            assert_eq!((exit, computer.skills.len()), (Some(5), 0));
            let now = (world.untouched(), snapshot(&world.path("home")));
            assert_eq!(now, was, "{claude}");
        }
        // These have no way to place instructions.
        let plan = [
            "plan",
            "desk",
            "skill:alice/instructions",
            "--product",
            "codex",
        ];
        assert_ne!(world.fleet(&plan).status.code(), Some(0));
        assert!(world.store().runs().unwrap().is_empty());
    }

    fs::write(&file, text).unwrap();
    assert_eq!(sync(&world).0, Some(0));
    assert_eq!(read_by_programs(&world), all_say("Be kind."));
}
