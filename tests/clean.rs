//! `fleet disk clean` deletes for good, so each test looks at everything that has to
//! stay too. All of it happens in folders and on disks that the test made.
//!
//! On Linux nobody can say that something came into its folder before now. So there Fleet
//! has to think that it is a day later, and only a program for tests can.
#![cfg(any(target_os = "macos", feature = "crash-test"))]

#[path = "support/image.rs"]
mod image;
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

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fleet::contract::decode;
use fleet::disk::{Category, Disk};
use fleet::error::ErrorCode;
use fleet::failure::Failure;
use fleet::model::{
    Identity, InstanceId, OperationReport, Outcome, Proposal, Recovery, RunId, SinceState,
    StepState, Task,
};
use fleet::operations::Operations;
use image::Image;
use repository::{commit, git};
use route::{Two, perform, run};
use rustix::fs::{AtFlags, CWD, FlockOperation, Timespec, Timestamps, flock, utimensat};
use terminal::{Done, QUESTION, Terminal, answered, code_in, is_no_question, reviewed};
use world::*;

const HOUR: i64 = 3600;

/// Elsewhere all of this would only prove that Fleet refuses it.
#[cfg(target_os = "linux")]
#[test]
fn these_tests_are_on_the_kind_of_disk_that_they_are_about() {
    let kind = run(
        "/usr/bin/stat",
        &["-f", "-c", "%T", text(&World::new().path(""))],
    );
    assert_eq!(kind, b"ext2/ext3\n", "TMPDIR has to be on ext4");
}

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![7; bytes]).unwrap();
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// As if this file or folder, with everything in it, came here two hours ago.
fn age(path: &Path) {
    #[cfg(target_os = "linux")]
    fleet::crash::DAYS_LATER.store(1, std::sync::atomic::Ordering::Relaxed);
    if path.is_dir() && !path.is_symlink() {
        for entry in fs::read_dir(path).unwrap() {
            age(&entry.unwrap().path());
        }
    }
    #[allow(unused_variables)]
    let old = written(path, 2 * HOUR);
    #[cfg(target_os = "macos")]
    added(path, old);
}

/// Somebody wrote it so many seconds ago, on the clock of Fleet.
fn written(path: &Path, seconds: i64) -> Timespec {
    let old = Timespec {
        tv_sec: fleet::measure::clock() as i64 / 1000 - seconds,
        tv_nsec: 0,
    };
    let times = Timestamps {
        last_access: old,
        last_modification: old,
    };
    utimensat(CWD, path, &times, AtFlags::SYMLINK_NOFOLLOW).unwrap();
    old
}

/// Says that it came into its folder at this moment.
#[cfg(target_os = "macos")]
fn added(path: &Path, old: Timespec) {
    let mut wanted = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_ADDEDTIME,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut time = [old.tv_sec, 0];
    // SAFETY: the name ends with a zero byte, and the call only reads both others.
    #[allow(unsafe_code)]
    let result = unsafe {
        libc::setattrlist(
            name.as_ptr(),
            (&raw mut wanted).cast::<std::ffi::c_void>(),
            time.as_mut_ptr().cast(),
            size_of_val(&time),
            libc::FSOPT_NOFOLLOW,
        )
    };
    assert_eq!(result, 0, "{path:?}");
}

/// What Cargo built for the project in this folder.
fn built(project: &Path) -> PathBuf {
    write(&project.join("Cargo.toml"), 10);
    write(&project.join("src/main.rs"), 10);
    let target = project.join("target");
    write(&target.join("CACHEDIR.TAG"), 10);
    write(&target.join(".rustc_info.json"), 10);
    write(&target.join("debug/.cargo-lock"), 0);
    write(&target.join("debug/deps/lib"), 300_000);
    write(&target.join("debug/deps/main"), 200_000);
    age(&target);
    target
}

/// What npm installed for the project in this folder.
fn installed(project: &Path) -> PathBuf {
    write(&project.join("package.json"), 10);
    write(&project.join("package-lock.json"), 10);
    let modules = project.join("node_modules");
    write(&modules.join(".package-lock.json"), 10);
    write(&modules.join("a/index.js"), 100_000);
    age(&modules);
    modules
}

/// Keeps it from being changed or deleted. On Linux only root can.
fn lock(path: &Path) {
    match cfg!(target_os = "macos") {
        true => run("/usr/bin/chflags", &["uchg", text(path)]),
        false => run(
            "/usr/bin/sudo",
            &["-n", "/usr/bin/chattr", "+i", text(path)],
        ),
    };
}

/// Takes the locks in this folder away, also if the test fails. Otherwise nothing can take
/// the folder away after it.
struct Unlocks(PathBuf);

impl Drop for Unlocks {
    fn drop(&mut self) {
        let folder = text(&self.0);
        let args = match cfg!(target_os = "macos") {
            true => &["/usr/bin/chflags", "-R", "nouchg", folder][..],
            false => &[
                "/usr/bin/sudo",
                "-n",
                "/usr/bin/chattr",
                "-R",
                "-f",
                "-ia",
                folder,
            ],
        };
        // It says so if it may not read something, and that has no lock.
        let _ = Command::new(args[0]).args(&args[1..]).output();
    }
}

/// Gives somebody else a right that is not in its mode.
fn give_right(path: &Path) {
    match cfg!(target_os = "macos") {
        true => run("/bin/chmod", &["+a", "everyone deny delete", text(path)]),
        false => run("/usr/bin/setfacl", &["-m", "u:nobody:r", text(path)]),
    };
}

/// What Fleet says can differ between the systems, with `|` in between.
fn says(error: &str, reasons: &str) -> bool {
    reasons.split('|').any(|reason| error.contains(reason))
}

/// Everything in this folder but what Fleet keeps, what is in `gone` and how old
/// folders are.
fn kept(folder: &Path, gone: &[&Path]) -> BTreeMap<PathBuf, (u32, i64, Vec<u8>)> {
    let mut all = BTreeMap::new();
    let mut left = vec![folder.to_owned()];
    while let Some(path) = left.pop() {
        let is_state = path.ends_with("private/fleet") || path.ends_with("disk.dmg");
        if is_state || gone.contains(&&*path) {
            continue;
        }
        let stat = path.symlink_metadata().unwrap();
        let (mut time, mut contents) = (stat.mtime_nsec() + stat.mtime(), Vec::new());
        if stat.is_dir() {
            time = 0;
            let below = fs::read_dir(&path).into_iter().flatten();
            left.extend(below.map(|entry| entry.unwrap().path()));
        } else if stat.is_symlink() {
            contents = fs::read_link(&path).unwrap().as_os_str().as_bytes().into();
        } else {
            contents = fs::read(&path).unwrap_or_default();
        }
        all.insert(path, (stat.mode(), time, contents));
    }
    all
}

