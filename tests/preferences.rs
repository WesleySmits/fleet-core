//! What a person wants of their projects: saying it, seeing it in the list, taking it
//! back, and that nothing of it can get lost.

#[allow(dead_code)]
#[path = "support/repository.rs"]
mod repository;
#[allow(dead_code)]
#[path = "support/route.rs"]
mod route;
#[allow(dead_code)]
mod support;
#[allow(dead_code)]
#[path = "support/talk.rs"]
mod talk;
#[allow(dead_code)]
#[path = "support/terminal.rs"]
mod terminal;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use fleet::contract::{decode, encode};
use fleet::error::ErrorCode;
use fleet::failure::Failure;
use fleet::model::{
    Attention, ByProject, CheckoutId, CheckoutTasks, Edit, Listing, Preferences, Problems,
    ProjectId, ProjectState, Source, Tasks,
};
use fleet::projects::Projects;
use fleet::projects::prefer::{Changed, Shown};
use repository::{git, large, many_preferences, repository};
use route::{Two, perform};
use world::*;

const RESULT: &str = "projects/this-computer.json";
const FILE: &str = "projects/preferences.json";

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

fn folder(world: &World, name: &str) -> PathBuf {
    world.path("private/Projects").join(name)
}

/// A computer where somebody looked and found these projects.
fn world(names: &[&str]) -> World {
    let world = World::new();
    fs::remove_file(world.path("fleet.toml")).unwrap();
    for name in names {
        repository(&folder(&world, name));
    }
    look(&world);
    world
}

fn look(world: &World) {
    let out = world.fleet(&["projects", "--refresh"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
}

fn id(world: &World, name: &str) -> ProjectId {
    ProjectId::of(folder(world, name).join(".git").to_str().unwrap())
}

fn shown(world: &World) -> Shown {
    decode(&world.fleet(&["projects", "--json"]).stdout).unwrap()
}

fn preferences(world: &World) -> ByProject {
    shown(world).preferences.unwrap()
}

/// Gives a command after `fleet projects` that has to work.
fn does(world: &World, args: &[&str]) -> Changed {
    let out = world.fleet(&[&["projects"], args, &["--json"]].concat());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    decode(&out.stdout).unwrap()
}

fn text(world: &World, args: &[&str]) -> String {
    let out = world.fleet(&[&["projects"], args].concat());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    stdout(&out)
}

/// The code of a command that fails, which changes nothing at all.
fn refused(world: &World, args: &[&str]) -> (ErrorCode, String) {
    let before = world.store().read(FILE).unwrap();
    let out = world.fleet(&[&["projects"], args, &["--json"]].concat());
    let Failure { error, .. } = decode(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(error.code.exit_code().into()));
    assert_eq!(world.store().read(FILE).unwrap(), before, "{args:?}");
    (error.code, error.to_string())
}

/// Replaces what the last look found.
fn edit(world: &World, change: impl FnOnce(&mut Listing, &mut Tasks)) {
    let bytes = world.store().read(RESULT).unwrap().unwrap();
    let mut seen: Projects = decode(&bytes).unwrap();
    let source = seen.projects.unwrap();
    let mut listing = source.data().unwrap().clone();
    let mut tasks = Tasks::default();
    change(&mut listing, &mut tasks);
    let at = source.read_at_ms();
    seen.projects = Some(Source::new(at, listing, Problems::default()));
    seen.tasks = Some(Source::new(at, tasks, Problems::default()));
    let bytes = encode(&seen).unwrap();
    world.store().replace(RESULT, &bytes).unwrap();
}

/// The part of the text below this title, up to the next empty line.
fn part<'a>(text: &'a str, title: &str) -> &'a str {
    let start = text
        .find(title)
        .unwrap_or_else(|| panic!("{title}: {text}"));
    let rest = &text[start..];
    &rest[..rest.find("\n\n").unwrap_or(rest.len())]
}

