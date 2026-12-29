//! `fleet disk`: where the space goes, also on another computer. Every number is
//! compared with one that this file counts in another way.

#[allow(dead_code)]
#[path = "support/did.rs"]
mod did;
#[cfg(target_os = "macos")]
#[path = "support/image.rs"]
mod image;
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

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use did::did;
use fleet::contract::decode;
use fleet::disk::{Ask, Branch, Category, Disk, Scan, Suggestion, Suggestions, Total, WayBack};
use fleet::error::{Error, ErrorCode};
use fleet::look::{PACE, Question, answer};
use fleet::measure::clock;
use fleet::model::{SinceState, SourceState, StepState};
use fleet::worker::Request;
#[cfg(target_os = "macos")]
use image::Image;
use route::{Two, perform, replace_fleet, run, test_program};
use rustix::fs::{FlockOperation, flock};
use rustix::process::{Pid, Signal, kill_process};
use talk::*;
use terminal::Terminal;
use world::*;

const HOME: &str = "private/fleet/disk/home.json";

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

/// A file of which the blocks are really there.
fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = File::create(path).unwrap();
    file.write_all(&vec![7; bytes]).unwrap();
    file.sync_all().unwrap();
}

fn seen(world: &World, args: &[&str]) -> Disk {
    let out = world.fleet(&[&["disk", "--json"], args].concat());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    decode(&out.stdout).unwrap()
}

/// Scans one folder.
fn scanned(world: &World, path: &Path) -> Disk {
    seen(world, &["--refresh", "--path", path.to_str().unwrap()])
}

fn scan(disk: &Disk) -> &Scan {
    disk.scan.as_ref().unwrap().data().unwrap()
}

/// For where `scan` is the name of a result.
fn scan_of(disk: &Disk) -> &Scan {
    scan(disk)
}

/// The same count with `lstat` for each name, one by one.
fn counted(path: &Path) -> Total {
    fn add(path: &Path, total: &mut Total, known: &mut BTreeSet<u64>) {
        let data = path.symlink_metadata().unwrap();
        if !data.is_dir() {
            if known.insert(data.ino()) {
                total.files += 1;
                total.disk_bytes += data.blocks() * 512;
                total.apparent_bytes += data.size();
            }
            return;
        }
        total.folders += 1;
        total.disk_bytes += data.blocks() * 512;
        for one in fs::read_dir(path).unwrap() {
            add(&one.unwrap().path(), total, known);
        }
    }
    let mut total = Total::default();
    add(path, &mut total, &mut BTreeSet::new());
    total
}

/// What `du` says, in KiB.
fn du(path: &Path) -> u64 {
    let out = run("/usr/bin/du", &["-skx", path.to_str().unwrap()]);
    let text = String::from_utf8(out).unwrap();
    text.split_whitespace().next().unwrap().parse().unwrap()
}

/// Everything except what only Fleet knows.
fn is_the_same(total: Total, expected: Total) {
    let shared_bytes = expected.shared_bytes;
    assert_eq!(
        Total {
            shared_bytes,
            ..total
        },
        expected
    );
}

/// In every folder, the parts are the whole.
fn adds_up(branch: &Branch) {
    let parts: u64 = branch.largest.iter().map(|one| one.total.disk_bytes).sum();
    assert_eq!(parts + branch.rest_disk_bytes, branch.total.disk_bytes);
    branch.largest.iter().for_each(adds_up);
}

/// Links inside and between folders, a file with holes, a link to somewhere else
/// and names that nobody expects.
fn tree(world: &World) -> PathBuf {
    let top = world.path("tree");
    write(&top.join("a/one"), 3_000_000);
    write(&top.join("a/small"), 10);
    fs::hard_link(top.join("a/one"), top.join("a/again")).unwrap();
    write(&top.join("b/deep/er/two"), 1_000_000);
    fs::hard_link(top.join("a/one"), top.join("b/other")).unwrap();
    write(&top.join("names/a\n\u{1b}[2J"), 5000);
    write(&top.join("names").join("é".repeat(100)), 6000);
    fs::create_dir(top.join("empty")).unwrap();

    let holes = File::create(top.join("holes")).unwrap();
    holes.set_len(1 << 30).unwrap();
    holes.sync_all().unwrap();

    // Its blocks count, and its length is not the length of the file.
    if cfg!(target_os = "macos") {
        fs::write(top.join("a/small/..namedfork/rsrc"), vec![7; 200_000]).unwrap();
    }

    write(&world.path("outside/large"), 9_000_000);
    symlink(world.path("outside"), top.join("b/away")).unwrap();
    symlink(top.join("a"), top.join("b/inside")).unwrap();
    symlink(world.path("nowhere"), top.join("b/broken")).unwrap();
    top
}

