//! `fleet projects`: what is found, what stays known, and that a slow project holds
//! up nobody.

#[path = "support/app.rs"]
mod app;
#[allow(dead_code)]
#[path = "support/did.rs"]
mod did;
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
use std::io::Write as _;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use app::App;
use did::did;
use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::look::{Here, Seen};
use fleet::measure::clock;
use fleet::model::{
    Attention, Checkout, CheckoutId, Listing, Problems, Project, SinceState, Source, SourceState,
    StepState, Tasks,
};
use fleet::projects::prefer::Shown;
use fleet::projects::{Projects, refresh};
use fleet::worker::Reply;
use repository::{ask, commit, git, large, let_go, make_slow, printed, real_git, repository};
use route::{Two, perform};
use world::*;

const REFRESH: [&str; 2] = ["projects", "--refresh"];
const RESULT: &str = "projects/this-computer.json";

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

/// Without a configuration, so that the folder in the home folder is used.
fn world() -> World {
    let world = World::new();
    fs::remove_file(world.path("fleet.toml")).unwrap();
    fs::create_dir(home(&world)).unwrap();
    world
}

fn home(world: &World) -> PathBuf {
    world.path("private/Projects")
}

fn look(world: &World) -> Projects {
    let out = world.fleet(&[&REFRESH[..], &["--json"]].concat());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    printed(&out)
}

fn listing(projects: &Projects) -> &Listing {
    projects.projects.as_ref().unwrap().data().unwrap()
}

fn state(projects: &Projects) -> SourceState {
    projects.projects.as_ref().unwrap().state()
}

fn names(projects: &Projects) -> Vec<(&str, bool)> {
    let projects = listing(projects).projects.iter();
    projects.map(|p| (p.name.as_str(), p.is_seen)).collect()
}

fn project<'a>(projects: &'a Projects, name: &str) -> &'a Project {
    let mut all = listing(projects).projects.iter();
    all.find(|p| p.name == name).unwrap()
}

fn checkout<'a>(project: &'a Project, path: &Path) -> &'a Checkout {
    let mut all = project.checkouts.iter();
    all.find(|c| Path::new(&c.path) == path).unwrap()
}

#[test]
fn it_shows_every_checkout_with_its_state_and_changes_nothing() {
    let world = world();
    let (shop, side) = (home(&world).join("work/shop"), world.path("side"));
    let origin = world.path("origin");
    repository(&origin);
    git(
        &world.path(""),
        &["clone", "--quiet", "origin", "private/Projects/work/shop"],
    );
    let add = |args: &[&str]| git(&shop, &[&["worktree", "add", "--quiet"], args].concat());
    add(&["-b", "side", side.to_str().unwrap()]);
    let gone = world.path("gone");
    add(&["--detach", gone.to_str().unwrap()]);
    git(&shop, &["worktree", "lock", gone.to_str().unwrap()]);
    fs::remove_dir_all(&gone).unwrap();
    fs::write(side.join("new"), "").unwrap();
    fs::write(shop.join("a"), "ours\n").unwrap();
    commit(&shop);
    git(
        &world.path(""),
        &["clone", "--quiet", "origin", "private/Projects/notes"],
    );
    repository(&home(&world).join("alone"));

    let (text, out) = world.both(&["projects"]);
    assert!(text.contains("Nobody looked for projects yet"), "{text}");
    let none = printed(&out);
    assert!(none.projects.is_none() && !world.root().exists());

    let before = [snapshot(&home(&world)), snapshot(&side), snapshot(&origin)];
    let seen = look(&world);
    assert_eq!(
        [snapshot(&home(&world)), snapshot(&side), snapshot(&origin)],
        before
    );
    assert_eq!(state(&seen), SourceState::Complete, "{seen:?}");
    assert_eq!(
        names(&seen),
        [("alone", true), ("notes", true), ("shop", true)]
    );
    let alone = &project(&seen, "alone").checkouts[0];
    assert_eq!(alone.attention, [Attention::NoRemote]);

    let project = project(&seen, "shop");
    assert_eq!(project.checkouts.len(), 3);
    assert_eq!(project.remote, None);
    let main = checkout(project, &shop);
    let main_state = main.state.as_ref().unwrap();
    let upstream = main_state.upstream.as_ref().unwrap();
    assert!(main.is_main && project.checkouts[0] == *main);
    assert_eq!(
        (upstream.name.as_str(), upstream.ahead, upstream.behind),
        ("origin/main", Some(1), Some(0))
    );
    assert_eq!(main.attention, [Attention::Unpushed]);
    assert_eq!(main.last_commit_ms, Some(1_700_000_000_000));
    assert_eq!(
        main.head.as_deref(),
        Some(&*git(&shop, &["rev-parse", "HEAD"]))
    );
    let linked = checkout(project, &side);
    assert_eq!(linked.branch.as_deref(), Some("side"));
    assert_eq!(linked.state.as_ref().unwrap().untracked, 1);
    assert_eq!(
        linked.attention,
        [Attention::Uncommitted, Attention::NoUpstream]
    );
    let missing = checkout(project, &gone);
    assert!(missing.is_missing && missing.is_locked && missing.is_detached);
    assert_eq!(missing.attention, [Attention::FolderMissing]);

    // The same is stored, privately, and shown without looking again.
    fs::rename(&shop, world.path("moved")).unwrap();
    let (text, out) = world.both(&["projects"]);
    let stored = printed(&out);
    assert_eq!(stored.projects, seen.projects);
    assert!(stored.now_ms >= seen.now_ms);
    let file = world.root().join(RESULT);
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        text.contains("3 projects in ") && text.contains(" s ago"),
        "{text}"
    );
    let at = |name: &str| text.find(name).unwrap_or_else(|| panic!("{name}: {text}"));
    assert!(
        at("shop") < at("Nothing to do") && at("Nothing to do") < at("notes"),
        "{text}"
    );
}