#[test]
fn each_kind_of_change_is_told_and_can_be_undone() {
    let world = world(&["shop"]);
    let (shop, side) = (folder(&world, "shop"), world.path("side"));
    let side = side.to_str().unwrap();
    git(&shop, &["worktree", "add", "--quiet", side]);
    look(&world);
    // Something that has to stay all the time.
    does(&world, &["pin", "shop"]);
    does(&world, &["park", "shop"]);
    let before = preferences(&world);
    let files = [snapshot(&shop), snapshot(Path::new(side))];
    for (args, told) in [
        (&["hide", "shop"][..], "parked -> hidden"),
        (&["activate", "shop"], "parked -> active"),
        (&["unpin", "shop"], "pinned -> not pinned"),
        (&["prefer", "shop", side], "main checkout -> checkout "),
    ] {
        let said = text(&world, args);
        assert!(said.contains(told) && said.contains("shop"), "{said}");
        assert!(said.contains("Undo: fleet projects undo\n"), "{said}");
        assert_ne!(preferences(&world), before);
        let undone = does(&world, &["undo"]);
        assert_eq!(undone.changes[0].name.as_deref(), Some("shop"));
        assert!(!undone.can_undo);
        assert_eq!(preferences(&world), before, "{args:?}");
        assert_eq!(refused(&world, &["undo"]).0, ErrorCode::NothingToRollBack);
    }
    assert_eq!([snapshot(&shop), snapshot(Path::new(side))], files);

    // What is so already is no change, and leaves the last one to undo.
    let changed = does(&world, &["unpin", "shop"]);
    assert!(changed.can_undo && changed.changes[0].before.is_pinned);
    let same = text(&world, &["park", "shop"]);
    assert!(same.contains("was so already") && !same.contains("Undo"));
    does(&world, &["undo"]);
    assert_eq!(preferences(&world), before);
}

#[test]
fn an_undo_works_after_the_project_went_away() {
    let world = world(&["shop", "notes"]);
    does(&world, &["hide", "shop", "notes"]);
    let id = id(&world, "shop");
    fs::remove_dir_all(folder(&world, "shop")).unwrap();
    look(&world);
    // It stays for when the project comes back.
    assert_eq!(preferences(&world)[&id].state, ProjectState::Hidden);
    let undone = does(&world, &["undo"]);
    assert_eq!(undone.changes.len(), 2);
    let gone = undone.changes.iter().find(|c| c.project == id).unwrap();
    assert_eq!(gone.name, None);
    assert!(preferences(&world).is_empty());

    // Without an undo, one that is gone can also be made as it was.
    let shop = folder(&world, "shop");
    repository(&shop);
    let side = world.path("side");
    let side = side.to_str().unwrap();
    git(&shop, &["worktree", "add", "-q", side]);
    look(&world);
    does(&world, &["prefer", "shop", side]);
    does(&world, &["pin", "notes"]);
    fs::remove_dir_all(&shop).unwrap();
    look(&world);
    does(&world, &["prefer", id.as_str()]);
    assert!(!preferences(&world).contains_key(&id));

    // Without any state there is nothing to undo either.
    let other = World::new();
    assert_eq!(refused(&other, &["undo"]).0, ErrorCode::NothingToRollBack);
}

#[test]
fn a_damaged_file_and_one_of_a_newer_fleet_are_never_replaced() {
    let world = world(&["shop"]);
    does(&world, &["hide", "shop"]);
    let newer =
        br#"{"data":{},"schema":"fleet.project-preferences","version":{"major":2,"minor":0}}"#;
    for (bytes, code) in [
        (&b"{\"schema\":"[..], ErrorCode::InvalidMessage),
        (newer, ErrorCode::UnsupportedVersion),
    ] {
        world.store().replace(FILE, bytes).unwrap();
        for args in [&["park", "shop"][..], &["undo"]] {
            let (refused, message) = refused(&world, args);
            assert_eq!(refused, code);
            assert!(message.contains(FILE), "{message}");
        }
        // The list has everything, also what was hidden.
        for more in [&[][..], &["--refresh"]] {
            let (text, out) = world.both(&[&["projects"], more].concat());
            assert_eq!(out.status.code(), Some(1));
            assert!(text.contains("  shop ") && text.contains("Preferences: could not be read"));
            let seen: Shown = decode(&out.stdout).unwrap();
            assert_eq!(seen.preferences, None);
            assert_eq!(seen.preferences_error.unwrap().code, code);
            assert_eq!(seen.projects.unwrap().data().unwrap().projects.len(), 1);
        }
        assert_eq!(world.store().read(FILE).unwrap().unwrap(), bytes);
    }
}