#[test]
fn it_counts_the_same_as_two_other_ways() {
    let world = World::new();
    let top = tree(&world);
    let disk = scanned(&world, &top);
    let scan = scan(&disk);
    is_the_same(scan.all, counted(&top));
    assert_eq!(scan.all.disk_bytes.div_ceil(1024), du(&top));
    assert!(scan.all.apparent_bytes > 1 << 30);
    assert!(scan.all.disk_bytes < 6_000_000);
    assert_eq!(disk.scan.as_ref().unwrap().state(), SourceState::Complete);
    assert!(scan.unread.paths.is_empty() && scan.mount_points.paths.is_empty());

    let [root] = &scan.roots[..] else {
        panic!("{scan:?}");
    };
    assert_eq!(root.name, top.to_str().unwrap());
    assert_eq!(root.total, scan.all);
    adds_up(root);
    // The file with three names is in one of the two folders, and only there.
    let of = |name: &str| root.largest.iter().find(|one| one.name == name);
    let sizes = ["a", "b"].map(|name| of(name).map_or(0, |one| one.total.disk_bytes));
    assert!(sizes[0] + sizes[1] < 5_000_000, "{sizes:?}");

    // The largest files, and the one of three names once.
    let files: Vec<_> = scan.largest_files.iter().map(|file| &file.path).collect();
    assert_eq!(files.len(), 5, "{files:?}");
    let one = scan.largest_files[0].clone();
    let data = fs::metadata(top.join("a/one")).unwrap();
    assert!(
        ["one", "again", "other"]
            .iter()
            .any(|name| one.path.ends_with(name))
    );
    assert_eq!(one.disk_bytes, data.blocks() * 512);
    assert_eq!(one.changed_at_ms / 1000, data.mtime() as u64);
    assert!(files[1].ends_with("b/deep/er/two"));
}

#[test]
fn a_folder_that_was_named_twice_or_through_a_link_counts_once() {
    let world = World::new();
    let top = tree(&world);
    let paths = [top.clone(), top.join("a"), top.join("b/inside")];
    let paths = paths.map(|path| path.to_str().unwrap().to_owned());
    let args = paths.each_ref().map(|path| ["--path", &**path]).concat();
    let disk = seen(&world, &[&["--refresh"], &*args].concat());
    is_the_same(scan(&disk).all, counted(&top));
    assert_eq!(scan(&disk).roots.len(), 1);

    // Two that are apart. A file with a name in each counts once in all of it.
    let parts = [
        "--path",
        &paths[1],
        "--path",
        top.join("b").to_str().unwrap(),
    ]
    .map(String::from);
    let parts = parts.each_ref().map(|part| &**part);
    let disk = seen(&world, &[&["--refresh"], &parts[..]].concat());
    let scan = scan(&disk);
    assert_eq!(scan.roots.len(), 2);
    let sum: u64 = scan.roots.iter().map(|root| root.total.disk_bytes).sum();
    assert_eq!(sum, scan.all.disk_bytes);
    assert!(sum < 5_000_000, "{sum}");
}

#[test]
fn without_a_path_it_is_the_home_folder_and_its_projects() {
    let world = World::new();
    write(&world.path("private/notes"), 100_000);
    write(&world.path("other-disk/code/file"), 200_000);
    symlink(world.path("other-disk"), world.path("private/Projects")).unwrap();
    let before = clock();
    let disk = seen(&world, &["--refresh"]);
    let names: Vec<_> = scan(&disk).roots.iter().map(|root| &*root.name).collect();
    let expected = [world.path("other-disk"), world.path("private")];
    assert_eq!(
        names,
        expected.each_ref().map(|path| path.to_str().unwrap())
    );
    let source = disk.scan.as_ref().unwrap();
    assert!((before..=disk.now_ms).contains(&source.read_at_ms()));
}