fn clean<'a>(paths: &[&'a Path], more: &[&'a str]) -> Vec<&'a str> {
    let paths = paths.iter().map(|path| text(path));
    let args = ["disk", "clean"].into_iter().chain(paths);
    args.chain(more.iter().copied()).collect()
}

/// With `yes` to the question.
fn cleaned(world: &World, paths: &[&Path]) -> Done {
    answered(world.command(&clean(paths, &["--json"])), "yes\n")
}

fn report(done: &Done) -> OperationReport {
    let report: OperationReport =
        decode(&done.stdout).unwrap_or_else(|e| panic!("{e}: {}", done.text()));
    report.check(&report.operation).unwrap();
    report
}

fn planned(out: &Output) -> Proposal {
    decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"))
}

/// How the only step ended, and why.
fn ended(done: &Done) -> (StepState, String) {
    let report = report(done);
    let [step] = &report.course.as_ref().unwrap().steps[..] else {
        panic!("{report:?}")
    };
    let error = step.error.as_ref().map(|error| error.to_string());
    (step.state, error.unwrap_or_default())
}

#[test]
fn it_deletes_what_was_named_and_nothing_around_it() {
    let world = World::new();
    let home = world.path("private");
    let target = built(&home.join("code/app"));
    let modules = installed(&home.join("code/site"));
    built(&home.join("code/other"));
    let outside = home.join("outside");
    write(&outside.join("in/file"), 50_000);
    // Three ways out of the folder.
    fs::hard_link(outside.join("in/file"), target.join("debug/linked")).unwrap();
    symlink(&outside, target.join("debug/out")).unwrap();
    symlink(outside.join("in/file"), modules.join("a/link")).unwrap();
    symlink("/nowhere", modules.join("a/dead")).unwrap();
    // Names that a program has to be careful with.
    for name in ["-rf", "a\nb", "e\u{301}", "\u{e9}t\u{e9}", " "] {
        write(&modules.join("a").join(name), 10);
    }
    age(&target);
    age(&modules);
    let before = kept(&home, &[&target, &modules]);
    let all = kept(&home, &[]);

    let paths = [&*target, &modules];
    let (shown, out) = world.both(&clean(&paths, &["--dry-run"]));
    let plan = planned(&out).operation.unwrap().body;
    assert_eq!(plan.recovery, Recovery::Irreversible);
    let [Task::CleanFolder(first), Task::CleanFolder(second)] = &plan.steps[..] else {
        panic!("{plan:?}")
    };
    assert_eq!((first.files, first.folders), (6 + 1, 3));
    assert_eq!(first.category, Category::RustTarget);
    assert_eq!((second.files, second.folders), (9, 2));
    // The file with a name outside does not become free.
    let linked = fs::metadata(outside.join("in/file")).unwrap().blocks() * 512;
    assert_eq!(first.at_least_freed_bytes, Some(first.disk_bytes - linked));
    for part in [
        "CANNOT BE UNDONE",
        text(&target),
        text(&modules),
        "in 7 files and 3 folders",
        "at least",
        ". Files somewhere else can share the other ",
        "2 h ago",
        "build it again",
        "download it again",
        "no repository around it keeps a file in it",
        "Nothing was changed.",
    ] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    assert_eq!(kept(&home, &[]), all);

    // Anything but the whole word changes nothing.
    for answer in ["\n", "y\n", "YES!\n", "no\n"] {
        let done = answered(world.command(&clean(&paths, &["--json"])), answer);
        assert_ne!(done.exit, Some(0), "{answer:?}");
        assert_eq!(kept(&home, &[]), all, "{answer:?}");
    }
    // A program cannot say it.
    let out = world.fleet(&clean(&paths, &["--json"]));
    assert_eq!(
        out.status.code(),
        Some(ErrorCode::ApprovalRequired.exit_code().into())
    );
    assert_eq!(kept(&home, &[]), all);

    let done = cleaned(&world, &paths);
    assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
    assert!(!target.exists() && !modules.exists());
    assert_eq!(kept(&home, &[]), before);

    let out = world.fleet(&clean(&[&target], &["--json"]));
    let refused = planned(&out).refused;
    assert_eq!(refused[0].error.code, ErrorCode::MissingFile);
}

/// What the list has to delete, with what Fleet did to it since the scan, and if it
/// says that something is not so any more.
fn marks(world: &World, args: &[&str]) -> (Vec<(String, Option<SinceState>)>, bool) {
    let out = world.fleet(&[&["disk", "--json"], args].concat());
    let disk: Disk = decode(&out.stdout).unwrap_or_else(|error| panic!("{error}: {out:?}"));
    let scan = disk.scan.unwrap().data().unwrap().clone();
    let all = scan.suggestions.largest.into_iter();
    let all = all.map(|one| (one.path, one.since_scan.map(|mark| mark.state)));
    (all.collect(), scan.changes_since_scan.unwrap().is_changed)
}

/// With a real scan and a real deletion after it.
#[test]
fn the_last_scan_says_that_the_folder_is_gone() {
    let world = World::new();
    let target = built(&world.path("private/code/app"));
    age(&target);
    let path = text(&target).to_owned();
    assert_eq!(
        marks(&world, &["--refresh"]),
        (vec![(path.clone(), None)], false)
    );
    assert_eq!(report(&cleaned(&world, &[&target])).outcome, Outcome::Done);
    let gone = Some(SinceState::Gone);
    assert_eq!(marks(&world, &[]), (vec![(path.clone(), gone)], true));
    // Somebody builds it again.
    fs::create_dir(&target).unwrap();
    let changed = Some(SinceState::Changed);
    assert_eq!(marks(&world, &[]), (vec![(path, changed)], true));
    fs::remove_dir(&target).unwrap();
    assert_eq!(marks(&world, &["--refresh"]), (vec![], false));
}

/// A path through a link, with other capitals and with a slash at the end is still
/// that one folder.
#[test]
fn a_folder_is_shown_by_its_real_path() {
    let world = World::new();
    let home = world.path("private");
    let target = built(&home.join("code/app"));
    symlink(home.join("code"), home.join("short")).unwrap();
    let other = home.join(match cfg!(target_os = "macos") {
        true => "SHORT/App/TARGET/",
        // There these are other names.
        false => "short/app/target/",
    });
    let out = world.fleet(&clean(&[&other], &["--dry-run", "--json"]));
    let plan = planned(&out).operation.unwrap().body;
    let [Task::CleanFolder(task)] = &plan.steps[..] else {
        panic!("{plan:?}")
    };
    assert_eq!(task.path, text(&target));
    let out = world.fleet(&clean(&[&other, &target], &["--dry-run", "--json"]));
    assert_eq!(planned(&out).refused[0].error.code, ErrorCode::NameConflict);
    assert_eq!(report(&cleaned(&world, &[&other])).outcome, Outcome::Done);
    assert!(!target.exists() && home.join("code/app/Cargo.toml").exists());
}

/// Asks for a plan, and expects this one reason why not.
fn is_refused(world: &World, path: &Path, code: ErrorCode, reason: &str) {
    is_refused_as(world.command(&clean(&[path], &["--json"])), code, reason);
}

fn is_refused_as(mut command: Command, code: ErrorCode, reason: &str) {
    let out = command.output().unwrap();
    let plan = planned(&out);
    assert!(plan.operation.is_none(), "{plan:?}");
    let [refused] = &plan.refused[..] else {
        panic!("{plan:?}")
    };
    let error = refused.error.to_string();
    assert_eq!(refused.error.code, code, "{error}");
    assert!(says(&error, reason), "{reason:?} is not in {error:?}");
    assert_eq!(out.status.code(), Some(code.exit_code().into()));
}

#[test]
fn what_is_not_a_suggestion_is_refused() {
    use ErrorCode::*;
    let world = World::new();
    let home = world.path("private");
    let refused = |path: &Path, code, reason| is_refused(&world, path, code, reason);

    let target = built(&home.join("code/app"));
    let before = kept(&home, &[]);
    refused(Path::new("/"), NotPermitted, "whole computer");
    refused(&home, NotPermitted, "your home folder is in it");
    refused(&home.join("code/app"), NotPermitted, "does not know that");
    refused(&target.join("debug"), NotPermitted, "goes as a whole");
    refused(&target.join("CACHEDIR.TAG"), InvalidValue, "no folder");
    refused(&home.join("code/gone"), MissingFile, "not there");
    assert_eq!(kept(&home, &[]), before);

    let link = home.join("code/link");
    symlink(&target, &link).unwrap();
    refused(&link, UnsafePath, "it is a link");
    // Nobody knows who made it, or whether its project is still there.
    let notes = home.join("code/notes/target");
    write(&notes.join("plan"), 100_000);
    refused(&notes, NotPermitted, "does not know that");
    fs::rename(
        home.join("code/app/Cargo.toml"),
        home.join("code/app/Cargo"),
    )
    .unwrap();
    refused(&target, NotPermitted, "whether it can be missed");
    let cache = home.join(".cache/thing");
    write(&cache.join("data"), 100_000);
    refused(&cache, NotPermitted, "whether it can be missed");
    // Packages in packages, in a program, and without the lock file next to them.
    let modules = installed(&home.join("code/site"));
    let below = installed(&modules.join("b"));
    refused(&below, NotPermitted, "goes as a whole");
    let part = installed(&home.join("Applications/Example.app/Contents/app"));
    refused(&part, NotPermitted, "part of a program");
    fs::rename(
        home.join("code/site/package-lock.json"),
        home.join("code/package-lock.json"),
    )
    .unwrap();
    refused(&modules, NotPermitted, "does not know that");
}

#[test]
fn one_thing_in_it_can_be_enough_to_leave_all_of_it() {
    use ErrorCode::*;
    let world = World::new();
    let home = world.path("private");
    let mut number = 0;
    let mut refused = |code, reason: &str, act: &dyn Fn(&Path)| {
        number += 1;
        let modules = installed(&home.join(format!("code/{number}")));
        let _unlocks = Unlocks(modules.parent().unwrap().to_owned());
        act(&modules);
        let before = kept(&home, &[]);
        is_refused(&world, &modules, code, reason);
        let after = kept(&home, &[]);
        assert_eq!(after, before, "{reason}");
    };
    // Written just now, or old and only brought here just now.
    let new = |path: &Path| {
        write(&path.join("a/new"), 10);
        written(&path.join("a/new"), 0);
    };
    refused(Busy, "10 minutes ago", &new);
    #[cfg(target_os = "macos")]
    refused(Busy, "10 minutes ago", &|path| {
        let from = path.parent().unwrap().join("old");
        write(&from, 10);
        age(&from);
        fs::rename(from, path.join("a/old")).unwrap();
    });
    refused(NotPermitted, "is locked", &|path| {
        lock(&path.join("a/index.js"));
    });
    refused(NotPermitted, "special access rights", &|path| {
        give_right(&path.join("a/index.js"));
    });
    #[cfg(target_os = "linux")]
    for (path, code, reason) in [
        ("a/index.js", NotPermitted, "is locked"),
        ("..", NotPermitted, "may not delete this folder"),
    ] {
        // Then nothing can go, but something can still come.
        refused(code, reason, &|modules| {
            let path = modules.join(path);
            let args = ["-n", "/usr/bin/chattr", "+a", text(&path)];
            run("/usr/bin/sudo", &args);
        });
    }
    #[cfg(target_os = "linux")]
    refused(NotPermitted, "special access rights", &|path| {
        // For what comes in it from now on.
        let folder = path.join("a");
        run(
            "/usr/bin/setfacl",
            &["-d", "-m", "u:nobody:r", text(&folder)],
        );
    });
    refused(Unreadable, "may not read", &|path| {
        chmod(&path.join("a"), 0o000);
    });
    refused(NotPermitted, "may not change", &|path| {
        chmod(&path.join("a"), 0o500);
    });
    refused(NotPermitted, "may not delete this folder", &|path| {
        chmod(path.parent().unwrap(), 0o500);
    });
    for name in [".git/HEAD", ".hg/requires", ".jj/repo", ".svn/entries"] {
        refused(NotPermitted, "repository", &|path| {
            write(&path.join("a").join(name), 10);
            age(path);
        });
    }
    let target = built(&home.join("code/app"));
    write(&target.join("criterion/one/base"), 10);
    age(&target);
    is_refused(&world, &target, NotPermitted, "nobody can make again");
}

#[test]
fn another_disk_is_never_a_part_of_it() {
    use ErrorCode::*;
    let world = World::new();
    let modules = installed(&world.path("private/code/site"));
    let inside = modules.join("a/disk");
    fs::create_dir(&inside).unwrap();
    age(&modules);
    let image = Image::new(&world, &inside);
    write(&inside.join("photo"), 10);
    is_refused(&world, &modules, NotPermitted, "something is mounted");
    assert!(inside.join("photo").exists());
    drop(image);
    // The disk itself, with everything that packages have.
    let at = world.path("private/code/disk/node_modules");
    fs::create_dir_all(&at).unwrap();
    let _image = Image::attach(&world, &at);
    installed(&world.path("private/code/disk"));
    is_refused(
        &world,
        &at,
        NotPermitted,
        "where a disk begins|something is mounted there",
    );
}

#[test]
fn a_disk_that_works_in_another_way_is_left_alone() {
    let world = World::new();
    let at = world.path("private/disk");
    fs::create_dir(&at).unwrap();
    let (kind, only) = match cfg!(target_os = "macos") {
        true => ("HFS+", "only on APFS"),
        false => ("tmpfs", "only on ext4"),
    };
    let _image = Image::of_kind(&world, &at, kind);
    let target = at.join("app/target");
    write(&at.join("app/Cargo.toml"), 10);
    write(&target.join("CACHEDIR.TAG"), 10);
    is_refused(&world, &target, ErrorCode::WrongTarget, only);
    assert!(target.join("CACHEDIR.TAG").exists());
}

/// Without the moment at which a file was made, nobody knows it from one with its number.
#[cfg(target_os = "linux")]
#[test]
fn a_disk_that_does_not_tell_when_a_file_was_made_is_left_alone() {
    let world = World::new();
    let at = world.path("private/disk");
    fs::create_dir(&at).unwrap();
    let _image = Image::old(&world, &at);
    let target = built(&at.join("app"));
    let reason = "does not tell enough about each file";
    is_refused(&world, &target, ErrorCode::NotPermitted, reason);
    assert!(target.join("debug/deps/lib").exists());
}

/// What is behind a link is not a part of the folder, so it says nothing about it.
#[test]
fn a_folder_is_not_known_by_what_is_behind_a_link() {
    let world = World::new();
    let home = world.path("private");
    let store = home.join("code/.pnpm-store");
    write(&store.join("v10/files/00/one"), 100_000);
    write(&store.join("more"), 100_000);
    age(&store);
    let plan = || world.fleet(&clean(&[&store], &["--dry-run", "--json"]));
    assert!(planned(&plan()).operation.is_some());
    fs::rename(store.join("v10"), home.join("aside")).unwrap();
    symlink(home.join("aside"), store.join("v10")).unwrap();
    age(&store);
    is_refused(
        &world,
        &store,
        ErrorCode::NotPermitted,
        "whether it can be missed",
    );
}

#[test]
fn what_git_keeps_stays() {
    use ErrorCode::*;
    let world = World::new();
    let home = world.path("private");
    let site = home.join("code/site");
    let modules = installed(&site);
    let refused = |code, reason| is_refused(&world, &modules, code, reason);
    git(&site, &["init", "--quiet"]);
    // In a repository, and not in Git.
    fs::write(site.join(".gitignore"), "node_modules\n").unwrap();
    commit(&site);
    let is_planned = || {
        let out = world.fleet(&clean(&[&modules], &["--dry-run", "--json"]));
        planned(&out).operation.is_some()
    };
    assert!(is_planned());
    // In the index is enough, also of a repository that is further up.
    git(&site, &["add", "--force", "node_modules/a/index.js"]);
    refused(NotPermitted, "keeps something in it");
    git(&site, &["rm", "--quiet", "--cached", "-r", "node_modules"]);
    assert!(is_planned());
    git(&home, &["init", "--quiet"]);
    fs::rename(site.join(".git"), home.join("aside")).unwrap();
    git(&home, &["add", "--force", "code/site"]);
    refused(NotPermitted, "keeps something in it");
    // Git can have another idea of capitals than the disk.
    git(&home, &["rm", "--quiet", "--cached", "-r", "code"]);
    assert!(is_planned());
    let blob = git(
        &home,
        &["hash-object", "-w", text(&site.join("package.json"))],
    );
    let entry = format!("100644,{blob},Code/SITE/Node_Modules/a/index.js");
    git(&home, &["update-index", "--add", "--cacheinfo", &entry]);
    match cfg!(target_os = "macos") {
        true => refused(NotPermitted, "keeps something in it"),
        // There it is really another folder.
        false => assert!(is_planned()),
    }
    fs::remove_dir_all(home.join(".git")).unwrap();
    fs::rename(home.join("aside"), site.join(".git")).unwrap();
    // Its names can be about another folder than the one around it.
    git(&site, &["config", "core.worktree", ".."]);
    assert!(is_planned());
    git(&site, &["config", "core.worktree", "../.."]);
    refused(NotPermitted, "its files are in another folder");
    // Git does not follow a file that is pulled in for this, so its names are about here.
    git(&site, &["config", "--unset", "core.worktree"]);
    fs::write(site.join(".git/more"), "[core]\n\tworktree = ../..\n").unwrap();
    git(&site, &["config", "include.path", "more"]);
    assert!(is_planned());
    git(&site, &["add", "--force", "node_modules/a/index.js"]);
    refused(NotPermitted, "keeps something in it");
    git(&site, &["rm", "--quiet", "--cached", "-r", "node_modules"]);
    git(&site, &["config", "--unset", "include.path"]);
    // One that says it has no files can still keep some.
    git(&site, &["config", "core.bare", "true"]);
    assert!(is_planned());
    git(&site, &["config", "core.bare", "false"]);
    // A linked worktree has its files where it is, whatever the repository says.
    git(&site, &["config", "core.worktree", text(&site)]);
    let linked = home.join("code/linked");
    git(
        &site,
        &["worktree", "add", "--quiet", "--detach", text(&linked)],
    );
    let other = installed(&linked);
    let out = world.fleet(&clean(&[&other], &["--dry-run", "--json"]));
    assert!(planned(&out).operation.is_some());
    git(&site, &["worktree", "remove", "--force", text(&linked)]);
    git(&site, &["config", "--unset", "core.worktree"]);
    // A program that the repository names is never started.
    let trap = home.join("trap");
    fs::write(&trap, format!("#!/bin/sh\ntouch {}/ran\n", home.display())).unwrap();
    chmod(&trap, 0o755);
    git(&site, &["config", "core.fsmonitor", text(&trap)]);
    git(&site, &["config", "core.hooksPath", text(&home)]);
    assert!(is_planned());
    assert!(!home.join("ran").exists());
    // One that cannot answer, and one that Fleet cannot ask.
    fs::write(site.join(".git/index"), "broken").unwrap();
    refused(Internal, "Git cannot tell");
    fs::remove_dir_all(site.join(".git")).unwrap();
    fs::write(site.join(".git"), "gitdir: /nowhere\n").unwrap();
    refused(Internal, "Git cannot tell");
    fs::remove_file(site.join(".git")).unwrap();
    fs::create_dir(site.join(".hg")).unwrap();
    refused(NotPermitted, "Mercurial can keep something");
    assert!(modules.join("a/index.js").exists());
}

#[test]
fn a_folder_that_is_in_use_or_that_fleet_needs_is_left() {
    use ErrorCode::*;
    let world = World::new();
    let target = built(&world.path("private/code/app"));
    let refused = |code, reason| is_refused(&world, &target, code, reason);
    let lock = File::open(target.join("debug/.cargo-lock")).unwrap();
    flock(&lock, FlockOperation::NonBlockingLockShared).unwrap();
    refused(Busy, "Cargo or another Fleet is busy");
    drop(lock);

    let here = |variable: &str, below: &str| {
        let mut command = world.command(&clean(&[&target], &["--json"]));
        command.env(variable, target.join("debug").join(below));
        command
    };
    fs::create_dir(target.join("debug/state")).unwrap();
    chmod(&target.join("debug/state"), 0o700);
    is_refused_as(here("FLEET_HOME", "state"), NotPermitted, "state of Fleet");
    is_refused_as(here("HOME", "deps"), NotPermitted, "home folder");
    fs::copy(world.path("fleet.toml"), target.join("debug/fleet.toml")).unwrap();
    is_refused_as(
        here("FLEET_CONFIG", "fleet.toml"),
        NotPermitted,
        "configuration of Fleet",
    );
    // A Fleet that Cargo just built, and that starts itself there.
    let program = target.join("debug/fleet");
    run("/bin/cp", &[env!("CARGO_BIN_EXE_fleet"), text(&program)]);
    age(&target);
    let mut command = Command::new(&program);
    command
        .args(clean(&[&target], &["--json"]))
        .env_clear()
        .env("HOME", world.path("private"))
        .env("FLEET_HOME", world.root());
    is_refused_as(command, NotPermitted, "Fleet itself");
    assert!(program.exists());
}

#[test]
fn if_one_folder_is_refused_all_of_them_stay() {
    let world = World::new();
    let home = world.path("private");
    let target = built(&home.join("code/app"));
    let other = home.join("code/other");
    write(&other.join("file"), 10);
    let before = kept(&home, &[]);
    let done = cleaned(&world, &[&target, &other]);
    assert!(!done.screen.contains(QUESTION), "{}", done.screen);
    let plan: Proposal = decode(&done.stdout).unwrap();
    assert_eq!(plan.refused[0].what, text(&other));
    assert_eq!(kept(&home, &[]), before);
}

/// What somebody can do between the plan and the `yes`, and what Fleet says of it.
type Act = (&'static str, fn(&World, &Path));

const ACTS: [Act; 14] = [
    (
        "another folder came in its place|something else",
        |_, target| {
            let aside = target.with_file_name("aside");
            fs::rename(target, &aside).unwrap();
            run("/bin/cp", &["-Rp", text(&aside), text(target)]);
            age(target);
        },
    ),
    // On Linux it can have the same number.
    ("something else is there now|in it changed", |_, target| {
        fs::remove_dir_all(target).unwrap();
        built(target.parent().unwrap());
    }),
    (
        "a link or something else|something else is there now",
        |_, target| {
            let aside = target.with_file_name("aside");
            fs::rename(target, &aside).unwrap();
            symlink(aside, target).unwrap();
        },
    ),
    (
        "a link or something else|something else is there now",
        |world, _| {
            let code = world.path("private/code");
            fs::rename(&code, world.path("private/aside")).unwrap();
            symlink("aside", code).unwrap();
        },
    ),
    ("it is not there|it is not at its path", |world, _| {
        let code = world.path("private/code");
        fs::rename(&code, world.path("private/aside")).unwrap();
    }),
    ("something came, went or changed", |_, target| {
        write(&target.join("debug/notes"), 10);
        age(&target.join("debug/notes"));
    }),
    ("something came, went or changed", |_, target| {
        fs::remove_file(target.join("debug/deps/lib")).unwrap();
    }),
    ("something in it changed", |_, target| {
        // As large and as old as it was.
        fs::write(target.join("debug/deps/lib"), vec![8; 300_000]).unwrap();
        age(&target.join("debug/deps/lib"));
    }),
    ("changed less than 10 minutes ago", |_, target| {
        fs::write(target.join("debug/deps/lib"), "new").unwrap();
        written(&target.join("debug/deps/lib"), 0);
    }),
    ("whether it can be missed", |_, target| {
        fs::remove_file(target.with_file_name("Cargo.toml")).unwrap();
    }),
    ("nobody can make again", |_, target| {
        fs::create_dir(target.join("debug/.git")).unwrap();
        age(&target.join("debug/.git"));
    }),
    ("keeps something in it", |_, target| {
        let project = target.parent().unwrap();
        git(project, &["init", "--quiet"]);
        git(project, &["add", "--force", "target/debug/deps/lib"]);
    }),
    ("something in it is locked", |_, target| {
        lock(&target.join("debug"));
    }),
    ("something in it changed", |world, target| {
        fs::hard_link(target.join("debug/deps/lib"), world.path("private/kept")).unwrap();
    }),
];

#[test]
fn what_changes_before_the_yes_stops_it() {
    terminal::each(&ACTS, |(reason, act)| {
        let world = World::new();
        let home = world.path("private");
        let target = built(&home.join("code/app"));
        let _unlocks = Unlocks(home.clone());
        let terminal = Terminal::start(world.command(&clean(&[&target], &["--json"])));
        assert!(terminal.wait());
        act(&world, &target);
        let before = kept(&home, &[]);
        terminal.answer("yes\n");
        let done = terminal.end();
        let after = kept(&home, &[]);
        let (state, error) = ended(&done);
        assert_eq!(state, StepState::Blocked, "{reason}: {error}");
        assert!(says(&error, reason), "{reason:?} is not in {error:?}");
        assert_eq!(after, before, "{reason}");
    });
}

#[test]
fn a_disk_or_a_build_that_comes_before_the_yes_stops_it_too() {
    let world = World::new();
    let home = world.path("private");
    let target = built(&home.join("code/app"));
    fs::create_dir(target.join("disk")).unwrap();
    age(&target);
    let started = || {
        let terminal = Terminal::start(world.command(&clean(&[&target], &["--json"])));
        assert!(terminal.wait());
        terminal
    };
    let is_blocked = |terminal: Terminal, reason: &str| {
        terminal.answer("yes\n");
        let (state, error) = ended(&terminal.end());
        assert_eq!(state, StepState::Blocked);
        assert!(error.contains(reason), "{error}");
        assert!(target.join("debug/deps/lib").exists());
    };
    let terminal = started();
    let lock = File::open(target.join("debug/.cargo-lock")).unwrap();
    flock(&lock, FlockOperation::NonBlockingLockExclusive).unwrap();
    is_blocked(terminal, "Cargo or another Fleet is busy");
    drop(lock);
    let terminal = started();
    let image = Image::new(&world, &target.join("disk"));
    write(&target.join("disk/photo"), 10);
    is_blocked(terminal, "something is mounted");
    assert!(target.join("disk/photo").exists());
    drop(image);
    // Somebody else did it already, which is what this was for. Linux cannot tell.
    let terminal = started();
    fs::remove_dir_all(&target).unwrap();
    terminal.answer("yes\n");
    let (state, error) = ended(&terminal.end());
    match cfg!(target_os = "macos") {
        true => assert_eq!(state, StepState::Already),
        false => {
            assert_eq!(state, StepState::Blocked);
            assert!(error.contains("cannot tell whether it was deleted or moved"));
        }
    }
}

/// One folder can be at two places on Linux, also on the same disk.
#[cfg(target_os = "linux")]
#[test]
fn a_folder_that_is_mounted_at_two_places_is_left_alone() {
    use ErrorCode::*;
    let world = World::new();
    let home = world.path("private");
    let modules = installed(&home.join("code/site"));
    let photos = home.join("photos");
    write(&photos.join("photo"), 10);
    let (inside, over) = (modules.join("a/photos"), modules.join("a/index.js"));
    fs::create_dir(&inside).unwrap();
    age(&modules);
    let refused = |path: &Path, reason| is_refused(&world, path, NotPermitted, reason);

    // Something else in it, as a folder and as one file.
    let bind = Image::bind(&photos, &inside);
    refused(&modules, "something is mounted in it");
    drop(bind);
    let bind = Image::bind(&photos.join("photo"), &over);
    refused(&modules, "something is mounted in it");
    drop(bind);
    // A part of it, or all of it, at another place.
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    let project = home.join("code/site");
    for part in [&modules.join("a"), &modules, &project, &home.join("code")] {
        let bind = Image::bind(part, &other);
        refused(&modules, "it is also mounted at");
        drop(bind);
    }
    // The way to it leads over another place.
    let bind = Image::bind(&home.join("code"), &other);
    refused(&other.join("site/node_modules"), "at a second place");
    drop(bind);
    // It is over itself.
    let bind = Image::bind(&modules, &modules);
    refused(&modules, "something is mounted there");
    drop(bind);
    assert!(photos.join("photo").exists());

    // The same between the plan and the `yes`.
    for (folder, at) in [(&photos, &inside), (&project, &other)] {
        let terminal = Terminal::start(world.command(&clean(&[&modules], &["--json"])));
        assert!(terminal.wait());
        let bind = Image::bind(folder, at);
        terminal.answer("yes\n");
        let (state, error) = ended(&terminal.end());
        assert_eq!(state, StepState::Blocked, "{error}");
        drop(bind);
        assert!(photos.join("photo").exists() && over.exists());
    }
    assert_eq!(report(&cleaned(&world, &[&modules])).outcome, Outcome::Done);
    assert!(photos.join("photo").exists() && !modules.exists());
}

/// Then every folder on it has two paths.
#[cfg(target_os = "linux")]
#[test]
fn a_disk_that_is_mounted_twice_is_left_alone() {
    let world = World::new();
    let [one, two] = ["private/one", "private/two"].map(|name| {
        let at = world.path(name);
        fs::create_dir(&at).unwrap();
        at
    });
    let _first = Image::new(&world, &one);
    let target = built(&one.join("app"));
    let second = Image::attach(&world, &two);
    assert!(two.join("app/target/debug/deps/lib").exists());
    for folder in [&target, &two.join("app/target")] {
        let reason = "it is also mounted at";
        is_refused(&world, folder, ErrorCode::NotPermitted, reason);
    }
    drop(second);
    assert_eq!(report(&cleaned(&world, &[&target])).outcome, Outcome::Done);
    assert!(!target.exists());
}

/// A program can set the time of a file, but not the moment at which it did that.
#[cfg(target_os = "linux")]
#[test]
fn what_only_looks_old_is_new_on_linux() {
    let world = World::new();
    let modules = installed(&world.path("private/code/site"));
    for file in [".package-lock.json", "a/index.js"] {
        written(&modules.join(file), 9 * 24 * HOUR);
    }
    let mut now = world.command(&clean(&[&modules], &["--json"]));
    now.env("FLEET_DAYS_LATER", "0");
    is_refused_as(now, ErrorCode::Busy, "10 minutes ago");
    assert!(modules.exists());
}

/// Two computers. On Linux the clock of both is ahead, as in [`age`].
fn two() -> Two {
    #[cfg(target_os = "linux")]
    fleet::crash::DAYS_LATER.store(1, std::sync::atomic::Ordering::Relaxed);
    Two::new()
}

/// The folder is on the other computer, which makes its own plan each time.
#[test]
fn a_yes_that_is_passed_on_is_for_what_was_there_then() {
    let two = two();
    two.pair();
    let there = built(&two.laptop.path("private/code/app"));
    let home = two.laptop.path("private");
    let ask = |more: &[&str]| {
        let more = [&["--target", "laptop", "--json"], more].concat();
        two.fleet(&two.desk, &clean(&[&there], &more))
    };
    let first = ask(&[]);
    let shown = stderr(&first);
    for part in ["laptop", text(&there), "THIS CANNOT BE UNDONE"] {
        assert!(shown.contains(part), "{part}: {shown}");
    }
    let yes = code_in(&first);
    // The same without a name of a computer is a question about this one.
    let here = built(&two.desk.path("private/code/app"));
    let own = two.fleet(&two.desk, &clean(&[&here], &["--json", "--yes", &yes]));
    assert_eq!(own.status.code(), Some(4), "{own:?}");
    assert!(here.exists());

    write(&there.join("debug/deps/new"), 10);
    age(&there);
    let all = kept(&home, &[]);
    let late = ask(&["--yes", &yes]);
    let Failure { error, .. } = decode(&late.stdout).unwrap();
    assert_eq!(error.code, ErrorCode::NotApproved);
    assert_eq!(kept(&home, &[]), all);

    // As many files and folders as before, but not the same ones, or not the same in them.
    let mut yes = code_in(&late);
    assert_eq!(code_in(&ask(&[])), yes);
    let new = there.join("debug/deps/new");
    let changes: [&dyn Fn(); 3] = [&|| write(&new, 90_000), &|| write(&new, 90_000), &|| {
        fs::remove_file(&new).unwrap();
        write(&there.join("debug/deps/another"), 90_000);
    }];
    for change in changes {
        change();
        age(&there);
        let out = ask(&["--yes", &yes]);
        let Failure { error, .. } = decode(&out.stdout).unwrap();
        assert_eq!(error.code, ErrorCode::NotApproved);
        assert!(there.exists());
        yes = code_in(&out);
    }
    // The same list on a computer with the same name, where Fleet was installed again.
    let identity = fs::read(two.laptop.root().join("identity.json")).unwrap();
    let identity: Identity = decode(&identity).unwrap();
    let old = identity.instance.to_string();
    let new = InstanceId::from_random([9; 16]).to_string();
    for file in [
        two.laptop.root().join("identity.json"),
        two.desk.root().join("paired/laptop.json"),
    ] {
        let known = fs::read_to_string(&file).unwrap();
        assert!(known.contains(&old), "{file:?}");
        fs::write(&file, known.replace(&old, &new)).unwrap();
    }
    let out = ask(&["--yes", &yes]);
    assert_ne!(code_in(&out), yes);
    yes = code_in(&out);
    let done = ask(&["--yes", &yes]);
    let done: OperationReport = decode(&done.stdout).unwrap();
    assert_eq!(done.outcome, Outcome::Done);
    assert!(!there.exists() && here.exists());

    let both = clean(&[&here], &["--dry-run", "--yes", &yes]);
    assert_eq!(two.desk.error(&both).0, ErrorCode::Usage);
}

#[test]
fn a_review_of_a_folder_deletes_nothing_and_a_yes_is_for_what_it_showed() {
    let two = two();
    two.pair();
    let there = built(&two.laptop.path("private/code/app"));
    let ask = |path: &Path, more: &[&str]| {
        let more = [&["--target", "laptop", "--json"], more].concat();
        two.fleet(&two.desk, &clean(&[path], &more))
    };
    let (question, yes) = reviewed(&ask(&there, &["--review"]));
    for part in ["laptop", text(&there), "THIS CANNOT BE UNDONE"] {
        assert!(question.contains(part), "{part}: {question}");
    }
    assert_eq!(code_in(&ask(&there, &[])), yes);
    is_no_question(&ask(&two.laptop.path("private/code"), &["--review"]));

    write(&there.join("debug/deps/new"), 10);
    age(&there);
    let late = ask(&there, &["--yes", &yes]);
    let Failure { error, .. } = decode(&late.stdout).unwrap();
    assert_eq!(error.code, ErrorCode::NotApproved);
    assert!(there.exists());
    let (_, yes) = reviewed(&ask(&there, &["--review"]));
    let done = ask(&there, &["--yes", &yes]);
    let done: OperationReport = decode(&done.stdout).unwrap();
    assert_eq!(done.outcome, Outcome::Done);
    assert!(!there.exists());
}

/// The other computer decides whether this may be asked for, and does all of the work.
#[test]
fn another_computer_deletes_its_own_folder_if_its_owner_allows_that() {
    let two = two();
    two.pair();
    let here = built(&two.desk.path("private/code/app"));
    let there = built(&two.laptop.path("private/code/app"));
    let home = two.laptop.path("private");
    let before = kept(&home, &[&there]);
    let args = clean(&[&there], &["--target", "laptop", "--json"]);
    let out = two.fleet(&two.desk, &args);
    assert_eq!(
        out.status.code(),
        Some(ErrorCode::ApprovalRequired.exit_code().into())
    );
    assert!(there.exists());

    // An older pairing does not allow it.
    let file = two.laptop.root().join("pairing.json");
    let pairing = fs::read_to_string(&file).unwrap();
    let older = pairing.replace(r#","clean-folders""#, "");
    assert_ne!(pairing, older);
    fs::write(&file, older).unwrap();
    let done = two.typed(&two.desk, &args, "yes\n");
    assert_eq!(done.error(), ErrorCode::NotPermitted);
    assert!(there.exists());
    fs::write(&file, pairing).unwrap();

    let done = two.typed(&two.desk, &args, "yes\n");
    assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
    assert!(!there.exists() && here.exists());
    assert_eq!(kept(&home, &[]), before);
    let run = report(&done).operation.run;
    let out = two.fleet(&two.desk, &["reconcile", run.as_str(), "--json"]);
    let again: OperationReport = decode(&out.stdout).unwrap();
    assert_eq!(again, report(&done));
}

/// The operations of which the controller does not know how they ended.
fn open_runs(two: &Two) -> Vec<RunId> {
    let out = two.fleet(&two.desk, &["operations", "--json"]);
    let all: Operations = decode(&out.stdout).unwrap();
    assert!(all.older.is_empty(), "{all:?}");
    all.operations.into_iter().map(|open| open.run).collect()
}

/// What was approved goes on there. Who asked for it finds out later how it ended.
#[test]
fn a_lost_connection_does_not_leave_half_of_it() {
    let two = two();
    two.pair();
    let there = built(&two.laptop.path("private/code/app"));
    let many = there.join("debug/many");
    for number in 0..5000 {
        write(&many.join(number.to_string()), 1);
    }
    age(&there);
    let home = two.laptop.path("private");
    let before = kept(&home, &[&there]);
    let args = clean(&[&there], &["--target", "laptop", "--json"]);
    let mut terminal = Terminal::start(two.desk.command(&args));
    assert!(terminal.wait());
    terminal.answer("yes\n");
    let left = || fs::read_dir(&many).map_or(0, |all| all.count());
    while left() == 5000 {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    terminal.child.kill().unwrap();
    assert!(left() > 0, "it was too fast for this test");
    drop(terminal.end());
    two.is_quiet();
    assert!(!there.exists());
    assert_eq!(kept(&home, &[]), before);

    // Fleet itself is gone too, so nobody was told any ID.
    let runs = open_runs(&two);
    assert_eq!(runs.len(), 1);
    let out = two.fleet(&two.desk, &["reconcile", runs[0].as_str(), "--json"]);
    let report: OperationReport = decode(&out.stdout).unwrap();
    assert_eq!(report.outcome, Outcome::Done);
    assert_eq!(open_runs(&two), []);
}

/// Somebody else is at work in the folder while Fleet deletes it, or Fleet is killed.
#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;
    use terminal::{each, quickly};

    const POINT: &str = "before something is deleted";

    fn start() -> (World, PathBuf) {
        let world = World::new();
        let target = with_ways_out(&world.path("private"));
        (world, target)
    }

    /// A build with three ways to things outside of it.
    fn with_ways_out(home: &Path) -> PathBuf {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let target = built(&home.join("code/app"));
        write(&home.join("outside/in/file"), 50_000);
        let linked = target.join("debug/deps/linked");
        fs::hard_link(home.join("outside/in/file"), linked).unwrap();
        symlink(home.join("outside"), target.join("debug/out")).unwrap();
        age(&target);
        target
    }

    fn command(world: &World, target: &Path) -> Command {
        world.command(&clean(&[target], &["--json"]))
    }

    /// Does this directly before the thing with this number is deleted. `None` if
    /// there are not that many.
    fn disturbed(world: &World, target: &Path, at: usize, act: impl FnOnce()) -> Option<Done> {
        let terminal = quickly(
            command(world, target),
            &[("FLEET_PAUSE_AT", "1-".to_owned())],
        );
        let (mut act, mut reached) = (Some(act), 0);
        while let Some(name) = terminal.pause() {
            if name == POINT {
                reached += 1;
                if reached == at {
                    act.take().unwrap()();
                }
            }
            terminal.answer("\n");
        }
        let done = terminal.end();
        act.is_none().then_some(done)
    }

    const NEW: &str = "alice made this just now";

    fn new(path: PathBuf) {
        // The folder that it goes in can be gone already.
        let _ = fs::write(path, NEW);
    }

    /// Puts something else in the place of this one, if it is still there.
    fn swap(path: &Path, make: impl FnOnce(&Path)) {
        let home = path.ancestors().find(|above| above.ends_with("private"));
        if path.exists() {
            fs::rename(path, home.unwrap().join("aside")).unwrap();
            make(path);
        }
    }

    /// What somebody does, with its name.
    type Act = (&'static str, fn(&Path));

    const ACTS: [Act; 10] = [
        ("new", |target| new(target.join("new"))),
        ("new below", |target| new(target.join("debug/deps/new"))),
        ("edited", |target| {
            let file = target.join("debug/deps/lib");
            if file.exists() {
                new(file);
            }
        }),
        ("edited sign", |target| {
            let file = target.join("CACHEDIR.TAG");
            if file.exists() {
                new(file);
            }
        }),
        ("replaced file", |target| {
            let file = target.join("debug/deps/main");
            if fs::remove_file(&file).is_ok() {
                new(file);
            }
        }),
        ("link", |target| {
            let home = target.ancestors().nth(3).unwrap();
            let link = |path: &Path| symlink(home.join("outside"), path).unwrap();
            swap(&target.join("debug"), link);
        }),
        ("link below", |target| {
            let home = target.ancestors().nth(3).unwrap();
            let link = |path: &Path| symlink(home.join("outside/in"), path).unwrap();
            swap(&target.join("debug/deps"), link);
        }),
        ("folder", |target| {
            swap(&target.join("debug/deps"), |path| {
                fs::create_dir(path).unwrap();
                new(path.join("lib"));
            });
        }),
        ("moved", |target| {
            swap(target, |path| {
                fs::create_dir(path).unwrap();
                new(path.join("CACHEDIR.TAG"));
            });
        }),
        ("moved above", |target| {
            swap(target.parent().unwrap(), |path| {
                fs::create_dir_all(path.join("target")).unwrap();
                new(path.join("target/CACHEDIR.TAG"));
            });
        }),
    ];

    /// Every file in here that somebody made during the deletion.
    fn news(folder: &Path) -> usize {
        let all = kept(folder, &[]);
        let is_new = |(_, _, contents): &&(u32, i64, Vec<u8>)| contents == NEW.as_bytes();
        all.values().filter(is_new).count()
    }

    #[test]
    fn what_somebody_does_during_the_deletion_is_never_undone() {
        let work: Vec<_> = (0..ACTS.len())
            .flat_map(|act| (1..=9).map(move |at| (act, at)))
            .collect();
        each(&work, |&(act, at)| {
            let ((name, act), (world, target)) = (ACTS[act], start());
            let home = world.path("private");
            let outside = kept(&home.join("outside"), &[]);
            let mut made = 0;
            let done = disturbed(&world, &target, at, || {
                act(&target);
                made = news(&home);
            });
            let done = done.unwrap_or_else(|| panic!("nothing has the number {at}"));
            let (state, error) = ended(&done);
            println!("{name} {at}: {state:?} {error}");
            assert_eq!(kept(&home.join("outside"), &[]), outside, "{name} {at}");
            assert_eq!(news(&home), made, "{name} {at}");
            // Before it looks what is in there.
            if (name, at) == ("folder", 1) {
                assert!(error.contains("another folder came in"), "{error}");
            }
            // It is only done if nothing is left of it, wherever it is now.
            match state {
                StepState::Done => assert!(!target.exists() && made == 0, "{name} {at}"),
                StepState::Failed => assert!(error.contains("so Fleet stopped"), "{error}"),
                // Linux cannot find it at another place.
                StepState::Unknown if cfg!(target_os = "linux") => {
                    assert!(
                        error.contains("a folder was moved, so Fleet stopped"),
                        "{error}"
                    );
                    assert!(error.contains("it is not at its path any more"), "{error}");
                }
                other => panic!("{name} {at}: {other:?} {error}"),
            }
        });
    }

    fn last_run(world: &World) -> String {
        let plans = world.store().list("operations/plans").unwrap();
        plans[0].strip_suffix(".json").unwrap().to_owned()
    }

    #[test]
    fn after_a_crash_at_any_point_the_same_command_does_the_rest() {
        let numbers: Vec<usize> = (1..=70).collect();
        let killed = std::sync::Mutex::new((0, 0));
        each(&numbers, |&at| {
            let (world, target) = start();
            let home = world.path("private");
            let before = kept(&home, &[&target]);
            let all = kept(&target, &[]).len();
            assert_eq!(marks(&world, &["--refresh"]).0.len(), 1);
            let mark = || marks(&world, &[]).0[0].1;
            let kill = [("FLEET_CRASH_AT", at.to_string())];
            let done = quickly(command(&world, &target), &kill).end();
            let left = kept(&home, &[]).len() - before.len();
            if done.signal.is_none() {
                assert_eq!((report(&done).outcome, left), (Outcome::Done, 0));
                return;
            }
            let mut count = killed.lock().unwrap();
            count.0 += 1;
            count.1 += usize::from((1..all).contains(&left));
            drop(count);

            let store = world.store();
            let is_begun = !store.list("operations/plans").unwrap().is_empty();
            if is_begun {
                // It never says more than what was written down before the crash.
                let first = mark();
                assert!(first != Some(SinceState::Gone) || left == 0, "{at}");
                assert!(first.is_some() || left == all, "{at}");
                let out = world.fleet(&["reconcile", &last_run(&world), "--json"]);
                let report: OperationReport = decode(&out.stdout).unwrap();
                let states = report.course.iter().flat_map(|course| &course.steps);
                for step in states {
                    let error = step.error.as_ref().map(|error| error.to_string());
                    match step.state {
                        StepState::Done => assert_eq!(left, 0),
                        StepState::Failed => {
                            assert!(left > 0);
                            assert!(error.unwrap().contains("the same command does the rest"));
                        }
                        StepState::Blocked | StepState::Waiting => assert_eq!(left, all),
                        StepState::Unknown if cfg!(target_os = "linux") => {
                            assert_eq!(left, 0);
                            assert!(error.unwrap().contains("deleted or moved"));
                        }
                        other => panic!("{at}: {other:?} {error:?}"),
                    }
                    let expected = match step.state {
                        StepState::Done => Some(SinceState::Gone),
                        StepState::Blocked | StepState::Waiting => None,
                        _ => Some(SinceState::Unknown),
                    };
                    assert_eq!(mark(), expected, "{at}");
                }
            }
            if left > 0 {
                let again = cleaned(&world, &[&target]);
                match decode::<OperationReport>(&again.stdout) {
                    Ok(report) => assert_eq!(report.outcome, Outcome::Done),
                    // Too little to know what it was, and it says so.
                    Err(_) => {
                        let plan: Proposal = decode(&again.stdout).unwrap();
                        let error = plan.refused[0].error.to_string();
                        assert!(left <= 2 && error.contains("almost nothing"), "{error}");
                        fs::remove_dir_all(&target).unwrap();
                    }
                }
            }
            assert_eq!(kept(&home, &[]), before, "{at}");
        });
        // The numbers go on until after the end, and enough of them are in the middle.
        let (killed, halfway) = *killed.lock().unwrap();
        println!("{killed} killed, of which {halfway} halfway");
        assert!(killed < numbers.len() && halfway >= 5);
    }

    /// That Fleet deleted it is only written down after somebody made it again.
    #[test]
    fn a_folder_that_was_made_again_before_reconcile_is_not_gone() {
        for at in 1.. {
            let (world, target) = start();
            marks(&world, &["--refresh"]);
            let kill = [("FLEET_CRASH_AT", at.to_string())];
            let done = quickly(command(&world, &target), &kill).end();
            assert!(done.signal.is_some(), "it never stopped with nothing left");
            if target.exists() {
                continue;
            }
            built(target.parent().unwrap());
            age(&target);
            let mark = |args: &[&str]| marks(&world, args).0[0].1;
            // A step that did not end can still do something.
            assert_eq!(mark(&["--refresh"]), Some(SinceState::Unknown));
            world.fleet(&["reconcile", &last_run(&world), "--json"]);
            let expected = match cfg!(target_os = "linux") {
                // It cannot tell what became of the first one.
                true => SinceState::Unknown,
                false => SinceState::Changed,
            };
            assert_eq!(mark(&[]), Some(expected));
            assert!(target.exists());
            assert_eq!(mark(&["--refresh"]), None);
            return;
        }
    }

    /// Nearly all of these is in the folders by which Fleet knows them.
    #[test]
    fn a_cache_that_is_known_by_its_folders_can_be_finished_too() {
        let caches: [(&str, [&str; 2]); 3] = [
            (".npm/_cacache", ["content-v2", "index-v5"]),
            (".cargo/registry", ["cache", "index"]),
            ("code/.pnpm-store", ["v10/files", "v10/index"]),
        ];
        let work: Vec<_> = (0..caches.len())
            .flat_map(|cache| (40..=84).step_by(4).map(move |at| (cache, at)))
            .collect();
        let halfway = std::sync::atomic::AtomicUsize::new(0);
        each(&work, |&(cache, at)| {
            let (place, folders) = caches[cache];
            let world = World::new();
            let home = world.path("private");
            let cache = home.join(place);
            for number in 0..20 {
                write(
                    &cache.join(folders[number % 2]).join(format!("{number}/a")),
                    9,
                );
            }
            age(&cache);
            let kill = [("FLEET_CRASH_AT", at.to_string())];
            let done = quickly(command(&world, &cache), &kill).end();
            if done.signal.is_none() {
                assert_eq!(report(&done).outcome, Outcome::Done);
                return;
            }
            if !cache.exists() {
                return;
            }
            let left = kept(&cache, &[]).len();
            let again = cleaned(&world, &[&cache]);
            match decode::<OperationReport>(&again.stdout) {
                Ok(report) => {
                    assert_eq!(report.outcome, Outcome::Done, "{place} {at}");
                    halfway.fetch_add(usize::from(left < 40), std::sync::atomic::Ordering::Relaxed);
                }
                Err(_) => {
                    let plan: Proposal = decode(&again.stdout).unwrap();
                    let error = plan.refused[0].error.to_string();
                    let is_end = left <= 2 && error.contains("almost nothing");
                    assert!(is_end, "{place} {at}: {left} left, {error}");
                }
            }
        });
        assert!(halfway.into_inner() >= 15);
    }

    /// Fleet has the folder open, and the disk comes over it.
    #[test]
    fn a_disk_that_is_mounted_during_the_deletion_stops_it() {
        let numbers: Vec<usize> = (1..=9).collect();
        let over_open = std::sync::atomic::AtomicUsize::new(0);
        each(&numbers, |&at| {
            let (world, target) = start();
            let place = target.join("debug/deps");
            let mut image = None;
            let done = disturbed(&world, &target, at, || {
                if place.exists() {
                    image = Some(Image::new(&world, &place));
                    write(&place.join("photo"), 10);
                }
            });
            let (state, error) = ended(&done.unwrap());
            println!("{at}: {state:?} {error}");
            if image.is_some() {
                assert_eq!(state, StepState::Failed, "{at}");
                assert!(place.join("photo").exists(), "{at}");
            }
            if error.contains("another disk was mounted") {
                over_open.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
        // Linux still sees what is below it, and finds the disk when that is empty.
        assert_eq!(over_open.into_inner() > 0, cfg!(target_os = "macos"));
    }

    /// The last look at the mounts is directly before the first thing goes.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_second_place_that_comes_just_before_the_deletion_stops_it() {
        let pauses = || [("FLEET_PAUSE_AT", "1-".to_owned())];
        let (world, target) = start();
        let terminal = quickly(command(&world, &target), &pauses());
        let mut before = 0;
        while terminal.pause().unwrap() != POINT {
            before += 1;
            terminal.answer("\n");
        }
        drop(terminal);

        let (world, target) = start();
        let place = world.path("private/place");
        fs::create_dir(&place).unwrap();
        let all = kept(&target, &[]);
        let terminal = quickly(command(&world, &target), &pauses());
        for at in 1..=before {
            assert_ne!(terminal.pause().unwrap(), POINT);
            if at < before {
                terminal.answer("\n");
            }
        }
        let _bind = Image::bind(target.parent().unwrap(), &place);
        terminal.answer("\n");
        while terminal.pause().is_some() {
            terminal.answer("\n");
        }
        let (state, error) = ended(&terminal.end());
        assert_eq!(state, StepState::Failed, "{error}");
        assert!(error.contains("it is also mounted at"), "{error}");
        assert_eq!(kept(&target, &[]), all);
    }

    /// A project on a disk of its own, where nobody else can take a number that is free.
    #[cfg(target_os = "linux")]
    fn alone() -> (World, Image, PathBuf) {
        let world = World::new();
        let at = world.path("private/disk");
        fs::create_dir(&at).unwrap();
        let image = Image::new(&world, &at);
        let target = with_ways_out(&at);
        (world, image, target)
    }

    /// ext4 gives the number of what is gone to what comes next.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_folder_with_an_old_number_stays() {
        let numbers: Vec<usize> = (1..=9).collect();
        let same = std::sync::atomic::AtomicUsize::new(0);
        each(&numbers, |&at| {
            let (world, _image, target) = alone();
            let deps = target.join("debug/deps");
            let is_there = std::cell::Cell::new(false);
            let done = disturbed(&world, &target, at, || {
                let Ok(before) = deps.metadata() else { return };
                fs::remove_dir_all(&deps).unwrap();
                // Next to it, because ext4 keeps what is in one folder together.
                let others: Vec<_> = (0..500)
                    .map(|number| target.join(format!("debug/{number}")))
                    .collect();
                for new in &others {
                    fs::create_dir(new).unwrap();
                    if new.metadata().unwrap().ino() == before.ino() {
                        same.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        fs::rename(new, &deps).unwrap();
                        break;
                    }
                }
                for new in &others {
                    let _ = fs::remove_dir(new);
                }
                // Fleet can still have the old one open, and then its number is not free.
                fs::create_dir_all(&deps).unwrap();
                new(deps.join("lib"));
                is_there.set(true);
            });
            let (state, error) = ended(&done.unwrap());
            println!("{at}: {state:?} {error}");
            if is_there.get() {
                assert_eq!(state, StepState::Failed, "{at}: {error}");
                assert_eq!(fs::read(deps.join("lib")).unwrap(), NEW.as_bytes());
            }
        });
        assert!(same.into_inner() > 0, "no number was used again");
    }

    /// The same with a file of two names. Nobody wrote in the old one or the new one after
    /// it was made, so of each the two moments are the same.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_file_with_an_old_number_stays() {
        let numbers: Vec<usize> = (1..=11).collect();
        let same = std::sync::atomic::AtomicUsize::new(0);
        each(&numbers, |&at| {
            let (world, _image, target) = alone();
            let names = ["debug/deps/pair", "debug/pair"].map(|name| target.join(name));
            let make = |[one, two]: &[PathBuf; 2]| {
                fs::File::create(one).unwrap();
                fs::hard_link(one, two).unwrap();
            };
            make(&names);
            let is_there = std::cell::Cell::new(false);
            let done = disturbed(&world, &target, at, || {
                // Later one of the names is gone, and then it was not this one that came.
                let Ok(before) = names[0].metadata() else {
                    return;
                };
                if before.nlink() != 2 {
                    return;
                }
                for name in &names {
                    fs::remove_file(name).unwrap();
                }
                let others: Vec<_> = (0..500)
                    .map(|number| target.join(format!("debug/{number}")))
                    .collect();
                for new in &others {
                    fs::File::create(new).unwrap();
                    if new.metadata().unwrap().ino() == before.ino() {
                        same.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        for name in &names {
                            fs::hard_link(new, name).unwrap();
                        }
                        break;
                    }
                }
                for new in &others {
                    let _ = fs::remove_file(new);
                }
                // Fleet can still have the old one open, and then its number is not free.
                if !names[0].exists() {
                    make(&names);
                }
                is_there.set(true);
            });
            let (state, error) = ended(&done.unwrap());
            println!("{at}: {state:?} {error}");
            if is_there.get() {
                assert_eq!(state, StepState::Failed, "{at}: {error}");
                assert!(names.iter().all(|name| name.exists()), "{at}: {error}");
            }
        });
        assert!(same.into_inner() > 0, "no number was used again");
    }

    #[test]
    fn what_a_disk_that_is_gone_had_is_unknown_until_it_is_back() {
        let world = World::new();
        let at = world.path("private/disk");
        fs::create_dir(&at).unwrap();
        let image = Image::new(&world, &at);
        let target = built(&at.join("app"));
        let terminal = quickly(
            command(&world, &target),
            &[("FLEET_PAUSE_AT", "1-".to_owned())],
        );
        let mut reached = 0;
        while reached < 3 {
            reached += usize::from(terminal.pause().unwrap() == POINT);
            if reached < 3 {
                terminal.answer("\n");
            }
        }
        // Dropped before its answer, so it is killed there.
        drop(terminal);
        let run = last_run(&world);
        let state = || {
            let out = world.fleet(&["reconcile", &run, "--json"]);
            let report: OperationReport = decode(&out.stdout).unwrap();
            let step = &report.course.unwrap().steps[0];
            let error = step.error.as_ref().map(|error| error.to_string());
            (step.state, error.unwrap_or_default())
        };
        drop(image);
        let (now, error) = state();
        assert_eq!(now, StepState::Unknown, "{error}");
        assert!(error.contains("not connected now"), "{error}");
        // Another number, and still the same disk.
        let _image = Image::attach(&world, &at);
        assert_eq!(state().0, StepState::Failed);
        let done = report(&cleaned(&world, &[&target]));
        assert_eq!(done.outcome, Outcome::Done);
        assert_eq!(done.can_be_partial, Some(vec![false]));
        assert!(!target.exists() && at.join("app/Cargo.toml").exists());
    }

    /// The program on the other computer is killed, not the connection.
    #[test]
    fn a_worker_that_is_killed_halfway_leaves_what_can_be_finished() {
        let two = two();
        two.pair();
        let target = built(&two.laptop.path("private/code/app"));
        let home = two.laptop.path("private");
        let (before, all) = (kept(&home, &[&target]), kept(&target, &[]).len());
        let args = clean(&[&target], &["--target", "laptop", "--json"]);
        let left = || kept(&home, &[]).len() - before.len();
        let mut at = 10;
        while left() == all {
            two.serve(&[("FLEET_CRASH_AT", at.to_string())]);
            let done = two.typed(&two.desk, &args, "yes\n");
            assert_ne!(done.exit, Some(0), "{}", done.text());
            at += 1;
        }
        assert!(left() > 0);
        two.serve(&[]);
        let sent = two.desk.store().list("operations/sent").unwrap();
        let open = open_runs(&two);
        assert_eq!(open.len(), sent.len());
        let mut states = Vec::new();
        for run in &open {
            let out = two.fleet(&two.desk, &["reconcile", run.as_str(), "--json"]);
            let report: OperationReport = decode(&out.stdout).unwrap();
            // The computer there does not send this. It is worked out here.
            let is_partial = report.can_be_partial.map(|all| all[0]);
            let state = report.course.map(|course| course.steps[0].state);
            assert_eq!(is_partial, state.map(|state| state == StepState::Failed));
            states.extend(state);
        }
        assert!(states.contains(&StepState::Failed), "{states:?}");
        assert!(!states.contains(&StepState::Done), "{states:?}");
        assert_eq!(open_runs(&two), []);
        let done = two.typed(&two.desk, &args, "yes\n");
        assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
        assert_eq!(kept(&home, &[]), before);
    }
}