#[test]
fn one_wrong_name_changes_nothing() {
    let world = world(&["shop", "a/notes", "b/notes"]);
    let (one, two) = (id(&world, "a/notes"), id(&world, "b/notes"));
    let (code, message) = refused(&world, &["park", "shop", "notes"]);
    assert_eq!(code, ErrorCode::InvalidValue);
    assert!(message.contains(one.as_str()) && message.contains(two.as_str()));
    let (code, message) = refused(&world, &["pin", "shop", "\u{1b}[2Jnothing"]);
    assert_eq!(code, ErrorCode::InvalidValue);
    assert!(message.contains("--refresh") && !message.contains('\u{1b}'));
    for wrong in [
        &["park"][..],
        &["prefer"],
        &["undo", "shop"],
        &["sell", "shop"],
        &["park", "shop", "--refresh"],
        &["park", "shop", "--all"],
    ] {
        assert_eq!(refused(&world, wrong).0, ErrorCode::Usage, "{wrong:?}");
    }
    let elsewhere = folder(&world, "a/notes");
    let wrong = ["prefer", "shop", elsewhere.to_str().unwrap()];
    assert_eq!(refused(&world, &wrong).0, ErrorCode::InvalidValue);
    assert!(!world.root().join(FILE).exists());

    // By the start of its ID, and the same one twice.
    let changed = does(&world, &["park", &one.as_str()[..11], one.as_str(), "shop"]);
    assert_eq!(changed.changes.len(), 2);
    assert!(!preferences(&world).contains_key(&two));
}

#[test]
fn a_hostile_name_cannot_steer_the_terminal() {
    let name = "x\u{1b}[2J\nUndo: rm";
    let world = world(&[name]);
    let id = id(&world, name);
    let said = text(&world, &["pin", id.as_str()]);
    assert!(
        !said.contains('\u{1b}') && said.lines().count() == 2,
        "{said}"
    );
    let changed = does(&world, &["park", id.as_str()]);
    assert_eq!(changed.changes[0].name.as_deref(), Some(name));
    assert!(!text(&world, &[]).contains('\u{1b}'));
}

#[test]
fn the_list_follows_the_preferences_and_leaves_nothing_out_in_silence() {
    let names = ["busy", "calm", "first", "gone", "lost", "tired", "waits"];
    let world = world(&names);
    let calm = |listing: &mut Listing, name: &str| {
        let mut all = listing.projects.iter_mut();
        let project = all.find(|p| p.name == name).unwrap();
        project.checkouts[0].attention.clear();
    };
    edit(&world, |listing, tasks| {
        calm(listing, "calm");
        calm(listing, "first");
        let mut all = listing.projects.iter_mut();
        let lost = all.find(|p| p.name == "lost").unwrap();
        // Only a checkout of it could not be read.
        lost.checkouts[0].attention = vec![Attention::Unreadable];
        let mut waiting = |name: &str| {
            let path = folder(&world, name);
            tasks.checkouts.push(CheckoutTasks {
                checkout: CheckoutId::of(path.to_str().unwrap()),
                tasks: 1,
                running: 0,
                waiting: 1,
                last_active_ms: 5,
            });
        };
        waiting("waits");
        waiting("gone");
        tasks.checkouts.sort_by(|a, b| a.checkout.cmp(&b.checkout));
    });
    let before = shown(&world);
    does(&world, &["park", "tired", "waits"]);
    does(&world, &["hide", "gone", "lost"]);
    does(&world, &["pin", "first", "busy"]);

    let list = text(&world, &[]);
    let attention = part(&list, "Needs attention");
    assert!(attention.contains("1 waiting for you, parked"), "{list}");
    // The pinned one is above the one that weighs more.
    let at = |name: &str| attention.find(name).unwrap();
    assert!(at("* busy") < at("  waits"), "{list}");
    let rest = part(&list, "Nothing to do");
    assert!(rest.find("* first").unwrap() < rest.find("  calm").unwrap());
    let parked = part(&list, "Parked");
    assert!(parked.contains("  tired ") && !parked.contains("waits"));
    assert!(parked.contains("1 no remote") && list.contains("\n* pinned\n"));
    assert!(!list.contains("  gone ") && !list.contains("  lost "));
    let line = "2 projects are hidden, 1 could not be read, 1 with a task that waits for you; \
                --all shows them\n";
    assert!(list.ends_with(line), "{list}");

    let all = text(&world, &["--all"]);
    let hidden = part(&all, "Hidden");
    assert!(hidden.contains("  gone ") && hidden.contains("  lost "));
    assert!(!all.contains("--all"));
    // Programs get everything, as the look found it.
    let after = shown(&world);
    assert_eq!(
        (after.projects, after.tasks),
        (before.projects, before.tasks)
    );
    assert_eq!(after.preferences.unwrap().len(), 6);
}