/// Such as an external disk that is not connected now.
#[test]
fn projects_that_cannot_be_found_are_told() {
    let world = World::new();
    write(&world.path("private/notes"), 100_000);
    let link = world.path("private/Projects");
    symlink(world.path("other-disk/code"), &link).unwrap();
    let disk = seen(&world, &["--refresh"]);
    let source = disk.scan.as_ref().unwrap();
    assert_eq!(source.state(), SourceState::Partial);
    assert_eq!(source.problems()[0].error.code, ErrorCode::MissingFile);
    let scan = source.data().unwrap();
    assert!(scan.all.is_at_least);
    assert_eq!(scan.unread.paths, [link.to_str().unwrap()]);
    let (text, _) = world.both(&["disk"]);
    for expected in [
        "\nNOT EVERYTHING COULD BE READ. ",
        "\nTogether ≥ ",
        "/other-disk/code\" counts, because it cannot be read now; is its disk connected?",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
}

#[test]
fn a_folder_that_may_not_be_read_makes_everything_above_it_at_least() {
    let world = World::new();
    let top = world.path("tree");
    write(&top.join("open/file"), 1_000_000);
    write(&top.join("closed/in/secret"), 1_000_000);
    chmod(&top.join("closed/in"), 0o000);
    let disk = scanned(&world, &top);
    let args = ["disk", "--path", top.to_str().unwrap()];
    let (text, _) = world.both(&args);
    chmod(&top.join("closed/in"), 0o755);

    let source = disk.scan.as_ref().unwrap();
    assert_eq!(source.state(), SourceState::Partial);
    let [problem] = source.problems() else {
        panic!("{source:?}");
    };
    assert_eq!(
        (problem.error.code, problem.count),
        (ErrorCode::Unreadable, 1)
    );
    let scan = scan(&disk);
    let closed = top.join("closed/in").to_str().unwrap().to_owned();
    assert_eq!(scan.unread.paths, std::slice::from_ref(&closed));
    assert!(scan.all.is_at_least && scan.roots[0].total.is_at_least);
    let open = scan.roots[0].largest.iter().find(|one| one.name == "open");
    assert!(!open.unwrap().total.is_at_least);
    assert_eq!((scan.all.files, scan.all.folders), (1, 4));
    assert!(
        text.contains("Together ≥ ") && text.contains(&closed),
        "{text}"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn a_clone_counts_in_full_and_is_told_as_shared() {
    let world = World::new();
    let top = world.path("tree");
    write(&top.join("a/one"), 1 << 20);
    let [from, to] = ["a/one", "b"].map(|name| top.join(name).to_str().unwrap().to_owned());
    run("/bin/cp", &["-c", &from, &to]);
    write(&top.join("alone"), 1 << 20);
    let all = scan(&scanned(&world, &top)).all;
    is_the_same(all, counted(&top));
    assert_eq!(all.shared_bytes, Some(2 << 20));
    // What was changed after that is not shared any more.
    let mut clone = File::options().write(true).open(&to).unwrap();
    clone.write_all(&[1; 4096]).unwrap();
    clone.sync_all().unwrap();
    let all = scan(&scanned(&world, &top)).all;
    let shared = all.shared_bytes.unwrap();
    assert!(((2 << 20) - 200_000..2 << 20).contains(&shared), "{shared}");
}

#[cfg(target_os = "linux")]
#[test]
fn nobody_knows_what_is_shared_on_linux() {
    let world = World::new();
    let disk = scanned(&world, &tree(&world));
    assert_eq!(scan(&disk).all.shared_bytes, None);
    let args = ["disk", "--path", world.path("tree").to_str().unwrap()].map(String::from);
    let (text, _) = world.both(&args.each_ref().map(|arg| &**arg));
    assert!(text.contains("does not tell whether files share"), "{text}");
}

#[cfg(target_os = "macos")]
#[test]
fn another_disk_is_told_and_left_out() {
    let world = World::new();
    let top = world.path("tree");
    write(&top.join("file"), 100_000);
    let at = top.join("in/disk");
    fs::create_dir_all(&at).unwrap();
    let expected = counted(&top);
    let image = Image::new(&world, &at);
    write(&at.join("large"), 3_000_000);

    let disk = scanned(&world, &top);
    let seen = scan(&disk);
    assert_eq!(seen.mount_points.paths, [at.to_str().unwrap()]);
    // Only the folder that it covers is not there.
    assert_eq!(seen.all.disk_bytes, expected.disk_bytes);
    assert_eq!(seen.all.folders, expected.folders - 1);
    assert_eq!(seen.all.disk_bytes.div_ceil(1024), du(&top));

    // Who names it gets it. It is hidden for people, so it is not one of the disks.
    let volumes = disk.volumes.data().unwrap();
    assert!(volumes.iter().all(|one| Path::new(&one.path) != at));
    let inside = scanned(&world, &at);
    assert!(scan(&inside).all.disk_bytes >= 3_000_000);

    // The same for who asks about one folder.
    let home = world.path("private");
    let ask =
        |path: &Path| fleet::disk::contents(path.to_str().unwrap(), Some(&home), &mut |_| Ok(()));
    let (whole, problems) = ask(&top).unwrap();
    assert!(whole.is_whole && problems.is_empty());
    assert_eq!(whole.total.disk_bytes, expected.disk_bytes);
    assert_eq!(whole.mount_points.paths, [at.to_str().unwrap()]);
    assert!(whole.newest_ms.abs_diff(clock()) < 60_000);
    drop(image);

    // With another disk in it, it cannot go as a whole.
    packages(&world.path("work"));
    let inside = world.path("work/node_modules/a/disk");
    fs::create_dir(&inside).unwrap();
    let work = || scanned(&world, &world.path("work"));
    assert_eq!(scan_of(&work()).suggestions.largest.len(), 1);
    fs::remove_file(world.path("disk.dmg")).unwrap();
    let image = Image::new(&world, &inside);
    let disk = work();
    assert!(scan_of(&disk).suggestions.largest.is_empty());
    assert_eq!(scan_of(&disk).caches.largest.len(), 1);
    assert_eq!(scan_of(&disk).mount_points.paths.len(), 1);
    drop(image);
}

#[test]
fn it_shows_the_real_disk_as_the_system_does() {
    let world = World::new();
    let disk = seen(&world, &[]);
    assert_eq!(disk.scan, None);
    let volumes = disk.volumes.data().unwrap();
    let root = volumes.iter().find(|one| one.path == "/").unwrap();
    let out = run("/bin/df", &["-kP", "/"]);
    let out = String::from_utf8(out).unwrap();
    let line = out.lines().nth(1).unwrap();
    let total: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert_eq!(root.total_bytes / 1024, total);
    assert_eq!(root.used_bytes, root.total_bytes - root.free_bytes);
    // Nothing was made only to look.
    assert!(!world.root().exists());
    let (text, _) = world.both(&["disk"]);
    assert!(
        text.contains(" free of ") && text.contains("--refresh"),
        "{text}"
    );
}

#[test]
fn the_result_is_stored_for_each_choice_and_shown_with_its_age() {
    let world = World::new();
    let top = tree(&world);
    let first = seen(&world, &["--refresh"]);
    assert_eq!(seen(&world, &[]).scan, first.scan);
    let mode = |path: &str| fs::metadata(world.path(path)).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(HOME), mode("private/fleet/disk")), (0o600, 0o700));

    // Another folder has its own result.
    let path = top.to_str().unwrap();
    assert_eq!(seen(&world, &["--path", path]).scan, None);
    let other = scanned(&world, &top);
    assert_eq!(
        seen(&world, &["--path", &format!("{path}/")]).scan,
        other.scan
    );
    assert_eq!(seen(&world, &[]).scan, first.scan);

    // It can be from the current folder, but not for another computer.
    let mut command = world.command(&["disk", "--json", "--path", "tree"]);
    let out = command.current_dir(world.path("")).output().unwrap();
    assert_eq!(decode::<Disk>(&out.stdout).unwrap().scan, other.scan);
    let (text, _) = world.both(&["disk", "--path", path]);
    assert!(
        text.contains("\nScanned just now, in 1 s\n") || text.contains("ago, in"),
        "{text}"
    );
    assert!(!text.contains("\u{1b}"), "{text}");

    // Only a few of those are kept, and the home folder always.
    for n in 0..7 {
        write(&world.path(&format!("more/{n}/file")), 10);
        scanned(&world, &world.path(&format!("more/{n}")));
    }
    let kept = fs::read_dir(world.root().join("disk")).unwrap().count();
    assert_eq!(kept, 6);
    assert_eq!(seen(&world, &[]).scan, first.scan);
    assert_eq!(seen(&world, &["--path", path]).scan, None);
}

#[test]
fn a_damaged_result_is_an_error_until_the_next_scan() {
    let world = World::new();
    seen(&world, &["--refresh"]);
    fs::write(world.path(HOME), "{").unwrap();
    let (text, json) = world.both(&["disk"]);
    assert_eq!(json.status.code(), Some(1));
    let disk: Disk = decode(&json.stdout).unwrap();
    assert_eq!(disk.scan.unwrap().state(), SourceState::Failed);
    assert!(disk.volumes.data().is_some());
    assert!(text.contains("--refresh replaces it"), "{text}");
    let replaced = seen(&world, &["--refresh"]).scan.unwrap();
    let why = replaced.problems()[0].error.to_string();
    assert!(why.contains("damaged, and this one replaced it"), "{why}");
    assert_eq!(
        seen(&world, &[]).scan.unwrap().state(),
        SourceState::Complete
    );
}

#[test]
fn a_result_of_a_newer_fleet_is_never_removed() {
    let world = World::new();
    let paths = (0..8).map(|n| world.path(&format!("more/{n}")));
    let paths: Vec<_> = paths.collect();
    let folder = world.root().join("disk");
    let files = || {
        let files = fs::read_dir(&folder).unwrap();
        files.map(|file| file.unwrap().path()).collect::<Vec<_>>()
    };
    write(&paths[0].join("file"), 10);
    scanned(&world, &paths[0]);
    let [first] = &files()[..] else { panic!() };
    let newer = fs::read_to_string(first).unwrap();
    let newer = newer.replace(r#""major":1"#, r#""major":2"#);
    fs::write(first, &newer).unwrap();
    // The same folder again, and more others than are kept.
    let again = scanned(&world, &paths[0]).scan.unwrap();
    let problem = &again.problems()[0].error;
    assert_eq!(problem.code, ErrorCode::UnsupportedVersion);
    assert!(problem.to_string().contains("not stored"), "{problem}");
    for path in &paths[1..] {
        write(&path.join("file"), 10);
        scanned(&world, path);
    }
    assert_eq!(fs::read_to_string(first).unwrap(), newer);
    assert_eq!(files().len(), 6);
}

#[test]
fn what_cannot_be_scanned_is_an_error() {
    let world = World::new();
    let nowhere = world.path("nowhere").to_str().unwrap().to_owned();
    let file = world.path("fleet.toml").to_str().unwrap().to_owned();
    for (path, code) in [
        (&*nowhere, ErrorCode::MissingFile),
        (&*file, ErrorCode::InvalidValue),
        ("/a/../b", ErrorCode::InvalidValue),
    ] {
        let args = ["disk", "--refresh", "--path", path];
        assert_eq!(world.error(&args).0, code, "{path}");
    }
    assert_eq!(
        world.error(&["disk", "--refresh", "--refresh"]).0,
        ErrorCode::Usage
    );
    let there = ["disk", "--target", "laptop", "--path", "tree"];
    assert_eq!(world.error(&there).0, ErrorCode::InvalidValue);
}

#[test]
fn a_terminal_shows_how_far_it_is_and_a_program_gets_only_json() {
    let world = World::new();
    seen(&world, &["--refresh"]);
    for json in [true, false] {
        let args: &[&str] = if json {
            &["disk", "--refresh", "--json"]
        } else {
            &["disk", "--refresh"]
        };
        let terminal = Terminal::start(world.command(args));
        terminal.wait();
        let done = terminal.end();
        assert_eq!(done.exit, Some(0), "{done:?}");
        if json {
            assert_eq!(done.screen, "");
            decode::<Disk>(&done.stdout).unwrap();
        } else {
            // Before it found anything there is no number to show.
            assert!(done.screen.starts_with("\r\u{1b}[K"), "{done:?}");
            assert!(done.screen.ends_with("\r\u{1b}[K"), "{done:?}");
        }
    }
}

/// Folders enough to stop in the middle of them, and a first result.
fn large(world: &World) -> Vec<u8> {
    seen(world, &["--refresh"]);
    let before = fs::read(world.path(HOME)).unwrap();
    for n in 0..3000 {
        fs::create_dir_all(world.path(&format!("private/large/{}/{n}", n % 30))).unwrap();
    }
    fs::remove_file(world.root().join(".lock-disk")).unwrap();
    before
}

/// The stored result is still the one from before.
fn is_kept(world: &World, before: &[u8]) {
    let now = fs::read(world.path(HOME)).unwrap();
    assert!(now == before, "there is a new result");
}

/// Ctrl-C, or the closest to it if these tests run where that does nothing, such as
/// behind an `&` in a shell.
fn interrupt() -> Signal {
    let mut shell = Command::new("/bin/sh");
    let ended = shell.args(["-c", "kill -INT $$"]).status().unwrap();
    match ended.signal() {
        Some(_) => Signal::INT,
        None => Signal::TERM,
    }
}

fn signal(pid: u32, signal: Signal) {
    kill_process(Pid::from_raw(pid as i32).unwrap(), signal).unwrap();
}

/// Ends with the test, also if that fails while it is held still.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        // An error if it has ended already.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Holds this process still in the middle of its scan, which is when it has the
/// lock.
fn paused(world: &World, pid: u32, before: &[u8]) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "it never began");
        signal(pid, Signal::CONT);
        std::thread::sleep(Duration::from_millis(1));
        if let Ok(lock) = File::open(world.root().join(".lock-disk")) {
            signal(pid, Signal::STOP);
            std::thread::sleep(Duration::from_millis(50));
            if flock(&lock, FlockOperation::NonBlockingLockExclusive).is_err() {
                break;
            }
        }
    }
    // Longer than it takes until it wants to say how far it is.
    std::thread::sleep(PACE);
    is_kept(world, before);
}

