//! `fleet attention`: what needs a person, here and on other computers over the real
//! `ssh`. The services of this computer are real, so nothing here counts on them. The
//! rules have their own tests next to the code.

#[allow(dead_code)]
#[path = "support/many.rs"]
mod many;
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
use std::net::TcpListener;
use std::path::Path;
use std::process::Output;

use fleet::attention::*;
use fleet::contract::{decode, encode};
use fleet::error::ErrorCode;
use fleet::measure::clock;
use fleet::model::*;
use fleet::projects::Projects;
use fleet::version::platform;
use many::Many;
use repository::{ask, commit, git, printed, repository};
use route::perform;
use world::*;

#[test]
fn other_process() {
    perform();
}

fn read(out: &Output) -> NeedsAttention {
    let seen: NeedsAttention = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    let exit = match seen.verdict {
        Verdict::Clear => 0,
        Verdict::Found => 10,
        Verdict::Unknown => 11,
    };
    assert_eq!(out.status.code(), Some(exit), "{out:?}");
    seen
}

fn why(one: &Attended, source: SourceName) -> Vec<Reason> {
    let all = one.unknown.iter().filter(|it| it.source == source);
    all.map(|it| it.reason).collect()
}

/// The checkouts with conflicts, and those that were not pushed.
fn found(one: &Attended) -> [Vec<&AttendedCheckout>; 2] {
    let mut both = [Vec::new(), Vec::new()];
    for finding in &one.findings {
        match &finding.what {
            What::Conflicted(it) => both[0].extend(&it.checkouts),
            What::Unpushed(it) => both[1].extend(&it.checkouts),
            _ => {}
        }
    }
    both
}

/// In the middle of a merge that went wrong in the file `a`.
fn conflicted(folder: &Path) {
    repository(folder);
    git(folder, &["switch", "--quiet", "--create", "side"]);
    fs::write(folder.join("a"), "side\n").unwrap();
    commit(folder);
    git(folder, &["switch", "--quiet", "main"]);
    fs::write(folder.join("a"), "main\n").unwrap();
    commit(folder);
    assert!(!ask(folder, &["merge", "side"]).status.success());
}

/// One commit further than where it was cloned from.
fn unpushed(origin: &Path, folder: &Path) {
    repository(origin);
    let (from, to) = (origin.to_str().unwrap(), folder.to_str().unwrap());
    git(Path::new("/"), &["clone", "--quiet", from, to]);
    fs::write(folder.join("a"), "more\n").unwrap();
    commit(folder);
}

#[test]
fn it_tells_what_the_last_scan_found_and_never_scans_itself() {
    let world = World::new();
    fs::remove_file(world.path("fleet.toml")).unwrap();
    let args = ["attention", "--json"];
    let projects = world.path("private/Projects");
    conflicted(&projects.join("shop"));
    unpushed(&world.path("origin"), &projects.join("notes"));

    let seen = read(&world.fleet(&args));
    let [one] = &seen.computers[..] else {
        panic!("{seen:?}");
    };
    assert_eq!((&one.target, one.is_here), (&None, true));
    assert!(found(one).iter().all(Vec::is_empty));
    for source in [SourceName::Measurements, SourceName::Projects] {
        assert_eq!(why(one, source), [Reason::Missing]);
    }
    assert!(!world.root().exists(), "it only looks");

    let out = world.fleet(&["projects", "--refresh", "--json"]);
    let scanned: Projects = printed(&out);
    let scanned = scanned.projects.unwrap();
    // Nobody looked at this one yet.
    conflicted(&projects.join("later"));
    let state = world.state();
    let seen = read(&world.fleet(&args));
    let one = &seen.computers[0];
    // `shop` has no remote.
    assert_eq!(why(one, SourceName::Projects), [Reason::NotCompared]);
    let [conflicts, ahead] = found(one);
    let [shop, notes] = [conflicts[0], ahead[0]];
    assert_eq!((conflicts.len(), ahead.len()), (1, 1));
    let known = |it: &AttendedCheckout| {
        let mut all = scanned.data().unwrap().projects.iter();
        let project = all.find(|project| project.id == it.project).unwrap();
        assert_eq!(project.name, it.project_name);
        let checkout = &project.checkouts[0];
        assert_eq!((&checkout.id, &checkout.path), (&it.checkout, &it.path));
    };
    known(shop);
    known(notes);
    assert_eq!(shop.project_name, "shop");
    assert_eq!(shop.conflicted_files, Some(vec!["a".to_owned()]));
    assert_eq!(shop.operation, Some(GitOperation::Merge));
    assert_eq!(notes.upstream.as_ref().unwrap().ahead, Some(1));

    let text = stdout(&world.fleet(&args[..1]));
    let at = |line: &str| text.find(line).unwrap_or_else(|| panic!("{line}: {text}"));
    let first = at("Warning: this computer: 1 checkout of 1 project with conflicts, seen ");
    let second = at("Information: this computer: 1 checkout of 1 project with commits that");
    let last = at("Not known:\n");
    assert!(first < second && second < last, "{text}");
    assert!(text.contains("shop, on main, 1 file in a merge: a\n"));
    assert_eq!(world.state(), state, "it stores nothing");

    let parked = world.fleet(&["projects", "park", "shop"]);
    assert_eq!(parked.status.code(), Some(0), "{parked:?}");
    let seen = read(&world.fleet(&args));
    let [conflicts, ahead] = found(&seen.computers[0]);
    assert_eq!((conflicts.len(), ahead.len()), (0, 1));
    assert_eq!(why(&seen.computers[0], SourceName::Projects), []);
}