#[test]
fn the_preferred_checkout_gives_the_branch_until_it_is_gone() {
    let world = world(&["shop"]);
    let (shop, side) = (folder(&world, "shop"), world.path("side"));
    git(
        &shop,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "sale",
            side.to_str().unwrap(),
        ],
    );
    look(&world);
    assert!(!text(&world, &[]).contains("sale"));
    // The path of the test can be behind a link, and so can that of a person.
    let link = world.path("link");
    std::os::unix::fs::symlink(&side, &link).unwrap();
    does(&world, &["prefer", "shop", link.to_str().unwrap()]);
    let chosen = CheckoutId::of(side.to_str().unwrap());
    let stored = preferences(&world)[&id(&world, "shop")].clone();
    assert_eq!(stored.checkout, Some(chosen.clone()));
    assert!(text(&world, &[]).contains(" sale "));

    let lost = format!("the preferred checkout {chosen} is not there any more");
    fs::remove_dir_all(&side).unwrap();
    look(&world);
    // Git still knows it now, and then it does not.
    for _ in 0..2 {
        let list = text(&world, &[]);
        assert!(list.contains(&lost) && list.contains(" main "), "{list}");
        git(&shop, &["worktree", "prune"]);
        look(&world);
    }
    does(&world, &["prefer", "shop", shop.to_str().unwrap()]);
    assert!(!text(&world, &[]).contains("preferred checkout"));
    assert!(preferences(&world).is_empty());
}

#[test]
fn preferences_for_a_paired_computer_stay_here() {
    let two = Two::new();
    two.pair();
    let there = |args: &[&str]| {
        let all = [&["projects"], args, &["--target", "laptop", "--json"]].concat();
        two.fleet(&two.desk, &all)
    };
    repository(&two.laptop.path("private/Projects/shop"));
    assert_eq!(there(&["--refresh"]).status.code(), Some(0));
    let stored = snapshot(&two.laptop.root().join("projects"));
    let out = there(&["park", "shop"]);
    let changed: Changed = decode(&out.stdout).unwrap();
    assert_eq!(changed.target.unwrap().as_str(), "laptop");
    let seen: Shown = decode(&there(&[]).stdout).unwrap();
    assert_eq!(seen.preferences.unwrap().len(), 1);
    // Neither that computer nor the list of this one knows about it.
    assert_eq!(snapshot(&two.laptop.root().join("projects")), stored);
    assert!(preferences(&two.laptop).is_empty() && preferences(&two.desk).is_empty());
    let (code, _) = refused(&two.desk, &["undo"]);
    assert_eq!(code, ErrorCode::NothingToRollBack);
    // The undo does not need the other computer.
    fs::rename(two.laptop.root(), two.laptop.path("away")).unwrap();
    assert_ne!(there(&["hide", "shop"]).status.code(), Some(0));
    let undone: Changed = decode(&there(&["undo"]).stdout).unwrap();
    assert_eq!(undone.changes[0].before.state, ProjectState::Parked);
}

#[test]
fn the_name_of_this_computer_gives_the_same_preferences() {
    let world = World::new();
    repository(&folder(&world, "shop"));
    look(&world);
    let changed = does(&world, &["park", "shop", "--target", "desk"]);
    assert_eq!(changed.target, None);
    assert_eq!(preferences(&world).len(), 1);
    does(&world, &["undo"]);
    assert!(preferences(&world).is_empty());
}

#[test]
fn a_state_folder_that_is_full_or_read_only_keeps_what_was_there() {
    let world = world(&["shop", "notes"]);
    does(&world, &["hide", "notes"]);
    let folder = world.root().join("projects");
    let before = snapshot(&folder);
    chmod(&folder, 0o500);
    let locked = world.fleet(&["projects", "park", "shop"]);
    chmod(&folder, 0o700);
    assert_eq!(locked.status.code(), Some(1), "{locked:?}");

    // No file can grow, like on a disk without room.
    let mut full = Command::new("/bin/sh");
    let script = "trap '' XFSZ; ulimit -f 0; exec \"$@\"";
    full.args(["-c", script, "sh", env!("CARGO_BIN_EXE_fleet")]);
    full.args(["projects", "park", "shop"]).env_clear();
    full.env("HOME", world.path("private"));
    let full = full.env("FLEET_HOME", world.root()).output().unwrap();
    assert_eq!(full.status.code(), Some(1), "{full:?}");
    let after = snapshot(&folder);
    // Only the time of the folder itself can differ.
    assert_eq!(after.len(), before.len());
    let file = |all: &[String]| all.iter().find(|line| line.contains(FILE)).cloned();
    assert_eq!(file(&after), file(&before));
    does(&world, &["undo"]);
    assert!(preferences(&world).is_empty());
}