fn ends_soon(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            panic!("it is still there");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_scan_that_is_interrupted_leaves_the_old_result() {
    let world = World::new();
    let before = large(&world);
    let mut command = world.command(&["disk", "--refresh", "--json"]);
    let mut child = Killed(command.stdout(Stdio::piped()).spawn().unwrap());
    paused(&world, child.0.id(), &before);

    // Meanwhile the old one can be read, and nobody else can scan.
    assert!(seen(&world, &[]).scan.is_some());
    assert_eq!(world.error(&["disk", "--refresh"]).0, ErrorCode::Busy);

    signal(child.0.id(), interrupt());
    signal(child.0.id(), Signal::CONT);
    assert!(!ends_soon(&mut child.0).success());
    let mut out = String::new();
    child
        .0
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut out)
        .unwrap();
    assert_eq!(out, "");
    is_kept(&world, &before);
    // And the next one works.
    assert!(scan(&seen(&world, &["--refresh"])).all.folders > 3000);
}

#[test]
fn a_scan_stops_when_nobody_listens() {
    let world = World::new();
    let before = large(&world);
    let (root, home) = (world.root(), world.path("private"));
    let here = fleet::look::Here {
        home: Some(&home),
        ..here(&root)
    };
    let question = Question::Disk(Ask {
        paths: Vec::new(),
        refresh: true,
    });
    // At the first word, and in the middle.
    for most in [0, 1] {
        let mut told = 0;
        let began = Instant::now();
        let result = answer(&question, &here, &mut |_| {
            told += 1;
            match told > most {
                true => Err(Error::new(ErrorCode::NotReachable, "gone")),
                false => Ok(()),
            }
        });
        assert_eq!(result.unwrap_err().code, ErrorCode::NotReachable);
        assert!(began.elapsed() < Duration::from_secs(1));
        is_kept(&world, &before);
    }
}