/// Values of this moment, with a disk that is almost full.
fn full_disk() -> Vec<u8> {
    let (now, mut known) = (clock(), Observation::NEVER);
    let attempt = Attempt {
        at_ms: now,
        cpu: BasisPoints::try_from(1234),
        memory: Usage::new(4 << 30, 16 << 30),
        disk: Usage::new(399 << 30, 400 << 30),
    };
    known.record(attempt, now);
    encode(&known).unwrap()
}

#[test]
fn trouble_with_one_computer_takes_nothing_away_from_the_others() {
    let mut many = Many::new();
    let nobody = TcpListener::bind("127.0.0.1:0").unwrap();
    many.add_at("refused", nobody.local_addr().unwrap());
    drop(nobody);
    many.add("unpaired", "desk");
    let store = many.two.desk.store();
    store.remove("paired/unpaired.json").unwrap();
    drop(store);
    for name in ["laptop", "unpaired"] {
        many.write(&format!("status/targets/{name}.json"), &full_disk());
    }
    let laptop = &many.two.laptop;
    unpushed(
        &laptop.path("origin"),
        &laptop.path("private/Projects/notes"),
    );
    let scan = laptop.fleet(&["projects", "--refresh"]);
    assert_eq!(scan.status.code(), Some(0), "{scan:?}");

    let ask = |args: &[&str]| {
        let args = [&["attention", "--json"], args].concat();
        read(&many.two.fleet(&many.two.desk, &args))
    };
    let state = many.two.desk.state();
    let all = ask(&["--all"]);
    let names = all.computers.iter().map(|one| one.target.as_ref().unwrap());
    let names: Vec<_> = names.map(TargetId::as_str).collect();
    assert_eq!(names, ["desk", "laptop", "refused", "unpaired"]);
    let here = all.computers.iter().map(|one| one.is_here);
    assert_eq!(here.collect::<Vec<_>>(), [true, false, false, false]);

    let laptop = &all.computers[1];
    assert_eq!(laptop.findings[0].severity, Severity::Critical);
    let is_disk = |finding: &Finding| matches!(finding.what, What::DiskAlmostFull(_));
    assert!(is_disk(&laptop.findings[0]));
    assert_eq!(found(laptop)[1][0].project_name, "notes");
    for source in [SourceName::Services, SourceName::Projects] {
        assert_eq!(why(laptop, source), []);
    }

    let refused = &all.computers[2];
    let What::ComputerNotReachable(trouble) = &refused.findings[0].what else {
        panic!("{refused:?}");
    };
    assert_eq!(refused.findings.len(), 1);
    assert_eq!(trouble.error.code, ErrorCode::NotReachable);
    assert_eq!(trouble.last_measured, None);
    assert_eq!(why(refused, SourceName::Services), [Reason::NotReachable]);

    // What was measured before still says that the disk is full.
    let unpaired = &all.computers[3];
    assert!(is_disk(&unpaired.findings[0]));
    assert!(matches!(
        unpaired.findings[1].what,
        What::ComputerNotPaired(_)
    ));
    assert_eq!(why(unpaired, SourceName::Projects), [Reason::NotAsked]);

    for (name, is_here) in [
        ("laptop", false),
        ("refused", false),
        ("unpaired", false),
        ("desk", true),
    ] {
        let seen = ask(&["--target", name]);
        let [one] = &seen.computers[..] else {
            panic!("{seen:?}");
        };
        assert_eq!(one.target.as_ref().unwrap().as_str(), name);
        assert_eq!(one.is_here, is_here);
        let ahead = found(one)[1].len();
        assert_eq!(ahead, usize::from(name == "laptop"));
        let is_unpaired = |it: &Finding| matches!(it.what, What::ComputerNotPaired(_));
        assert_eq!(one.findings.iter().any(is_unpaired), name == "unpaired");
    }
    assert_eq!(many.two.desk.state(), state, "it stores nothing");
    many.two.is_quiet();
}