#[test]
fn commands_at_the_same_time_lose_nothing() {
    let names: Vec<_> = (0..8).map(|number| format!("p{number}")).collect();
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    let world = world(&names);
    // One that already began waits, and then adds to what is there by then.
    let store = world.store();
    let lock = store.lock("project-preferences").unwrap();
    let start = |args: &[&str]| {
        let mut command = world.command(&[&["projects"], args].concat());
        command.stdout(Stdio::null()).spawn().unwrap()
    };
    let mut waits = start(&["pin", "p0"]);
    std::thread::sleep(Duration::from_millis(200));
    assert!(waits.try_wait().unwrap().is_none());
    let mut other = Preferences::default();
    let parked = Edit::State(ProjectState::Parked);
    other
        .change(None, &[id(&world, "p1")].into(), &parked)
        .unwrap();
    store.replace(FILE, &encode(&other).unwrap()).unwrap();
    drop(lock);
    assert!(waits.wait().unwrap().success());
    assert_eq!(preferences(&world).len(), 2);

    let all: Vec<_> = names.iter().map(|name| start(&["hide", name])).collect();
    for mut one in all {
        assert!(one.wait().unwrap().success());
    }
    let hidden = preferences(&world);
    assert_eq!(hidden.len(), 8);
    assert!(hidden.values().all(|p| p.state == ProjectState::Hidden));
    assert!(hidden[&id(&world, "p0")].is_pinned);
}

#[test]
fn a_full_list_with_as_many_preferences_as_there_can_be_is_shown_whole() {
    let world = world(&["shop"]);
    let bytes = world.store().read(RESULT).unwrap().unwrap();
    let seen = large(&decode(&bytes).unwrap());
    let wanted = many_preferences(&seen);
    let store = world.store();
    store.replace(RESULT, &encode(&seen).unwrap()).unwrap();
    store.replace(FILE, &encode(&wanted).unwrap()).unwrap();
    let after = shown(&world);
    let all = |projects: Option<Source<Listing>>| {
        let listing = projects.unwrap().data().unwrap().clone();
        (listing.projects, listing.projects_left_out)
    };
    assert_eq!(all(after.projects), all(seen.projects));
    assert_eq!(after.preferences.as_ref(), Some(wanted.of(None)));
    // The one that is full says so, and room can be made.
    let (code, message) = refused(&world, &["pin", ProjectId::of("0").as_str(), "shop"]);
    assert_eq!(code, ErrorCode::MessageTooLarge);
    assert!(message.contains("1000"), "{message}");
    does(&world, &["activate", ProjectId::of("0").as_str()]);
}

/// The fields and values that a client can count on, and no others.
#[test]
fn clients_can_rely_on_the_answer_to_a_change() {
    let promised = include_bytes!("client/projects-changed.json");
    let read: Changed = decode(promised).unwrap();
    let [now, promised] = [&encode(&read).unwrap()[..], promised]
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap());
    assert_eq!(now, promised);
}

/// Each time one step later, until it is done. In between there is only the old or the
/// new file, and the undo belongs to it.
#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    #[test]
    fn a_change_or_undo_that_stops_anywhere_is_done_or_not_done() {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let world = world(&["shop", "notes"]);
        does(&world, &["pin", "notes"]);
        let old = world.store().read(FILE).unwrap();
        does(&world, &["park", "shop"]);
        let new = world.store().read(FILE).unwrap();
        does(&world, &["undo"]);
        let undone = world.store().read(FILE).unwrap();
        for (args, before, after) in [
            (&["projects", "park", "shop"][..], &old, &new),
            (&["projects", "undo"], &new, &undone),
        ] {
            for variable in ["FLEET_CRASH_AT", "FLEET_FAIL_AT"] {
                let (mut is_old, mut is_new) = (0, 0);
                for step in 1.. {
                    let bytes = before.as_ref().unwrap();
                    world.store().replace(FILE, bytes).unwrap();
                    let mut command = world.command(args);
                    let out = command.env(variable, step.to_string()).output().unwrap();
                    let there = world.store().read(FILE).unwrap();
                    if out.status.success() {
                        assert_eq!(there, *after);
                        break;
                    }
                    is_old += u32::from(there == *before);
                    is_new += u32::from(there == *after);
                    assert_eq!(is_old + is_new, step, "{out:?}");
                    if stdout(&out).is_empty() && stderr(&out).contains("power") {
                        assert_eq!(there, *after);
                        // The same command again is not a success before the disk has it.
                        if args[1] == "park" {
                            let mut again = world.command(args);
                            let again = again.env("FLEET_FAIL_AT", "1-").output().unwrap();
                            assert!(!again.status.success(), "{again:?}");
                        }
                    }
                }
                assert!(is_old > 0 && is_new > 0, "{variable}: {is_old} {is_new}");
            }
        }
    }
}