#[test]
fn a_worker_is_gone_soon_after_its_controller() {
    let world = World::new();
    let before = large(&world);
    let known = paired(&world);
    let mut child = Killed(worker(&world).spawn().unwrap());
    let (mut output, mut input) = (
        child.0.stdout.take().unwrap(),
        child.0.stdin.take().unwrap(),
    );
    let question = Question::Disk(Ask {
        paths: Vec::new(),
        refresh: true,
    });
    opened(&mut input, &mut output, &known);
    input
        .write_all(&request(&Request::Look { question }))
        .unwrap();
    paused(&world, child.0.id(), &before);
    drop((input, output));
    signal(child.0.id(), Signal::CONT);
    ends_soon(&mut child.0);
    is_kept(&world, &before);
}

const THERE: [&str; 5] = ["disk", "--target", "laptop", "--json", "--refresh"];

#[test]
fn another_computer_scans_itself_and_keeps_the_result() {
    let two = Two::new();
    two.pair();
    write(&two.laptop.path("private/large"), 5_000_000);
    let before = two.desk.state();

    let out = two.fleet(&two.desk, &THERE[..4]);
    let disk: Disk = decode(&out.stdout).unwrap();
    assert_eq!(disk.scan, None);

    let done = two.typed(&two.desk, &["disk", "--target", "laptop", "--refresh"], "");
    let text = String::from_utf8(done.stdout).unwrap();
    assert!(done.screen.starts_with("\r\u{1b}[K"), "{:?}", done.screen);
    assert!(text.starts_with("Target: laptop\n"), "{text}");

    // The same result there and from here, and nothing of it here.
    let out = two.fleet(&two.desk, &THERE[..4]);
    let disk: Disk = decode(&out.stdout).unwrap();
    assert_eq!(disk.scan, seen(&two.laptop, &[]).scan);
    let large = &scan(&disk).largest_files[0];
    let expected = two.laptop.path("private/large");
    assert_eq!(large.path, expected.to_str().unwrap());
    assert_eq!(two.desk.state(), before);
}