/// Before the first plan nothing says which local target this computer is, but a name does.
#[test]
fn one_of_several_local_targets_is_the_one_that_was_asked_for() {
    let world = World::new();
    let config = fs::read_to_string(world.path("fleet.toml")).unwrap();
    let own = platform();
    let other = Platform::ALL.map(Platform::name);
    let other = other.into_iter().find(|name| *name != own).unwrap();
    let local = |name: &str, platform: &str| {
        format!("\n[targets.{name}]\nplatform = \"{platform}\"\ntransport = \"local\"\n")
    };
    let more = local("tablet", own) + &local("abroad", other);
    fs::write(world.path("fleet.toml"), config + &more).unwrap();
    for name in ["desk", "tablet"] {
        let seen = read(&world.fleet(&["attention", "--target", name, "--json"]));
        let [one] = &seen.computers[..] else {
            panic!("{seen:?}");
        };
        let target = one.target.as_ref().map(TargetId::as_str);
        assert_eq!((target, one.is_here), (Some(name), true));
        assert_eq!(why(one, SourceName::Projects), [Reason::Missing]);
    }
    let abroad = world.error(&["attention", "--target", "abroad"]);
    assert_eq!(abroad, (ErrorCode::WrongTarget, Some(4)));
}

#[test]
fn the_command_line_and_the_configuration_are_checked_first() {
    let world = World::new();
    for args in [
        &["attention", "--all", "--all"][..],
        &["attention", "--all", "--target", "desk"],
        &["attention", "--config", "x"],
        &["attention", "desk"],
    ] {
        assert_eq!(world.error(args), (ErrorCode::Usage, Some(2)));
    }
    let other = world.error(&["attention", "--target", "other"]);
    assert!(![Some(10), Some(11)].contains(&other.1), "{other:?}");

    fs::write(world.path("fleet.toml"), "schema = 1\n").unwrap();
    let out = world.fleet(&["attention", "--all", "--json"]);
    assert_eq!(out.status.code(), Some(3));
    let report: fleet::config::Report = decode(&out.stdout).unwrap();
    assert!(report.problem_count > 0);

    // This is about no computer, but about the state folder here.
    drop(world.store());
    chmod(&world.root(), 0o755);
    let unsafe_storage = (ErrorCode::UnsafeStorage, Some(5));
    assert_eq!(world.error(&["attention"]), unsafe_storage);
}

/// The names of the fields that a client can count on.
#[test]
fn clients_can_rely_on_this_document() {
    let promised = include_bytes!("client/attention.json");
    let json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
    let all: NeedsAttention = decode(promised).unwrap();
    assert_eq!(json(&encode(&all).unwrap()), json(promised));
}