/// Makes the index say that nobody chose between two versions of these files.
fn conflict(folder: &Path, names: &[&[u8]]) {
    let blob = git(folder, &["rev-parse", "HEAD:a"]);
    let mut lines = Vec::new();
    for name in names {
        for stage in [2, 3] {
            lines.extend(format!("100644 {blob} {stage}\t").bytes());
            lines.extend([name, &b"\0"[..]].concat());
        }
    }
    let mut child = Command::new(real_git())
        .arg("-C")
        .arg(folder)
        .args(["update-index", "-z", "--index-info"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&lines).unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn files_with_a_conflict_have_a_name_in_every_checkout() {
    let world = world();
    let (shop, side) = (home(&world).join("shop"), world.path("side"));
    repository(&shop);
    git(&shop, &["branch", "other"]);
    let add = ["worktree", "add", "--quiet", "-b", "side"];
    git(&shop, &[&add[..], &[side.to_str().unwrap()]].concat());
    let files = |seen: &Projects, path: &Path| {
        let checkout = checkout(project(seen, "shop"), path);
        let state = checkout.state.as_ref().unwrap();
        (state.conflicted, state.conflicted_files.clone())
    };
    let out = world.fleet(&[&REFRESH[..], &["--json"]].concat());
    assert_eq!(files(&printed(&out), &shop), (0, None));
    // So an older Fleet can still read what is stored if there is no conflict.
    let stored = String::from_utf8(world.store().read(RESULT).unwrap().unwrap()).unwrap();
    assert!(!stored.contains("conflicted_files"), "{stored}");

    // One that Git made itself, with a name that is as odd as a name can be.
    let odd = "b c\n\u{1b}[2J\u{e9}";
    for (path, text) in [(&shop, "ours\n"), (&side, "theirs\n")] {
        fs::create_dir(path.join("in")).unwrap();
        fs::write(path.join("in").join(odd), text).unwrap();
        commit(path);
    }
    assert!(!ask(&shop, &["merge", "side"]).status.success());
    let many: Vec<_> = (0..32).map(|n| format!("many/{n:02}")).collect();
    conflict(
        &side,
        &many.iter().map(|n| n.as_bytes()).collect::<Vec<_>>(),
    );
    let seen = look(&world);
    assert_eq!(state(&seen), SourceState::Complete, "{seen:?}");
    assert_eq!(files(&seen, &shop), (1, Some(vec![format!("in/{odd}")])));
    assert_eq!(files(&seen, &side), (32, Some(many[..20].to_vec())));

    // Nobody can be shown the second name. That there is a conflict stays.
    git(&shop, &["merge", "--abort"]);
    conflict(&shop, &[b"plain", b"odd\xff"]);
    let seen = look(&world);
    assert_eq!(state(&seen), SourceState::Partial);
    assert_eq!(files(&seen, &shop), (2, Some(vec!["plain".into()])));
    let checkout = checkout(project(&seen, "shop"), &shop);
    assert_eq!(checkout.attention[0], Attention::Conflicted);
    assert_eq!(checkout.problems[0].code, ErrorCode::InvalidValue);
}

/// What Fleet 0.3.0 stored, or says on another computer, has a number and no names.
#[test]
fn names_that_an_older_fleet_did_not_tell_are_not_known() {
    let mut old: serde_json::Value =
        serde_json::from_slice(include_bytes!("client/projects.json")).unwrap();
    let data = old["data"].as_object_mut().unwrap();
    data.remove("preferences");
    data.remove("preferences_error");
    data.remove("needs_attention").unwrap();
    let checkout = &mut data["projects"]["data"]["projects"][0]["checkouts"][0];
    let state = checkout["state"].as_object_mut().unwrap();
    state.remove("conflicted_files").unwrap();
    let listing = data["projects"]["data"].as_object_mut().unwrap();
    listing.remove("changes_since_scan").unwrap();
    let gone = &mut listing["projects"][0]["checkouts"][1];
    gone.as_object_mut().unwrap().remove("since_scan").unwrap();
    old["version"]["minor"] = 0.into();
    let world = world();
    let bytes = old.to_string().into_bytes();
    world.store().replace(RESULT, &bytes).unwrap();
    let out = world.fleet(&["projects", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let seen = printed(&out);
    let state = project(&seen, "shop").checkouts[0].state.as_ref().unwrap();
    assert_eq!((state.conflicted, &state.conflicted_files), (3, &None));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(!text.contains("conflicted_files"), "{text}");
    // But what needs attention is worked out here, in the words for people too.
    let shown: Shown = decode(text.as_bytes()).unwrap();
    let all: Vec<_> = shown.needs_attention.unwrap().into_values().collect();
    assert_eq!(all, [Some(true)]);
    let text = stdout(&world.fleet(&["projects"]));
    assert!(text.contains("Needs attention"), "{text}");

    let reply = serde_json::json!({
        "schema": "fleet.reply",
        "version": {"major": 1, "minor": 5},
        "data": {"seen": {"projects": old["data"]}},
    });
    let reply: Reply = decode(reply.to_string().as_bytes()).unwrap();
    let old: Projects = decode(&bytes).unwrap();
    assert_eq!(reply, Reply::Seen(Box::new(Seen::Projects(old))));
}

#[test]
fn a_missing_upstream_stays_unknown() {
    let world = world();
    let (shop, origin) = (home(&world).join("shop"), world.path("origin"));
    repository(&origin);
    git(&origin, &["branch", "old"]);
    git(
        &world.path(""),
        &["clone", "--quiet", "origin", "private/Projects/shop"],
    );
    git(&shop, &["checkout", "--quiet", "old"]);
    git(
        &shop,
        &["branch", "--quiet", "--remotes", "--delete", "origin/old"],
    );
    let read = || {
        let seen = look(&world);
        let checkout = project(&seen, "shop").checkouts[0].clone();
        (checkout.state.unwrap().upstream, checkout.attention)
    };
    let (gone, attention) = read();
    let gone = gone.unwrap();
    assert_eq!(
        (gone.name.as_str(), gone.ahead, gone.behind),
        ("origin/old", None, None)
    );
    assert_eq!(attention, [Attention::UpstreamGone]);
    git(&shop, &["checkout", "--quiet", "-b", "new"]);
    assert_eq!(read(), (None, vec![Attention::NoUpstream]));
}

/// A clone that has all its commits elsewhere, with a worktree that has not.
fn with_side(world: &World) -> (PathBuf, PathBuf) {
    let (shop, side) = (home(world).join("shop"), world.path("side"));
    repository(&world.path("origin"));
    git(
        &world.path(""),
        &["clone", "--quiet", "origin", "private/Projects/shop"],
    );
    let add = ["worktree", "add", "--quiet", "-b", "side"];
    git(&shop, &[&add[..], &[side.to_str().unwrap()]].concat());
    (shop, side)
}

#[test]
fn a_worktree_that_fleet_removed_needs_no_attention() {
    let world = world();
    let (shop, side) = with_side(&world);
    let before = look(&world);
    let shown = || {
        let (text, out) = world.both(&["projects"]);
        (text, decode::<Shown>(&out.stdout).unwrap())
    };
    let needs = |shown: &Shown| {
        let all = shown.needs_attention.clone().unwrap();
        all.into_values().collect::<Vec<_>>()
    };
    assert_eq!(needs(&shown().1), [Some(true)]);

    let store = world.store();
    let bytes = store.read(RESULT).unwrap();
    did(&store, did::remove(&side), StepState::Started, clock());
    assert_eq!(needs(&shown().1), [Some(true)]);
    fs::remove_dir_all(&side).unwrap();
    did(&store, did::remove(&side), StepState::Done, clock());
    let (text, now) = shown();
    assert_eq!(needs(&now), [Some(false)]);
    assert!(text.contains("1 gone since then"), "{text}");
    assert!(!text.contains("no upstream"), "{text}");
    assert_eq!(store.read(RESULT).unwrap(), bytes);

    let source = now.projects.unwrap();
    let was = before.projects.as_ref().unwrap();
    assert_eq!(source.read_at_ms(), was.read_at_ms());
    let sum = source.data().unwrap().changes_since_scan.clone().unwrap();
    assert_eq!((sum.is_changed, sum.error), (true, None));
    let all = &source.data().unwrap().projects[0];
    let marked = checkout(all, &side);
    assert_eq!(marked.since_scan.as_ref().unwrap().state, SinceState::Gone);
    // It is still told how it was.
    assert_eq!(marked.attention, [Attention::NoUpstream]);
    assert_eq!(checkout(all, &shop).since_scan, None);
}

/// It stays in the list with what was known of it, so what Fleet did to it stays too.
#[test]
fn a_look_that_could_not_see_a_removed_worktree_does_not_bring_it_back() {
    let world = world();
    let (shop, side) = with_side(&world);
    look(&world);
    did(&world.store(), did::remove(&side), StepState::Done, clock());
    fs::remove_dir_all(&side).unwrap();
    // Git cannot say of which worktree this is.
    fs::write(shop.join(".git/worktrees/side/gitdir"), "").unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let seen = look(&world);
    let found = checkout(project(&seen, "shop"), &side);
    assert!(!found.is_seen);
    assert_eq!(
        found.since_scan.as_ref().unwrap().state,
        SinceState::Unknown
    );
    assert_eq!(checkout(project(&seen, "shop"), &shop).since_scan, None);

    // Nor one of a project that was not seen as a whole.
    chmod(&home(&world), 0);
    let seen = look(&world);
    chmod(&home(&world), 0o755);
    let shop = project(&seen, "shop");
    assert!(!shop.is_seen);
    assert!(checkout(shop, &side).since_scan.is_some());
}

#[test]
fn a_look_that_is_not_complete_removes_no_project() {
    let world = world();
    let (one, two) = (home(&world).join("a/one"), home(&world).join("b/two"));
    repository(&one);
    repository(&two);
    assert_eq!(names(&look(&world)), [("one", true), ("two", true)]);

    // Both are gone, but only one of the places can be read.
    fs::remove_dir_all(&one).unwrap();
    fs::remove_dir_all(&two).unwrap();
    chmod(&home(&world).join("a"), 0);
    let half = look(&world);
    assert_eq!(
        (names(&half), state(&half)),
        (vec![("one", false)], SourceState::Partial)
    );
    let (text, _) = world.both(&["projects"]);
    assert!(
        text.contains("not seen now") && text.contains("cannot be read"),
        "{text}"
    );
    chmod(&home(&world).join("a"), 0o755);
    let whole = look(&world);
    assert_eq!(
        (names(&whole), state(&whole)),
        (vec![], SourceState::Complete)
    );
}

#[test]
fn a_disk_that_is_away_is_not_an_empty_list() {
    let world = world();
    let (disk, away) = (world.path("disk"), world.path("away"));
    fs::remove_dir(home(&world)).unwrap();
    symlink(&disk, home(&world)).unwrap();
    let failed = || {
        let (text, out) = world.both(&REFRESH);
        assert_eq!(out.status.code(), Some(1), "{text}");
        let seen = printed(&out);
        assert_eq!(state(&seen), SourceState::Failed);
    };
    failed();
    repository(&disk.join("shop"));
    let seen = look(&world);
    assert_eq!(
        (names(&seen), state(&seen)),
        (vec![("shop", true)], SourceState::Complete)
    );
    assert_eq!(
        project(&seen, "shop").git_dir,
        disk.join("shop/.git").to_str().unwrap()
    );

    fs::rename(&disk, &away).unwrap();
    let without = look(&world);
    assert_eq!(
        (names(&without), state(&without)),
        (vec![("shop", false)], SourceState::Partial)
    );
    let last_seen = |seen: &Projects| project(seen, "shop").last_seen_ms;
    assert_eq!(last_seen(&without), last_seen(&seen));
    fs::rename(&away, &disk).unwrap();
    assert_eq!(names(&look(&world)), [("shop", true)]);
}

#[test]
fn a_disk_that_goes_away_during_the_look_removes_no_project() {
    let world = world();
    let (disk, away) = (world.path("disk"), world.path("away"));
    fs::remove_dir(home(&world)).unwrap();
    symlink(&disk, home(&world)).unwrap();
    repository(&disk.join("a/shop"));
    look(&world);
    let (root, folder) = here(&world);
    let here = Here {
        root: &root,
        home: Some(&folder),
        clock,
        places: None,
    };
    // Something else is in its place at once, like the folder that it was mounted on.
    let mut has_gone = false;
    let seen = refresh(&here, &[], Duration::from_secs(10), &mut |_| {
        if !has_gone {
            fs::rename(&disk, &away).unwrap();
        }
        has_gone = true;
        Ok(())
    });
    let seen = seen.unwrap();
    assert_eq!(
        (names(&seen), state(&seen)),
        (vec![("shop", false)], SourceState::Partial)
    );
}

#[test]
fn a_folder_where_a_disk_was_does_not_have_to_be_empty() {
    let world = world();
    repository(&home(&world).join("shop"));
    let mut seen = look(&world);
    let source = seen.projects.as_ref().unwrap();
    let mut listing = source.data().unwrap().clone();
    assert_eq!(listing.roots[0].is_other_disk, Some(false));
    listing.roots[0].is_other_disk = Some(true);
    seen.projects = Some(Source::new(
        source.read_at_ms(),
        listing,
        Problems::default(),
    ));
    let bytes = encode(&seen).unwrap();
    world.store().replace(RESULT, &bytes).unwrap();
    fs::rename(home(&world).join("shop"), world.path("shop")).unwrap();
    fs::write(home(&world).join(".DS_Store"), "").unwrap();
    let without = look(&world);
    assert_eq!(
        (names(&without), state(&without)),
        (vec![("shop", false)], SourceState::Partial)
    );
    // With a project in it, it is what people use now.
    repository(&home(&world).join("notes"));
    let now = look(&world);
    assert_eq!(
        (names(&now), state(&now)),
        (vec![("notes", true)], SourceState::Complete)
    );
}

#[test]
fn a_checkout_on_a_disk_that_is_away_is_not_missing() {
    let world = world();
    let (shop, disk) = (home(&world).join("shop"), world.path("disk"));
    let side = disk.join("work/side");
    repository(&shop);
    git(&shop, &["worktree", "add", side.to_str().unwrap()]);
    fs::write(side.join("new"), "").unwrap();
    let before = look(&world);
    let before = checkout(project(&before, "shop"), &side).clone();
    fs::rename(&disk, world.path("away")).unwrap();
    for _ in 0..2 {
        let seen = look(&world);
        assert_eq!(state(&seen), SourceState::Partial);
        let away = checkout(project(&seen, "shop"), &side);
        assert!(!away.is_missing && !away.is_seen);
        assert_eq!(away.state, before.state);
        assert_eq!(
            away.attention,
            [
                Attention::Uncommitted,
                Attention::NoRemote,
                Attention::Unreadable
            ]
        );
    }
    fs::rename(world.path("away"), &disk).unwrap();
    let seen = look(&world);
    assert_eq!(*checkout(project(&seen, "shop"), &side), before);
}

#[test]
fn a_checkout_that_was_moved_without_git_does_not_disappear() {
    let world = world();
    let (shop, side) = (home(&world).join("shop"), home(&world).join("side"));
    repository(&shop);
    git(&shop, &["worktree", "add", side.to_str().unwrap()]);
    let moved = home(&world).join("moved");
    fs::rename(&side, &moved).unwrap();
    let seen = look(&world);
    let shop = project(&seen, "shop");
    assert_eq!(shop.checkouts.len(), 3);
    assert!(checkout(shop, &side).is_missing);
    let new = checkout(shop, &moved);
    assert_eq!(new.attention, [Attention::Unreadable]);
    assert!(new.problems[0].to_string().contains("worktree repair"));

    // Also not if its new folder cannot be read the next time.
    chmod(&moved, 0);
    let seen = look(&world);
    chmod(&moved, 0o755);
    assert_eq!(state(&seen), SourceState::Partial);
    let shop = project(&seen, "shop");
    assert_eq!(shop.checkouts.len(), 3);
    assert!(!checkout(shop, &moved).is_seen);

    git(&moved, &["worktree", "repair"]);
    let seen = look(&world);
    let shop = project(&seen, "shop");
    assert_eq!(
        (shop.checkouts.len(), state(&seen)),
        (2, SourceState::Complete)
    );
}

#[test]
fn links_and_filled_folders_are_not_followed_and_nested_ones_are_found() {
    let world = world();
    let home = home(&world);
    for path in [
        "outer",
        "outer/inner",
        "outer/deep/hidden-in-a-repository",
        "a/node_modules/package",
        "a/node_modules",
        ".settings",
        ".cache/x/y",
        "1/2/3/4/just",
        "1/2/3/4/5/too-deep",
    ] {
        repository(&home.join(path));
    }
    repository(&world.path("elsewhere"));
    symlink(world.path("elsewhere"), home.join("link")).unwrap();
    git(&home, &["clone", "--quiet", "--bare", "outer", "store.git"]);
    let seen = look(&world);
    let found: Vec<_> = names(&seen).into_iter().map(|(name, _)| name).collect();
    assert_eq!(
        found,
        [
            ".settings",
            "inner",
            "just",
            "node_modules",
            "outer",
            "store"
        ]
    );
    assert_eq!(state(&seen), SourceState::Complete);
    assert_eq!(project(&seen, "store").checkouts, []);
}

#[test]
fn a_repository_inside_a_folder_without_permission_does_not_disappear() {
    let world = world();
    let paths = ["outer/inner", "a/node_modules", ".settings"].map(|path| home(&world).join(path));
    repository(&home(&world).join("outer"));
    paths.iter().for_each(|path| repository(path));
    let before = look(&world);
    assert_eq!(state(&before), SourceState::Complete);

    paths.iter().for_each(|path| chmod(path, 0));
    let half = look(&world);
    assert_eq!(state(&half), SourceState::Partial);
    let expected = [
        (".settings", false),
        ("inner", false),
        ("node_modules", false),
        ("outer", true),
    ];
    assert_eq!(names(&half), expected);
    paths.iter().for_each(|path| chmod(path, 0o755));
    assert_eq!(listing(&look(&world)).projects.len(), 4);
}

#[test]
fn a_checkout_that_git_leaves_out_does_not_disappear() {
    let world = world();
    let shop = home(&world).join("shop");
    repository(&shop);
    // One that Fleet also finds itself, and two that only Git knows.
    let sides = [
        home(&world).join("one"),
        world.path("two"),
        world.path("three"),
    ];
    for side in &sides {
        git(&shop, &["worktree", "add", side.to_str().unwrap()]);
        fs::write(side.join("new"), "").unwrap();
    }
    let whole = look(&world);
    assert_eq!(state(&whole), SourceState::Complete);
    let whole = project(&whole, "shop").clone();
    let is_kept = |seen: &Projects, side: &Path| {
        let now = checkout(project(seen, "shop"), side);
        assert_eq!(now.state, checkout(&whole, side).state);
        assert!(!now.is_missing && now.attention.contains(&Attention::Uncommitted));
        !now.is_seen && now.attention.contains(&Attention::Unreadable)
    };

    // What a computer that stops at the wrong moment can leave.
    let own = shop.join(".git/worktrees");
    fs::write(own.join("one/gitdir"), "").unwrap();
    fs::write(own.join("two/gitdir"), "").unwrap();
    for _ in 0..2 {
        let seen = look(&world);
        assert_eq!(state(&seen), SourceState::Partial);
        assert_eq!(project(&seen, "shop").checkouts.len(), 4);
        assert_eq!(
            sides.each_ref().map(|side| is_kept(&seen, side)),
            [true, true, false]
        );
        let why = project(&seen, "shop").problems[0].to_string();
        assert!(why.contains("left out 2 checkouts"), "{why}");
    }
    chmod(&own, 0);
    let seen = look(&world);
    chmod(&own, 0o755);
    assert_eq!(state(&seen), SourceState::Partial);
    assert_eq!(sides.each_ref().map(|side| is_kept(&seen, side)), [true; 3]);

    for side in &sides[..2] {
        git(side, &["worktree", "repair"]);
    }
    let seen = look(&world);
    assert_eq!(state(&seen), SourceState::Complete);
    assert_eq!(project(&seen, "shop").checkouts, whole.checkouts);
    // One that was removed is really gone, and a file there is no checkout.
    fs::write(own.join("stray"), "").unwrap();
    let path = sides[1].to_str().unwrap();
    git(&shop, &["worktree", "remove", "--force", path]);
    let seen = look(&world);
    assert_eq!(state(&seen), SourceState::Complete);
    assert_eq!(project(&seen, "shop").checkouts.len(), 3);
}

#[test]
fn the_folder_around_a_bare_repository_is_not_a_checkout_that_was_moved() {
    let world = world();
    let home = home(&world);
    repository(&world.path("origin"));
    for (shop, inside) in [("shop", ".bare"), ("store", ".git")] {
        let (shop, inside) = (home.join(shop), home.join(shop).join(inside));
        fs::create_dir(&shop).unwrap();
        let to = inside.to_str().unwrap();
        git(
            &world.path(""),
            &["clone", "--quiet", "--bare", "origin", to],
        );
        if !shop.join(".git").exists() {
            fs::write(shop.join(".git"), "gitdir: ./.bare\n").unwrap();
        }
        let side = shop.join("side");
        git(
            &shop,
            &["worktree", "add", "--quiet", side.to_str().unwrap()],
        );
    }
    let seen = look(&world);
    assert_eq!(state(&seen), SourceState::Complete, "{seen:?}");
    assert_eq!(names(&seen), [("shop", true), ("store", true)]);
    for name in ["shop", "store"] {
        let paths: Vec<_> = project(&seen, name)
            .checkouts
            .iter()
            .map(|c| &c.path)
            .collect();
        assert_eq!(paths, [home.join(name).join("side").to_str().unwrap()]);
    }
    // One that was moved is still told.
    fs::rename(home.join("shop/side"), home.join("moved")).unwrap();
    let seen = look(&world);
    let moved = checkout(project(&seen, "shop"), &home.join("moved"));
    assert!(moved.problems[0].to_string().contains("moved or copied"));
}

#[test]
fn a_repository_that_cannot_be_used_is_a_problem_of_its_own() {
    let world = world();
    repository(&home(&world).join("good"));
    repository(&home(&world).join("broken"));
    let broken = home(&world).join("broken");
    let before = look(&world);
    fs::write(broken.join(".git/config"), "[core\n").unwrap();
    fs::create_dir(home(&world).join("lost")).unwrap();
    fs::write(home(&world).join("lost/.git"), "gitdir: /nowhere/x\n").unwrap();
    let seen = look(&world);
    assert_eq!(names(&seen), [("broken", false), ("good", true)]);
    assert_eq!(state(&seen), SourceState::Partial);
    assert_eq!(
        project(&seen, "broken").checkouts,
        project(&before, "broken").checkouts
    );
    assert_eq!(project(&seen, "broken").problems.len(), 1);
    assert_eq!(project(&seen, "good").problems, []);
    let problems = seen.projects.as_ref().unwrap().problems();
    assert!(
        problems
            .iter()
            .any(|p| p.error.to_string().contains("lost"))
    );
}

fn here(world: &World) -> (PathBuf, PathBuf) {
    (world.root(), world.path("private"))
}

#[test]
fn one_slow_project_gives_problems_only_for_itself() {
    let world = world();
    let slow = home(&world).join("a-slow");
    repository(&slow);
    for number in 0..12 {
        let path = world.path(&format!("linked-{number}"));
        git(
            &slow,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                path.to_str().unwrap(),
            ],
        );
    }
    make_slow(&slow);
    for name in ["b", "c", "d", "e", "f"] {
        repository(&home(&world).join(name));
    }
    let (root, folder) = here(&world);
    let here = Here {
        root: &root,
        home: Some(&folder),
        clock,
        places: None,
    };
    let limit = Duration::from_secs(2);
    let start = Instant::now();
    let mut told = 0;
    let seen = refresh(&here, &[], limit, &mut |_| {
        told += 1;
        Ok(())
    });
    let seen = seen.unwrap();
    // Thirteen that each wait to the end, four at a time, would take eight seconds.
    assert!(
        start.elapsed() < Duration::from_secs(7),
        "{:?}",
        start.elapsed()
    );
    assert!(told > 10);
    assert_eq!(state(&seen), SourceState::Partial);
    let slow = project(&seen, "a-slow");
    assert_eq!(slow.checkouts.len(), 13);
    for checkout in &slow.checkouts {
        assert_eq!(checkout.problems[0].code, ErrorCode::TimedOut);
        assert_eq!(checkout.attention, [Attention::Unreadable]);
        assert_eq!(checkout.state, None);
    }
    for name in ["b", "c", "d", "e", "f"] {
        let checkout = &project(&seen, name).checkouts[0];
        assert_eq!(
            (checkout.problems.len(), checkout.state.is_some()),
            (0, true)
        );
    }

    // Nobody waits any more, so it stops and leaves what was stored.
    let before = snapshot(&root.join("projects"));
    let start = Instant::now();
    let gone = Error::new(ErrorCode::NotReachable, "gone");
    let result = refresh(
        &here,
        &[],
        Duration::from_secs(60),
        &mut |progress| match start.elapsed() > Duration::from_secs(1) && progress.at.is_none() {
            true => Err(gone.clone()),
            false => Ok(()),
        },
    );
    assert_eq!(result.unwrap_err(), gone);
    assert!(start.elapsed() < Duration::from_secs(20));
    assert_eq!(snapshot(&root.join("projects")), before);
}

/// B8. The limit is for the program that users get; `cargo bench --bench limits`
/// measures that one. This one is several times slower.
#[test]
fn a_large_result_is_shown_while_a_slow_project_is_read() {
    let world = world();
    repository(&home(&world).join("shop"));
    let seen = large(&look(&world));
    let bytes = encode(&seen).unwrap();
    assert!(bytes.len() > 600 * 1024, "{}", bytes.len());
    world.store().replace(RESULT, &bytes).unwrap();
    make_slow(&home(&world).join("shop"));
    let mut busy = world
        .command(&REFRESH)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(150));
    for _ in 0..3 {
        let out = world.fleet(&["projects", "--json"]);
        let stored = printed(&out);
        assert_eq!(stored.projects, seen.projects);
    }
    // All were there before the look was over. A limit in seconds would say more about
    // how busy this computer is.
    assert!(
        busy.try_wait().unwrap().is_none(),
        "it was not busy any more"
    );
    assert!(let_go(&home(&world).join("shop"), &mut busy).success());
    world.store().replace(RESULT, &bytes).unwrap();
    let (text, _) = world.both(&["projects"]);
    assert!(text.contains(" 5001  "), "{text}");
}

#[test]
fn a_damaged_result_is_an_error_until_the_next_look() {
    let world = world();
    repository(&home(&world).join("shop"));
    look(&world);
    world.store().replace(RESULT, b"{\"schema\":").unwrap();
    let (text, _) = world.both(&["projects"]);
    assert!(text.contains("fleet projects --refresh"), "{text}");
    assert_eq!(world.error(&["projects"]).0, ErrorCode::InvalidMessage);
    let seen = look(&world);
    assert_eq!(
        (names(&seen), state(&seen)),
        (vec![("shop", true)], SourceState::Partial)
    );
    assert_eq!(state(&look(&world)), SourceState::Complete);

    // One of a newer Fleet stays.
    let newer = br#"{"data":{},"schema":"fleet.projects","version":{"major":2,"minor":0}}"#;
    world.store().replace(RESULT, newer).unwrap();
    assert_eq!(world.error(&REFRESH).0, ErrorCode::UnsupportedVersion);
    assert_eq!(world.store().read(RESULT).unwrap().unwrap(), newer);
}

#[test]
fn looking_at_the_same_time_leaves_one_whole_result() {
    let world = world();
    for name in ["a", "b", "c"] {
        repository(&home(&world).join(name));
    }
    let all: Vec<_> = (0..6)
        .map(|_| {
            world
                .command(&REFRESH)
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    for mut one in all {
        assert!(one.wait().unwrap().success());
    }
    let out = world.fleet(&["projects", "--json"]);
    let seen = printed(&out);
    assert_eq!(names(&seen), [("a", true), ("b", true), ("c", true)]);
    assert_eq!(state(&seen), SourceState::Complete);
}

#[test]
fn the_configuration_says_where_to_look() {
    let world = World::new();
    repository(&world.path("one/shop"));
    repository(&world.path("two/notes"));
    let configure = |folders: &[&str]| {
        let folders = folders.iter().map(|folder| world.path(folder));
        let folders: Vec<_> = folders
            .map(|f| format!("{:?}", f.to_str().unwrap()))
            .collect();
        let line = format!("transport = \"local\"\nprojects = [{}]", folders.join(", "));
        world.configure(&[("transport = \"local\"", &line)]);
    };
    configure(&["one", "two"]);
    let with = |args: &[&str]| {
        let out = world.fleet(&[&REFRESH[..], args, &["--json"]].concat());
        printed(&out)
    };
    let both = [("notes", true), ("shop", true)];
    assert_eq!(names(&with(&[])), both);
    assert_eq!(names(&with(&["--target", "desk"])), both);
    // It is not asked for any more.
    configure(&["one"]);
    assert_eq!(names(&with(&[])), [("shop", true)]);

    configure(&["one/../two"]);
    let (text, out) = world.both(&REFRESH);
    assert_eq!(out.status.code(), Some(3));
    assert!(text.contains("projects: "), "{text}");
}

#[test]
fn a_paired_computer_looks_in_its_own_folders_and_stores_it_there() {
    let two = Two::new();
    two.pair();
    let projects = two.laptop.path("private/Projects");
    repository(&projects.join("shop"));
    let args = ["projects", "--target", "laptop", "--json"];
    let before = two.desk.state();
    let read = |args: &[&str]| {
        let out = two.fleet(&two.desk, args);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        printed(&out)
    };
    assert_eq!(read(&args).projects, None);
    let seen = read(&[&args[..], &["--refresh"]].concat());
    assert_eq!(names(&seen), [("shop", true)]);
    assert_eq!(read(&args).projects, seen.projects);
    assert_eq!(two.desk.state(), before);
    let there = two.laptop.fleet(&["projects", "--json"]);
    assert_eq!(printed(&there).projects, seen.projects);
}

fn tasks(projects: &Projects) -> &Tasks {
    projects.tasks.as_ref().unwrap().data().unwrap()
}

#[test]
fn the_tasks_of_a_checkout_are_counted_without_touching_the_app() {
    let world = world();
    let (shop, side) = (home(&world).join("shop"), world.path("side"));
    repository(&shop);
    git(
        &shop,
        &["worktree", "add", "--quiet", side.to_str().unwrap()],
    );
    let absent = look(&world).tasks.unwrap();
    assert_eq!(absent.state(), SourceState::Absent);
    // Its folder is there, so somebody uses it.
    fs::create_dir(world.path("private/.t3")).unwrap();
    let out = world.fleet(&[&REFRESH[..], &["--json"]].concat());
    let unknown = decode::<Shown>(&out.stdout).unwrap().tasks.unwrap();
    assert_eq!(unknown.state(), SourceState::Failed);

    let mut app = App::new(&world);
    let root = shop.to_str().unwrap();
    app.does(&format!(
        "insert into projection_projects values ('p', '{root}');"
    ));
    // One in the folder of the project, two in the linked checkout of which one was
    // started by the other, one that is archived and one in no checkout.
    app.task("a", None, "null", "null");
    app.task("bb", Some(&side), "null", "null");
    app.task("ccc", Some(&side), "\"subagent\"", "null");
    app.task("dddd", Some(&side), "null", "'2026-01-01T00:00:00Z'");
    app.task("eeeee", Some(Path::new("/nowhere")), "\"fork\"", "null");
    app.does(
        "insert into orchestration_v2_projection_runs values ('a', 'completed'),
         ('bb', 'failed'), ('ccc', 'completed'), ('ccc', 'running'), ('dddd', 'running'),
         ('eeeee', 'queued');
         insert into orchestration_v2_projection_runtime_requests values ('a', 'resolved'),
         ('ccc', 'pending');",
    );
    // Also while it writes.
    app.does("begin immediate; delete from orchestration_v2_projection_runs;");
    let before = app.files();
    let seen = look(&world);
    assert_eq!(app.files(), before);
    app.does("rollback;");
    let counted = |path: &Path| {
        let id = CheckoutId::of(path.to_str().unwrap());
        let mut all = tasks(&seen).checkouts.iter();
        let found = all.find(|tasks| tasks.checkout == id).unwrap();
        let last = found.last_active_ms - 1_767_225_600_000;
        (found.tasks, found.running, found.waiting, last)
    };
    assert_eq!(counted(&shop), (1, 0, 0, 1000));
    // The one that somebody archived while it was at work still is.
    assert_eq!(counted(&side), (1, 2, 1, 4000));
    let elsewhere = tasks(&seen).elsewhere;
    assert_eq!((elsewhere.tasks, elsewhere.running), (1, 1));
    assert_eq!(tasks(&seen).checkouts.len(), 2);
    let (text, out) = world.both(&["projects"]);
    assert!(
        text.contains(" 2      2  1 waiting for you, 2 at"),
        "{text}"
    );
    assert!(
        !String::from_utf8(out.stdout)
            .unwrap()
            .contains("private title")
    );

    // The app has ended, and Fleet leaves no file next to its database.
    app.does("pragma wal_checkpoint(truncate);");
    let folder = app.folder.clone();
    app.quit();
    for name in ["statev2.sqlite-wal", "statev2.sqlite-shm"] {
        let _ = fs::remove_file(folder.join(name));
    }
    assert_eq!(look(&world).tasks.unwrap().data(), Some(tasks(&seen)));
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
}

#[test]
fn with_too_many_folders_those_at_work_come_first() {
    let world = world();
    let shop = home(&world).join("shop");
    repository(&shop);
    let mut app = App::new(&world);
    app.task("a", Some(&shop), "null", "null");
    app.does(
        "insert into orchestration_v2_projection_runs values ('a', 'running');
         insert into orchestration_v2_projection_threads
         with recursive n(i) as (select 1 union all select i + 1 from n where i < 5001)
         select 'n' || i, 'p', '', '2026-02-01T00:00:00Z', null, null,
             json_object('worktreePath', '/nowhere/' || i, 'lineage', json_object()) from n;",
    );
    let seen = look(&world);
    let source = seen.tasks.as_ref().unwrap();
    assert_eq!(source.state(), SourceState::Partial);
    assert_eq!(tasks(&seen).checkouts[0].running, 1);
    assert_eq!(tasks(&seen).elsewhere.tasks, 4999);
}

#[test]
fn a_database_of_another_form_is_a_failure_and_the_projects_are_still_there() {
    let world = world();
    repository(&home(&world).join("shop"));
    let mut app = App::new(&world);
    let has_failed = |code: ErrorCode| {
        let (_, out) = world.both(&REFRESH);
        assert_eq!(out.status.code(), Some(1));
        let seen = printed(&out);
        assert_eq!(
            (names(&seen), state(&seen)),
            (vec![("shop", true)], SourceState::Complete)
        );
        let tasks = seen.tasks.unwrap();
        assert_eq!(tasks.state(), SourceState::Failed);
        assert_eq!(tasks.problems()[0].error.code, code);
        let (text, _) = world.both(&["projects"]);
        assert!(text.contains("Tasks") && text.contains("T3 Code"), "{text}");
    };
    app.does("insert into orchestration_v2_projection_runs values ('a', 'dreaming');");
    has_failed(ErrorCode::UnsupportedVersion);
    app.does("delete from orchestration_v2_projection_runs;");
    assert_eq!(look(&world).tasks.unwrap().state(), SourceState::Complete);
    app.does(
        "insert into orchestration_v2_projection_threads (thread_id, payload_json)
              values ('a', '{}');",
    );
    has_failed(ErrorCode::UnsupportedVersion);
    app.does("drop table orchestration_v2_projection_threads;");
    has_failed(ErrorCode::UnsupportedVersion);
    let folder = app.folder.clone();
    app.quit();
    for file in fs::read_dir(&folder).unwrap() {
        fs::remove_file(file.unwrap().path()).unwrap();
    }
    fs::write(folder.join("state.sqlite"), "").unwrap();
    has_failed(ErrorCode::UnsupportedVersion);
    fs::write(folder.join("statev2.sqlite"), "no database").unwrap();
    has_failed(ErrorCode::UnsupportedVersion);
}

#[test]
fn if_the_command_is_killed_the_other_computer_stops_looking() {
    let two = Two::new();
    two.pair();
    let shop = two.laptop.path("private/Projects/shop");
    repository(&shop);
    make_slow(&shop);
    let asks = || {
        let all = route::run("/bin/ps", &["-axww", "-o", "args="]);
        let all = String::from_utf8_lossy(&all).into_owned();
        all.contains(&format!("{} status", shop.display()))
    };
    let args = ["projects", "--target", "laptop", "--refresh"];
    let mut command = two.desk.command(&args);
    let command = command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut command = command.spawn().unwrap();
    let start = Instant::now();
    while !asks() {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "it never asked Git"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    command.kill().unwrap();
    command.wait().unwrap();
    // Sooner than Git would have been given up.
    let start = Instant::now();
    while asks() {
        assert!(start.elapsed() < Duration::from_secs(7), "Git goes on");
        std::thread::sleep(Duration::from_millis(20));
    }
    two.is_quiet();
    assert!(!two.laptop.root().join(RESULT).exists());
}

/// The fields and values that a client can count on, and no others.
#[test]
fn clients_can_rely_on_this_document() {
    let promised = include_bytes!("client/projects.json");
    let read: Shown = decode(promised).unwrap();
    let [now, promised] = [&encode(&read).unwrap()[..], promised]
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap());
    assert_eq!(now, promised);
}