/// The whole route: the command is killed here in the middle of a scan, and there
/// everything ends.
#[test]
fn killing_the_command_ends_the_scan_on_the_other_computer() {
    let two = Two::new();
    two.pair();
    seen(&two.laptop, &["--refresh"]);
    let before = fs::read(two.laptop.path(HOME)).unwrap();
    // What a new scan would find.
    write(&two.laptop.path("private/new"), 10);
    let folder = two.ssh("");
    let line = format!("export TEST_HELD={}\nTEST_WORKER=held", folder.display());
    let line = format!("{line} exec {} --skip {}", test_program(), folder.display());
    replace_fleet(&two, &line);
    let mut command = two.desk.command(&THERE);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = Killed(command.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(20);
    while !two.ssh("held").exists() {
        assert!(Instant::now() < deadline, "it never began");
        std::thread::sleep(Duration::from_millis(5));
    }
    let busy = two.laptop.error(&["disk", "--refresh"]);
    assert_eq!(busy.0, ErrorCode::Busy);
    signal(child.0.id(), interrupt());
    ends_soon(&mut child.0);
    fs::write(two.ssh("go"), "").unwrap();
    two.is_quiet();
    is_kept(&two.laptop, &before);
}

/// A project with packages that npm installed.
fn packages(at: &Path) {
    write(&at.join("package.json"), 10);
    write(&at.join("package-lock.json"), 10);
    write(&at.join("node_modules/.package-lock.json"), 10);
    write(&at.join("node_modules/a/index.js"), 500_000);
}

/// Projects with what was built and downloaded for them, and a store that shares
/// files with one of those.
fn projects(home: &Path) {
    write(&home.join("code/app/Cargo.toml"), 10);
    write(&home.join("code/app/target/CACHEDIR.TAG"), 10);
    write(&home.join("code/app/target/debug/deps/lib"), 3_000_000);
    write(&home.join("code/app/target/debug/build"), 1_000_000);
    fs::hard_link(
        home.join("code/app/target/debug/build"),
        home.join("code/app/target/debug/again"),
    )
    .unwrap();
    packages(&home.join("code/site"));
    write(&home.join("code/site/node_modules/a/package.json"), 10);
    write(
        &home.join("code/site/node_modules/a/node_modules/b"),
        100_000,
    );
    write(
        &home.join("code/site/node_modules/a/target/CACHEDIR.TAG"),
        10,
    );
    write(&home.join(".local/share/pnpm/store/v10/files/01"), 700_000);
    fs::hard_link(
        home.join(".local/share/pnpm/store/v10/files/01"),
        home.join("code/site/node_modules/linked"),
    )
    .unwrap();
    // Nobody knows who made these.
    write(&home.join("code/notes/target/plan"), 900_000);
    write(&home.join("code/other/Cargo.toml"), 10);
    write(&home.join("code/other/target/plan"), 900_000);
    write(&home.join("code/site/dist/index.js"), 900_000);
    write(&home.join(".cache/thing/data"), 200_000);
}

#[test]
fn it_suggests_what_can_be_made_or_downloaded_again() {
    let world = World::new();
    let home = world.path("private");
    projects(&home);
    let disk = seen(&world, &["--refresh"]);
    let scan = scan(&disk);
    let all = &scan.suggestions;
    let found: Vec<_> = all
        .largest
        .iter()
        .map(|one| (one.category, &*one.path))
        .collect();
    let [target, modules, store] = [
        "code/app/target",
        "code/site/node_modules",
        ".local/share/pnpm/store",
    ]
    .map(|path| home.join(path));
    let expected = [
        (Category::RustTarget, target.to_str().unwrap()),
        (Category::NodeModules, modules.to_str().unwrap()),
        (Category::PnpmStore, store.to_str().unwrap()),
    ];
    assert_eq!(found, expected);
    assert_eq!((all.others, all.others_disk_bytes), (0, 0));

    // Each one is as large as it is on its own, and it says which folder it is.
    for (one, path) in all.largest.iter().zip([&target, &modules, &store]) {
        is_the_same(one.total, counted(path));
        let data = fs::metadata(path).unwrap();
        assert_eq!((one.device, one.inode), (data.dev(), data.ino()));
        assert!(!one.why.is_empty());
        assert!(disk.now_ms - one.changed_at_ms < 60_000);
    }
    // The file that is in both stays if only one of them goes.
    let shared = fs::metadata(modules.join("linked")).unwrap().blocks() * 512;
    let linked: Vec<_> = all
        .largest
        .iter()
        .map(|one| one.linked_elsewhere_bytes)
        .collect();
    assert_eq!(linked, [0, shared, shared]);
    for one in &all.largest {
        let freed = one.total.disk_bytes - one.linked_elsewhere_bytes;
        let is_known = cfg!(target_os = "macos");
        assert_eq!(one.at_least_freed_bytes, is_known.then_some(freed));
    }

    let [cache] = &scan.caches.largest[..] else {
        panic!("{:?}", scan.caches);
    };
    assert_eq!(
        (cache.category, cache.way_back),
        (Category::OtherCache, WayBack::Unknown)
    );
    let (text, _) = world.both(&["disk"]);
    assert!(
        text.contains("\nCan be made or downloaded again\n"),
        "{text}"
    );
    assert!(
        text.contains(", build again") && text.contains(", download again"),
        "{text}"
    );

    // A scan of only a part of a suggestion is no suggestion, and of just that is.
    let inside = scanned(&world, &target.join("debug"));
    assert!(scan_of(&inside).suggestions.largest.is_empty());
    let itself = scanned(&world, &target);
    assert_eq!(scan_of(&itself).suggestions.largest.len(), 1);
}

/// Each of these has all signs of packages or a build, and cannot be made again.
#[test]
fn what_looks_like_it_and_is_part_of_something_else_is_no_suggestion() {
    let world = World::new();
    let home = world.path("private");
    for place in [
        "Applications/Example.app/Contents/Resources/app",
        ".vscode/extensions/example.tool-1.0.0",
        "Library/Application Support/Example",
        "code/with-repository",
        "code/with-bare",
        "code/with-mercurial",
        "code/with-secret",
        "code/real",
        "code/in-repository",
    ] {
        packages(&home.join(place));
    }
    let modules = |name: &str| home.join("code").join(name).join("node_modules");
    write(&modules("with-repository").join("a/b/.git/HEAD"), 10);
    write(&modules("with-bare").join("a/HEAD"), 10);
    fs::create_dir_all(modules("with-bare").join("a/objects")).unwrap();
    fs::create_dir_all(modules("with-bare").join("a/refs")).unwrap();
    write(&modules("with-mercurial").join("a/.hg/requires"), 10);
    // Nobody can tell what is in this one.
    let secret = modules("with-secret").join("a/b");
    fs::create_dir(&secret).unwrap();
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
    // Cargo builds here for a project that nobody can find, and there measurements stay.
    let [lost, measured] = ["builds/lost", "code/measured/target"].map(|path| home.join(path));
    write(&lost.join("CACHEDIR.TAG"), 10);
    write(&lost.join(".rustc_info.json"), 10);
    write(&home.join("code/measured/Cargo.toml"), 10);
    write(&measured.join("CACHEDIR.TAG"), 10);
    write(&measured.join("criterion/first/base"), 10);
    // An empty one is a sign to Git and no repository, and one around it is normal.
    fs::write(modules("real").join("a/.git"), "").unwrap();
    write(&home.join("code/in-repository/.git/HEAD"), 10);
    write(&home.join(".npm/_cacache/index-v5/a"), 10);
    write(&home.join(".npm/_cacache/content-v2/.git/HEAD"), 10);

    let paths = |all: &Suggestions| {
        let paths = all.largest.iter().map(|one| PathBuf::from(&one.path));
        paths.collect::<BTreeSet<_>>()
    };
    let disk = seen(&world, &["--refresh"]);
    assert_eq!(
        paths(&scan(&disk).suggestions),
        BTreeSet::from([modules("real"), modules("in-repository")])
    );
    // The size of these is told, and nothing more.
    let told = &scan(&disk).caches;
    let expected = [
        modules("with-repository"),
        modules("with-bare"),
        modules("with-mercurial"),
        modules("with-secret"),
        home.join(".npm/_cacache"),
        lost,
        measured,
    ];
    assert_eq!(paths(told), BTreeSet::from(expected));
    let is_known = |one: &Suggestion| one.category == Category::OtherCache;
    assert!(told.largest.iter().all(is_known));
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o700)).unwrap();

    // Also if the scan begins inside.
    let inside = scanned(&world, &home.join(".vscode/extensions/example.tool-1.0.0"));
    assert!(scan_of(&inside).suggestions.largest.is_empty());
    // A lock file in the folder above can be of something else.
    fs::rename(
        home.join("code/real/package-lock.json"),
        home.join("code/package-lock.json"),
    )
    .unwrap();
    let real = modules("real");
    let above = scanned(&world, &home.join("code"));
    assert!(!paths(&scan_of(&above).suggestions).contains(&real));
}

/// What it promises about free space is tried on a disk of its own.
#[cfg(target_os = "macos")]
#[test]
fn deleting_a_suggestion_frees_at_least_what_it_says() {
    let world = World::new();
    let at = world.path("disk");
    fs::create_dir(&at).unwrap();
    let image = Image::new(&world, &at);
    let modules = at.join("app/node_modules");
    packages(&at.join("app"));
    write(&modules.join("own"), 3_500_000);
    write(&modules.join("cloned"), 3_000_000);
    write(&modules.join("linked"), 2_000_000);
    fs::hard_link(modules.join("linked"), at.join("name")).unwrap();
    let [from, to] =
        [modules.join("cloned"), at.join("clone")].map(|path| path.to_str().unwrap().to_owned());
    run("/bin/cp", &["-c", &from, &to]);

    let disk = scanned(&world, &at);
    let one = &scan_of(&disk).suggestions.largest[0];
    let freed = one.at_least_freed_bytes.unwrap();
    assert!((4_000_000..4_100_000).contains(&freed), "{freed}");
    assert!(one.total.disk_bytes > 9_000_000);
    assert_eq!(scan_of(&disk).snapshots, Some(0));
    let (text, _) = world.both(&["disk", "--path", at.to_str().unwrap()]);
    let line = text.lines().find(|line| line.contains("download again"));
    let line = line.unwrap();
    assert!(
        line.contains(" becomes free, 2.8 MiB can belong to a clone too"),
        "{line}"
    );

    let free = || {
        run("/bin/sync", &[]);
        let space = rustix::fs::statvfs(&at).unwrap();
        space.f_bavail * space.f_frsize
    };
    let before = free();
    fs::remove_dir_all(&modules).unwrap();
    // The disk needs a moment. The room that it keeps for itself can move a little.
    let deadline = Instant::now() + Duration::from_secs(20);
    while free() < before + freed - 200_000 {
        assert!(Instant::now() < deadline, "{} of {freed}", free() - before);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(free() < before + 6_000_000, "the clone and the link stay");
    drop(image);
}

/// The scan stays as it was, and only says what is not so any more.
#[test]
fn a_folder_that_fleet_deleted_is_marked_and_nothing_is_made_up() {
    let world = World::new();
    let home = world.path("private/work");
    projects(&home);
    let args = ["--path", home.to_str().unwrap()];
    let before = scanned(&world, &home);
    let sum = scan(&before).changes_since_scan.clone().unwrap();
    assert_eq!((sum.is_changed, sum.error), (false, None));
    let stored = || {
        let store = world.store();
        let name = &store.list("disk").unwrap()[0];
        store.read(&format!("disk/{name}")).unwrap().unwrap()
    };
    let bytes = stored();
    // An older Fleet here can read it: there is nothing new in it.
    assert!(!String::from_utf8_lossy(&bytes).contains("since_scan"));

    let target = home.join("code/app/target");
    let done = StepState::Done;
    let run = did(&world.store(), did::clean(&target), done, clock());
    // It is there, so it was made again after Fleet deleted it.
    let show = || world.both(&[&["disk"], &args[..]].concat());
    assert!(show().0.contains("target  (changed since then)"));
    let away = world.path("away");
    fs::rename(&target, &away).unwrap();
    let (text, out) = show();
    let after: Disk = decode(&out.stdout).unwrap();
    assert_eq!(stored(), bytes);
    let read_at = |disk: &Disk| disk.scan.as_ref().unwrap().read_at_ms();
    assert_eq!(read_at(&after), read_at(&before));
    assert!(text.contains("target  (gone since then)"), "{text}");
    assert!(text.contains("work  (changed since then)"), "{text}");
    assert!(text.contains("before that; --refresh"), "{text}");

    let mut found = scan(&after).clone();
    assert!(found.changes_since_scan.as_ref().unwrap().is_changed);
    let mut states = Vec::new();
    fn walk(all: &mut [Branch], around: &Path, states: &mut Vec<(PathBuf, SinceState)>) {
        for one in all {
            let path = around.join(&one.name);
            let mark = one.since_scan.take();
            states.extend(mark.map(|mark| (path.clone(), mark.state)));
            walk(&mut one.largest, &path, states);
        }
    }
    walk(&mut found.roots, Path::new(""), &mut states);
    let state = |path: &Path| states.iter().find(|(one, _)| one == path).map(|one| one.1);
    assert_eq!(state(&home), Some(SinceState::Changed));
    assert_eq!(state(&home.join("code")), Some(SinceState::Changed));
    assert_eq!(state(&target), Some(SinceState::Gone));
    assert_eq!(state(&home.join("code/site")), None);
    for one in &mut found.suggestions.largest {
        let mark = one.since_scan.take().map(|mark| mark.state);
        let is_target = Path::new(&one.path) == target;
        assert_eq!(mark, is_target.then_some(SinceState::Gone), "{}", one.path);
    }
    for one in &mut found.largest_files {
        let mark = one.since_scan.take().map(|mark| mark.state);
        let is_in = Path::new(&one.path).starts_with(&target);
        assert_eq!(mark, is_in.then_some(SinceState::Gone), "{}", one.path);
    }
    // All numbers are the ones of the scan.
    found.changes_since_scan = scan(&before).changes_since_scan.clone();
    assert_eq!(&found, scan(&before));

    // Nobody can tell which folder this one was about.
    let store = world.store();
    let course = format!("operations/courses/{run}.json");
    let journal = store.read(&course).unwrap().unwrap();
    store.replace(&course, b"{").unwrap();
    let text = show().0;
    // Only a Mac tells how much becomes free.
    let has_room = cfg!(target_os = "macos");
    assert_eq!(text.contains("would have become free"), has_room, "{text}");
    assert!(!text.contains(" becomes free"), "{text}");
    store.replace(&course, &journal).unwrap();

    // A scan that began later sees it.
    fs::rename(&away, &target).unwrap();
    let again = scanned(&world, &home);
    assert_eq!(scan(&again).all, scan(&before).all);
    assert!(!scan(&again).changes_since_scan.as_ref().unwrap().is_changed);
}

/// The names of the fields that a client can count on.
#[test]
fn clients_can_rely_on_this_document() {
    /// All fields, also of what is in lists.
    fn names(value: &serde_json::Value, at: &str, all: &mut BTreeSet<String>) {
        match value {
            serde_json::Value::Object(fields) => {
                for (name, value) in fields {
                    // Folders in folders look the same.
                    let at = format!("{at}.{name}").replace(".largest.largest", ".largest");
                    names(value, &at, all);
                    all.insert(at);
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|one| names(one, at, all)),
            _ => {}
        }
    }
    let promised = include_bytes!("client/disk.json");
    decode::<Disk>(promised).unwrap();
    let world = World::new();
    let top = tree(&world);
    chmod(&top.join("empty"), 0o000);
    let home = world.path("private");
    projects(&home);
    let paths = [top.to_str().unwrap(), home.to_str().unwrap()];
    let paths = ["--path", paths[0], "--path", paths[1]];
    seen(&world, &[&["--refresh"], &paths[..]].concat());
    chmod(&top.join("empty"), 0o755);
    let target = home.join("code/app/target");
    let done = StepState::Done;
    did(&world.store(), did::clean(&target), done, clock());
    let out = world.fleet(&[&["disk", "--json"], &paths[..]].concat());
    let [now, promised] = [&out.stdout[..], promised].map(|bytes| {
        let mut all = BTreeSet::new();
        names(&serde_json::from_slice(bytes).unwrap(), "", &mut all);
        all
    });
    assert_eq!(now, promised);
}
