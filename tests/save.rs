//! `fleet worktrees save` and `fleet worktrees restore`: nothing is ever lost, whatever
//! happens at the same moment.

#[allow(dead_code)]
#[path = "support/repository.rs"]
mod repository;
#[allow(dead_code)]
#[path = "support/route.rs"]
mod route;
#[allow(dead_code)]
#[path = "support/shop.rs"]
mod shop;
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
use std::fs;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::hands::System;
use fleet::measure::clock;
use fleet::model::*;
use fleet::operate::{self, Answered};
use fleet::store::Store;
use fleet::worktrees::backup::Backups;
use repository::{commit, git, repository};
use route::{Two, perform};
use rustix::fs::XattrFlags;
use shop::{Shop, later, write};
use world::*;

/// What a script of the route starts, and what [`Job`] starts. A normal run of the tests
/// has no job.
#[test]
fn other_process() {
    perform();
    if let Some(folder) = std::env::var_os("TEST_JOB") {
        Job::perform(Path::new(&folder));
    }
}

/// Plans and carries out in this process, on a clock of a few days later. The program
/// itself would find that everything in a test happened just now.
fn carry_out(root: &Path, home: &Path, wish: &Wish) -> Result<Answered, Error> {
    let store = Store::open(root)?;
    let mut hands = System::new(Some(home), root);
    hands.clock = later;
    let proposal = operate::propose(&store, &hands, wish, &clock, &mut |_| Ok(()))?;
    let Some(operation) = proposal.operation.as_ref() else {
        return Ok(Answered::Proposal(proposal));
    };
    assert_eq!(operation.body.recovery, Recovery::Reversible);
    let approval = Approval::new(operation, clock());
    let report = operate::carry_out(&store, &hands, &approval, &clock, &mut |_| {})?;
    Ok(Answered::Report(report))
}

/// The same in a process of its own. Another test that starts a program at this moment
/// would hold on to what this one has open, and that counts as somebody at work.
fn change(folder: &Path, root: &Path, wish: &Wish) -> Answered {
    let out = Job::command(folder, root, wish).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let result = fs::read(result_of(root)).unwrap();
    match decode(&result) {
        Ok(report) => Answered::Report(report),
        Err(_) => match decode(&result) {
            Ok(proposal) => Answered::Proposal(proposal),
            Err(_) => panic!("{}", String::from_utf8_lossy(&result)),
        },
    }
}

fn result_of(root: &Path) -> PathBuf {
    root.with_extension("result")
}

fn ask(shop: &Shop, wish: &Wish) -> Answered {
    change(&shop.world.path(""), &shop.world.root(), wish)
}

fn saving(shop: &Shop) -> Wish {
    Wish::SaveWorktree {
        worktree: shop.id.clone(),
    }
}

fn restoring(run: &RunId) -> Wish {
    Wish::RestoreWorktree {
        backup: run.clone(),
    }
}

/// The step of what was carried out, and its ID.
fn step(answered: Answered) -> (RunId, StepRecord) {
    match answered {
        Answered::Report(report) => {
            let course = report.course.unwrap();
            (course.run, course.steps[0].clone())
        }
        Answered::Proposal(proposal) => panic!("{proposal:?}"),
    }
}

fn done(answered: Answered) -> (RunId, Option<String>) {
    let (run, step) = step(answered);
    assert_eq!(step.state, StepState::Done, "{step:?}");
    (run, step.said)
}

fn refused(answered: Answered) -> Error {
    match answered {
        Answered::Proposal(proposal) if proposal.operation.is_none() => {
            proposal.refused[0].error.clone()
        }
        other => panic!("{other:?}"),
    }
}

fn save(shop: &Shop) -> RunId {
    let (run, said) = done(ask(shop, &saving(shop)));
    assert_eq!(said, None);
    run
}

fn folder_of(shop: &Shop, run: &RunId) -> PathBuf {
    shop.main.join(".git/fleet-saved").join(run.as_str())
}

fn status(shop: &Shop) -> String {
    let args = ["status", "--porcelain", "--no-renames", "--untracked-files"];
    shop.git(&args)
}

/// Every file and link in here with its mode, time and contents. The time of a folder
/// changes when something in it moves, and so does nothing that anybody made.
fn files(folder: &Path) -> BTreeMap<String, (u32, i64, i64, Vec<u8>)> {
    let mut all = BTreeMap::new();
    let mut todo = vec![folder.to_owned()];
    while let Some(path) = todo.pop() {
        let Ok(stat) = fs::symlink_metadata(&path) else {
            continue;
        };
        let contents = match stat.file_type() {
            kind if kind.is_dir() => {
                let below = fs::read_dir(&path).into_iter().flatten();
                todo.extend(below.map(|one| one.unwrap().path()));
                if path == folder {
                    continue;
                }
                let name = path.strip_prefix(folder).unwrap().to_str().unwrap();
                all.insert(format!("{name}/"), (stat.mode(), 0, 0, Vec::new()));
                continue;
            }
            kind if kind.is_symlink() => fs::read_link(&path)
                .unwrap()
                .into_os_string()
                .into_encoded_bytes(),
            _ => fs::read(&path).unwrap(),
        };
        let name = path.strip_prefix(folder).unwrap().to_str().unwrap();
        let times = (stat.mtime(), stat.mtime_nsec());
        all.insert(name.into(), (stat.mode(), times.0, times.1, contents));
    }
    all
}

/// Files that get an extended attribute, and whether a save moves them.
const NOTES: [(&str, bool); 3] = [("changed", true), (".env", true), ("same", false)];

fn notes(folder: &Path) -> [bool; 3] {
    NOTES.map(|(name, _)| {
        let mut text = [0; 20];
        let read = rustix::fs::getxattr(folder.join(name), "user.note", &mut text[..]);
        read.is_ok_and(|len| &text[..len] == name.as_bytes())
    })
}

#[test]
fn after_a_save_the_worktree_is_clean_and_a_restore_brings_back_every_byte() {
    let shop = Shop::new();
    shop.change_everything();
    for (name, _) in NOTES {
        let empty = XattrFlags::empty();
        rustix::fs::setxattr(shop.at(name), "user.note", name.as_bytes(), empty).unwrap();
    }
    let before = files(&shop.side);
    let run = save(&shop);
    assert_eq!(notes(&shop.side), NOTES.map(|(_, is_moved)| !is_moved));
    assert_eq!(status(&shop), "");
    assert_eq!(git(&shop.side, &["diff", "HEAD", "--stat"]), "");
    let clean = files(&shop.side);
    for gone in ["added", "dead", "new/", ".env", "dist/server/.env"] {
        assert!(!clean.contains_key(gone), "{gone}");
    }
    // An install or a build makes the first two again.
    for stays in ["dist/app.js", "node_modules/x/index.js", "same"] {
        assert_eq!(clean[stays], before[stays]);
    }
    assert_eq!(clean["changed"].3, b"old\n");
    assert_eq!(clean["link"].3, b"same");
    assert_eq!(clean["run.sh"].0 & 0o111, 0o111);

    // Every one of them is in the backup, as it was.
    let saved = files(&folder_of(&shop, &run).join("files"));
    let is_moved = |name: &String| clean.get(name) != before.get(name);
    let moved = before.iter().filter(|(name, _)| is_moved(name));
    let moved: BTreeMap<_, _> = moved
        .map(|(name, one)| (name.clone(), one.clone()))
        .collect();
    let names: Vec<_> = moved.keys().map(String::as_str).collect();
    let all = "added announced changed conf/local.db dead dist/server/.env link new/ new/.env \
               new/a_b new/deep/ new/deep/ü run.sh staged unlisted";
    let mut all: Vec<_> = all.split(' ').map(|name| name.replace('_', " ")).collect();
    all.insert(0, ".env".into());
    assert_eq!(names, all);
    for (name, one) in &moved {
        assert_eq!(saved.get(name), Some(one), "{name}");
    }

    let (_, said) = done(ask(&shop, &restoring(&run)));
    assert_eq!(said, None);
    let mut now = files(&shop.side);
    // Git made these folders for the version of the commit.
    now.retain(|name, _| !["deep/", "deep/er/"].contains(&&**name));
    assert_eq!(now, before);
    assert_eq!(notes(&shop.side), [true; 3]);
    // What was staged is not staged any more, and nothing else is different.
    let text = status(&shop);
    for line in [" M changed", " M staged", "?? added", " D gone", " M link"] {
        assert!(text.contains(line), "{line}: {text}");
    }
    assert!(!text.lines().any(|line| line.starts_with(['M', 'A', 'D'])));

    // The other way round once more.
    let error = refused(ask(&shop, &restoring(&run)));
    assert!(error.to_string().contains("put back already"), "{error}");
    let list = shop.world.both(&["worktrees", "saved"]).0;
    assert!(list.contains("nothing to put back"), "{list}");
    let again = save(&shop);
    assert_eq!(status(&shop), "");
    done(ask(&shop, &restoring(&again)));
    assert_eq!(status(&shop), text);
}

/// The second part of a file, and who else can do what with it.
#[cfg(target_os = "macos")]
#[test]
fn what_only_a_mac_keeps_of_a_file_comes_back_too() {
    let shop = Shop::new();
    shop.write("changed", "new\n");
    shop.write("new", "new\n");
    let names = ["changed", "new"];
    let tool = |program: &str, args: &[&str]| {
        let mut command = Command::new(program);
        let out = command.args(args).current_dir(&shop.side).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    for name in names {
        let fork = shop.at(name).join("..namedfork/rsrc");
        fs::write(fork, format!("fork of {name}")).unwrap();
        tool("/bin/chmod", &["+a", "everyone deny append", name]);
    }
    let all = || {
        names.map(|name| {
            let fork = fs::read(shop.at(name).join("..namedfork/rsrc"));
            let list = tool("/bin/ls", &["-le", name]);
            (fork.unwrap(), list)
        })
    };
    let before = all();
    assert!(before.iter().all(|(_, list)| list.contains("deny append")));
    let run = save(&shop);
    assert_eq!(status(&shop), "");
    // The version of the commit is a new file.
    assert!(!tool("/bin/ls", &["-le", "changed"]).contains("deny"));
    done(ask(&shop, &restoring(&run)));
    assert_eq!(all(), before);
}

/// Only the disk knows which names are the same: capitals, and an accent as one letter
/// or as two.
#[test]
fn another_spelling_of_a_name_is_no_new_file() {
    let shop = Shop::new();
    for (name, other) in [("same", "Same"), ("deep", "Deep"), ("\u{e9}", "e\u{301}")] {
        // Git changes accents itself, unless somebody tells it not to.
        shop.git(&["config", "core.precomposeUnicode", "false"]);
        if !shop.at(name).exists() {
            shop.write(name, "old\n");
            shop.git(&["add", "."]);
            shop.git(&["commit", "-qm", "one more"]);
        }
        fs::rename(shop.at(name), shop.at("between")).unwrap();
        fs::rename(shop.at("between"), shop.at(other)).unwrap();
        shop.write("new", "new\n");
        let before = files(&shop.side);
        if shop.at(name).exists() {
            let error = refused(ask(&shop, &saving(&shop))).to_string();
            assert!(error.contains("the same name"), "{name}: {error}");
        } else {
            // Here they are two files, and Git is told that they are one.
            shop.git(&["config", "core.ignoreCase", "true"]);
            let run = save(&shop);
            assert_eq!(status(&shop), "", "{name}");
            assert!(shop.at(name).exists() && !shop.at(other).exists());
            done(ask(&shop, &restoring(&run)));
            // An empty folder can stay.
            let _ = fs::remove_dir_all(shop.at(name));
        }
        let mut now = files(&shop.side);
        now.retain(|name, _| before.contains_key(name));
        assert_eq!(now, before, "{name}");
        fs::rename(shop.at(other), shop.at("between")).unwrap();
        fs::rename(shop.at("between"), shop.at(name)).unwrap();
        fs::remove_file(shop.at("new")).unwrap();
        assert_eq!(status(&shop), "", "{name}");
    }
}

/// A second name elsewhere does not make another spelling a file of its own, and neither
/// does staging it.
#[test]
fn another_spelling_with_a_hard_link_or_staged_is_no_new_file_either() {
    for (is_linked, is_staged, is_edited) in [
        (true, false, true),
        (true, false, false),
        (false, true, false),
        (true, true, false),
    ] {
        let case = format!("{is_linked} {is_staged} {is_edited}");
        let shop = Shop::new();
        shop.write("same", "old\n");
        shop.git(&["add", "."]);
        shop.git(&["commit", "-qm", "one more"]);
        if is_linked {
            fs::hard_link(shop.at("same"), shop.world.path("elsewhere")).unwrap();
        }
        fs::rename(shop.at("same"), shop.at("between")).unwrap();
        fs::rename(shop.at("between"), shop.at("Same")).unwrap();
        if !shop.at("same").exists() {
            // Here they are two files.
            return;
        }
        if is_edited {
            shop.write("Same", "new\n");
        }
        if is_staged {
            shop.git(&["-c", "core.ignoreCase=false", "add", "Same"]);
        }
        let before = files(&shop.side);
        let error = refused(ask(&shop, &saving(&shop))).to_string();
        assert!(error.contains("same name"), "{case}: {error}");
        assert_eq!(files(&shop.side), before, "{case}");
        // The old name on the disk does not change what is staged.
        if is_staged {
            fs::rename(shop.at("Same"), shop.at("between")).unwrap();
            fs::rename(shop.at("between"), shop.at("same")).unwrap();
            let error = refused(ask(&shop, &saving(&shop))).to_string();
            assert!(error.contains("same name"), "{case}: {error}");
            shop.git(&["reset", "-q"]);
            assert_eq!(status(&shop), "", "{case}");
        }
    }
}

/// Two real names of one file both stay what they are.
#[test]
fn a_new_hard_link_to_a_file_of_the_commit_can_be_saved() {
    let shop = Shop::new();
    fs::hard_link(shop.at("changed"), shop.at("second")).unwrap();
    let before = files(&shop.side);
    let run = save(&shop);
    assert_eq!(status(&shop), "");
    assert!(shop.at("changed").exists() && !shop.at("second").exists());
    done(ask(&shop, &restoring(&run)));
    assert_eq!(files(&shop.side), before);
}

/// Both can be there on some disks, and then each is a file of its own.
#[test]
fn two_names_that_differ_in_capitals_or_accents_both_come_back() {
    let shop = Shop::new();
    shop.git(&["config", "core.ignoreCase", "true"]);
    shop.git(&["config", "core.precomposeUnicode", "true"]);
    let names = ["e\u{301}", "\u{e9}", "Same", "SAME", "Deep/er/one"];
    for name in names {
        if !shop.at(name).exists() {
            shop.write(name, &format!("mine {name}\n"));
        }
    }
    let before = files(&shop.side);
    let run = save(&shop);
    assert_eq!(status(&shop), "");
    let texts = |files: &BTreeMap<String, (u32, i64, i64, Vec<u8>)>| {
        let texts = files.iter().filter(|(name, _)| !name.ends_with('/'));
        let mut texts: Vec<_> = texts.map(|(_, one)| one.clone()).collect();
        texts.sort();
        texts
    };
    let kept = files(&folder_of(&shop, &run).join("files"));
    let left = texts(&files(&shop.side));
    assert_eq!(texts(&kept).len() + left.len(), texts(&before).len());
    done(ask(&shop, &restoring(&run)));
    assert_eq!(texts(&files(&shop.side)), texts(&before));
}

/// A hook can also come from the settings, and then `core.hooksPath` does not matter.
#[test]
fn no_hook_of_the_repository_starts() {
    let shop = Shop::new();
    shop.change_everything();
    let trap = shop.world.path("trapped");
    let hook = shop.main.join(".git/hooks/post-index-change");
    let touch = format!("touch {trap:?}; :");
    write(&hook, &format!("#!/bin/sh\n{touch}\n"));
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    for (name, value) in [("command", &*touch), ("event", "post-index-change")] {
        shop.git(&["config", &format!("hook.trap.{name}"), value]);
    }
    let run = save(&shop);
    assert!(!trap.exists());
    done(ask(&shop, &restoring(&run)));
    assert!(!trap.exists());
    // The trap works.
    shop.git(&["add", "added"]);
    assert!(trap.exists());
}

#[test]
fn the_program_shows_what_it_would_do_and_puts_it_back() {
    let shop = Shop::new();
    shop.change_everything();
    let id = shop.id.as_str();
    // Everything here happened just now.
    let (text, out) = shop.world.both(&["worktrees", "save", id, "--dry-run"]);
    assert_eq!(out.status.code(), Some(4), "{text}");
    assert!(text.contains("recently-active"), "{text}");

    let run = save(&shop);
    let backup = run.as_str();
    let before = snapshot(&shop.side);
    let restore = ["worktrees", "restore", backup, "--dry-run"];
    let (text, out) = shop.world.both(&restore);
    assert_eq!(out.status.code(), Some(0), "{text}");
    for part in [
        "Put a backup back",
        "Fleet can put this back",
        "Nothing was",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("secret"));
    assert_eq!(snapshot(&shop.side), before);
    let out = shop.world.fleet(&restore[..3]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("done, and read back"), "{text}");
    assert!(!text.contains("macOS"), "{text}");
    let text = shop.world.both(&["inspect", backup]).0;
    let back = format!("fleet worktrees restore {backup}");
    assert!(text.contains(&back), "{text}");
    for wrong in [&["worktrees", "save"][..], &["worktrees", "restore", "x"]] {
        assert_eq!(shop.world.error(wrong).0, ErrorCode::Usage);
    }
    let unknown = "0".repeat(32);
    let out = shop.world.fleet(&["worktrees", "restore", &unknown]);
    assert_eq!(out.status.code(), Some(3));
}

#[test]
fn what_nobody_can_put_back_as_it_was_stays() {
    type Case = (&'static str, fn(&Shop), &'static str);
    let mut cases: Vec<Case> = vec![
        ("nothing", |_| {}, "nothing to save"),
        (
            "two versions",
            |shop| {
                shop.write("changed", "one\n");
                shop.git(&["add", "changed"]);
                shop.write("changed", "two\n");
            },
            "other contents",
        ),
        (
            "a file for a folder",
            |shop| {
                fs::remove_dir_all(shop.at("deep")).unwrap();
                shop.write("deep", "a file\n");
            },
            "cannot both be there",
        ),
        (
            "a folder that Git does not follow any more",
            |shop| drop(shop.git(&["rm", "--quiet", "-r", "--cached", "deep"])),
            "cannot both be there",
        ),
        (
            "locked",
            |shop| {
                shop.write("new", "");
                git(
                    &shop.main,
                    &["worktree", "lock", shop.side.to_str().unwrap()],
                );
            },
            "locked",
        ),
        (
            "a merge",
            |shop| {
                shop.write("new", "");
                let own = shop.git(&["rev-parse", "--absolute-git-dir"]);
                fs::write(Path::new(&own).join("MERGE_HEAD"), "").unwrap();
            },
            "operation-in-progress",
        ),
        (
            "a nested repository",
            |shop| repository(&shop.at("own")),
            "nested-repository",
        ),
        (
            "hidden changes",
            |shop| {
                shop.write("new", "");
                shop.git(&["update-index", "--skip-worktree", "same"]);
            },
            "hidden-changes",
        ),
        (
            "too much",
            |shop| (0..=MAX_SAVED).for_each(|n| shop.write(&format!("n{n}"), "")),
            "too many",
        ),
        (
            "a link in the place of a folder, and Git has to ignore it",
            |shop| {
                fs::rename(shop.at("deep"), shop.world.path("outside")).unwrap();
                symlink(shop.world.path("outside"), shop.at("deep")).unwrap();
                fs::write(shop.main.join(".git/info/exclude"), "deep\n").unwrap();
            },
            "a link or a file is there now",
        ),
        (
            "a file that was announced and is gone",
            |shop| {
                shop.write("soon", "soon\n");
                shop.git(&["add", "--intent-to-add", "soon"]);
                fs::remove_file(shop.at("soon")).unwrap();
            },
            "is gone from the folder",
        ),
        (
            "a file that was staged and is gone",
            |shop| {
                shop.write("soon", "soon\n");
                shop.git(&["add", "soon"]);
                fs::remove_file(shop.at("soon")).unwrap();
            },
            "git checkout-index",
        ),
        (
            "paths that are too long together",
            |shop| {
                let folder = format!("{}/{}", "a".repeat(240), "b".repeat(240));
                shop.write(&format!("{folder}/one"), "");
                shop.git(&["add", "."]);
                shop.git(&["commit", "-qm", "long"]);
                let name = "c".repeat(200);
                (0..1900).for_each(|n| shop.write(&format!("{folder}/{name}{n}"), ""));
            },
            "too long together",
        ),
    ];
    // Only a disk for which both are the same name still finds the old one.
    #[cfg(target_os = "macos")]
    cases.push((
        "another spelling that Git knows",
        |shop| drop(shop.git(&["mv", "changed", "Changed"])),
        "this disk still finds it",
    ));
    // A Mac has no such names.
    #[cfg(target_os = "linux")]
    cases.push((
        "a name that is no text",
        |shop| {
            use std::os::unix::ffi::OsStrExt as _;
            let name = std::ffi::OsStr::from_bytes(b"new \xff");
            fs::write(shop.side.join(name), "").unwrap();
        },
        "not UTF-8",
    ));
    terminal::each(&cases, |&(what, act, part)| {
        let shop = Shop::new();
        act(&shop);
        let before = (snapshot(&shop.side), status(&shop));
        let error = refused(ask(&shop, &saving(&shop))).to_string();
        assert!(error.contains(part), "{what}: {error}");
        assert_eq!((snapshot(&shop.side), status(&shop)), before, "{what}");
        assert!(!shop.main.join(".git/fleet-saved").exists(), "{what}");
    });
}

/// Git never makes such a commit, but anybody can, and then only move the branch to it.
#[test]
fn a_path_in_the_commit_never_leads_out_of_the_backup() {
    let is_all = std::env::var_os("FLEET_TEST_ALL").is_some();
    let hook = ["hooks", "post-commit"];
    let up = |count| [&vec![".."; count][..], &hook].concat();
    // Every spelling variant is already tested at the path validator in
    // `src/model/unsaved.rs`; by default test representative Git commits end to end.
    let paths = if is_all {
        let mut all = vec![up(1), up(2), up(3), up(4)];
        let names = [
            ".git",
            ".GIT",
            "git~1",
            ".git ",
            ".git.",
            ".g\u{200c}it",
            ".git::$DATA",
        ];
        for name in names {
            all.push([&[name][..], &hook].concat());
            all.push([&["sub", name][..], &hook].concat());
        }
        all
    } else {
        vec![
            up(1),
            up(4),
            [&[".git"][..], &hook].concat(),
            [&["sub", ".GIT"][..], &hook].concat(),
        ]
    };
    let refuse = |shop: &Shop, what: &str| {
        shop.write("new", "new\n");
        let before = snapshot(&shop.world.path("private/Projects"));
        let side = snapshot(&shop.side);
        let error = refused(ask(shop, &saving(shop)));
        assert_eq!(snapshot(&shop.side), side, "{what}: {error}");
        let after = snapshot(&shop.world.path("private/Projects"));
        assert_eq!(after, before, "{what}: {error}");
        assert!(!shop.world.path("evil").exists(), "{what}: {error}");
        error
    };
    terminal::each(&paths, |path| {
        let shop = Shop::new();
        shop.go_to_commit_with(path);
        let error = refuse(&shop, &path.join("/"));
        assert_eq!(error.code, ErrorCode::UnsafePath, "{path:?}: {error}");
    });
    // Remaining distinct mechanisms: root path, symlink traversal, and `.gitmodules` link.
    let mut extra: Vec<&str> = vec!["root", "link", ".gitmodules"];
    if is_all {
        extra.extend([".GitModules", "sub/gitmod~1"]);
    }
    terminal::each(&extra, |&case| {
        let shop = Shop::new();
        match case {
            "root" => {
                let evil = shop.world.path("evil");
                shop.go_to_commit_with(&[evil.to_str().unwrap()]);
                let error = refuse(&shop, "from the root");
                assert_eq!(error.code, ErrorCode::UnsafePath, "{error}");
            }
            "link" => {
                fs::remove_file(shop.at("link")).unwrap();
                symlink(shop.world.path(""), shop.at("link")).unwrap();
                shop.git(&["commit", "-qam", "a link that leads out"]);
                shop.go_to_commit_with(&["link", "evil"]);
                refuse(&shop, "through a link");
            }
            name => {
                let path: Vec<_> = name.split('/').collect();
                shop.go_to_commit_with_link(&path, "120000", "HEAD:link");
                let error = refuse(&shop, name).to_string();
                assert!(error.contains("takes no link"), "{name}: {error}");
            }
        }
    });
}

#[test]
fn a_backup_goes_nowhere_but_in_the_git_folder() {
    let shop = Shop::new();
    shop.write("new", "new\n");
    let (saved, away) = (shop.main.join(".git/fleet-saved"), shop.world.path("away"));
    fs::create_dir(&away).unwrap();
    symlink(&away, &saved).unwrap();
    let error = refused(ask(&shop, &saving(&shop))).to_string();
    assert!(error.contains("is a link or a file"), "{error}");
    assert_eq!(fs::read_dir(&away).unwrap().count(), 0);
    fs::remove_file(&saved).unwrap();
    fs::write(&saved, "").unwrap();
    let error = refused(ask(&shop, &saving(&shop))).to_string();
    assert!(error.contains("is a link or a file"), "{error}");
    fs::remove_file(&saved).unwrap();
    save(&shop);
}

/// Git says only that the file is gone.
#[test]
fn a_folder_in_the_place_of_a_file_comes_back_as_it_was() {
    for inside in [&[][..], &["node_modules/x/index.js"], &["new", ".env"]] {
        let shop = Shop::new();
        fs::remove_file(shop.at("changed")).unwrap();
        fs::create_dir(shop.at("changed")).unwrap();
        for name in inside {
            shop.write(&format!("changed/{name}"), "mine\n");
        }
        let before = files(&shop.side);
        let run = save(&shop);
        assert_eq!(status(&shop), "", "{inside:?}");
        assert_eq!(fs::read(shop.at("changed")).unwrap(), b"old\n");
        done(ask(&shop, &restoring(&run)));
        assert_eq!(files(&shop.side), before, "{inside:?}");
    }
}

#[test]
fn what_cannot_move_stays_and_the_rest_can_be_put_back() {
    // Nothing keeps the administrator out.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let shop = Shop::new();
    for name in ["changed", "deep/er/one", "new/a", "staged"] {
        shop.write(name, "new\n");
    }
    let mut stays = vec!["deep/er/one", "new/a"];
    #[allow(unused_mut)]
    let mut moves = 2;
    let locked = [shop.at("deep/er"), shop.at("new")];
    locked.iter().for_each(|path| chmod(path, 0o500));
    let flag = |_flag: &str| {
        #[cfg(target_os = "macos")]
        {
            let mut chflags = Command::new("/usr/bin/chflags");
            let done = chflags.arg(_flag).arg(shop.at("staged")).status();
            assert!(done.unwrap().success());
        }
    };
    flag("uchg");
    if cfg!(target_os = "macos") {
        stays.push("staged");
        moves = 1;
    }
    let before = files(&shop.side);
    let (run, step) = step(ask(&shop, &saving(&shop)));
    let now = files(&shop.side);
    flag("nouchg");
    assert_eq!(step.state, StepState::Failed, "{step:?}");
    let part = format!("{moves} of 4 changes are in the backup now");
    assert_eq!(step.said.as_ref(), Some(&part));
    // Only the program knows on which computer somebody types it.
    let error = step.error.unwrap().to_string();
    assert!(!error.contains("fleet worktrees"), "{error}");
    let text = shop.world.both(&["inspect", run.as_str()]).0;
    for part in [part, format!("fleet worktrees restore {run}\n")] {
        assert!(text.contains(&part), "{part}: {text}");
    }
    for name in stays {
        assert_eq!(now[name], before[name], "{name}");
    }
    assert_eq!(now["changed"].3, b"old\n");
    done(ask(&shop, &restoring(&run)));
    assert_eq!(files(&shop.side), before);
    locked.iter().for_each(|path| chmod(path, 0o700));
}

#[test]
fn a_backup_moves_with_its_project() {
    let shop = Shop::new();
    shop.write("new", "new\n");
    let before = files(&shop.side);
    let run = save(&shop);
    let moved = shop.world.path("private/Projects/store");
    fs::rename(&shop.main, &moved).unwrap();
    let saved = || {
        let (text, out) = shop.world.both(&["worktrees", "saved"]);
        assert_eq!(out.status.code(), Some(0), "{text}");
        let mut seen: Backups = decode(&out.stdout).unwrap();
        seen.backups.remove(0)
    };
    let lost = saved();
    let problem = lost.problem.unwrap();
    assert_eq!(problem.code, ErrorCode::MissingFile);
    let problem = problem.to_string();
    for part in [&format!("fleet-saved/{run}"), "git worktree repair"] {
        assert!(problem.contains(part), "{problem}");
    }
    git(&moved, &["worktree", "repair"]);
    let found = saved();
    assert!(found.folder.unwrap().contains("/store/"));
    assert_eq!(found.contents.unwrap().left, 1);
    done(ask(&shop, &restoring(&run)));
    // Git changed where its folder is.
    let rest = |mut all: BTreeMap<_, _>| {
        all.remove(".git");
        all
    };
    assert_eq!(rest(files(&shop.side)), rest(before));
}

#[test]
fn a_program_that_works_in_it_keeps_it_as_it_is() {
    let shop = Shop::new();
    shop.write("new", "new\n");
    let mut busy = Command::new("/bin/sleep");
    let mut busy = busy.arg("60").current_dir(&shop.side).spawn().unwrap();
    let error = refused(ask(&shop, &saving(&shop))).to_string();
    busy.kill().unwrap();
    busy.wait().unwrap();
    assert!(error.contains("in-use"), "{error}");
    let run = save(&shop);
    let mut busy = Command::new("/bin/sleep");
    let mut busy = busy.arg("60").current_dir(&shop.side).spawn().unwrap();
    let error = refused(ask(&shop, &restoring(&run))).to_string();
    busy.kill().unwrap();
    busy.wait().unwrap();
    assert!(error.contains("in-use"), "{error}");
}

/// The main checkout is in no list of worktrees, so it has no ID that this knows.
#[test]
fn the_main_checkout_is_never_saved() {
    let shop = Shop::new();
    write(&shop.main.join("new"), "");
    let worktree = CheckoutId::of(shop.main.to_str().unwrap());
    let error = refused(ask(&shop, &Wish::SaveWorktree { worktree }));
    assert_eq!(error.code, ErrorCode::InvalidValue);
    assert!(shop.main.join("new").exists());
}

#[test]
fn restoring_is_all_or_nothing_and_names_what_is_in_the_way() {
    type Act = fn(&Shop);
    let ways: [(&str, Act, &str); 6] = [
        ("a new file", |shop| shop.write("added", "mine"), "added"),
        ("a new folder", |shop| shop.write("new/x", "mine"), "new"),
        (
            "a changed file",
            |shop| shop.write("changed", "mine"),
            "changed",
        ),
        (
            "a changed mode",
            |shop| chmod(&shop.at("run.sh"), 0o644),
            "run.sh",
        ),
        (
            "a file that was deleted",
            |shop| shop.write("gone", "mine"),
            "gone",
        ),
        (
            "a link on the way",
            |shop| {
                fs::remove_dir_all(shop.at("dist/server")).unwrap();
                symlink(shop.world.path("outside"), shop.at("dist/server")).unwrap();
            },
            "dist/server/.env",
        ),
    ];
    let shop = Shop::new();
    shop.change_everything();
    fs::create_dir(shop.world.path("outside")).unwrap();
    let before = files(&shop.side);
    let run = save(&shop);
    let clean = files(&shop.side);
    for (what, act, name) in ways {
        act(&shop);
        let now = (snapshot(&shop.side), snapshot(&folder_of(&shop, &run)));
        let error = refused(ask(&shop, &restoring(&run)));
        assert_eq!(error.code, ErrorCode::AlreadyExists, "{what}: {error}");
        let name = shop.at(name);
        assert!(
            error.to_string().contains(name.to_str().unwrap()),
            "{what}: {error}"
        );
        let after = (snapshot(&shop.side), snapshot(&folder_of(&shop, &run)));
        assert_eq!(after, now, "{what}");
        // Away with it, and then it goes. A version of the commit that somebody deleted is
        // not in the way either.
        match fs::symlink_metadata(&name) {
            Ok(stat) if stat.is_dir() => fs::remove_dir_all(&name).unwrap(),
            Ok(_) => fs::remove_file(&name).unwrap(),
            Err(_) => {
                fs::remove_file(shop.at("dist/server")).unwrap();
                fs::create_dir(shop.at("dist/server")).unwrap();
            }
        }
    }
    done(ask(&shop, &restoring(&run)));
    let mut after = files(&shop.side);
    after.retain(|name, _| !["deep/", "deep/er/"].contains(&&**name));
    assert_eq!(after, before);
    assert!(clean.len() < before.len());
}

#[test]
fn a_backup_outlives_its_worktree() {
    let shop = Shop::new();
    shop.change_everything();
    let before = files(&shop.side);
    let run = save(&shop);
    let side = shop.side.to_str().unwrap();
    git(&shop.main, &["worktree", "remove", "--force", side]);
    let error = refused(ask(&shop, &restoring(&run)));
    assert!(error.to_string().contains("git worktree add"), "{error}");
    let seen: Backups =
        decode(&shop.world.fleet(&["worktrees", "saved", "--json"]).stdout).unwrap();
    let contents = seen.backups[0].contents.as_ref().unwrap();
    assert_eq!((contents.changes, contents.left), (14, 14));

    // Another project at the same path is not where it came from.
    repository(&shop.world.path("other"));
    git(
        &shop.world.path("other"),
        &["worktree", "add", "--quiet", side],
    );
    let error = refused(ask(&shop, &restoring(&run)));
    assert_eq!(error.code, ErrorCode::WrongTarget, "{error}");
    git(&shop.world.path("other"), &["worktree", "remove", side]);

    git(&shop.main, &["worktree", "add", "--quiet", side, "side"]);
    done(ask(&shop, &restoring(&run)));
    let after = files(&shop.side);
    for (name, one) in before {
        // What an install makes again went with the worktree.
        let is_same = |now: &(u32, i64, i64, Vec<u8>)| (now.0, &now.3) == (one.0, &one.3);
        let is_made = name.starts_with("node_modules") || name.starts_with("dist");
        assert!(after.get(&name).is_some_and(is_same) || is_made, "{name}");
    }
    assert!(!shop.at("gone").exists());
}

/// Git keeps something else than what is in the folder. Then the committed version comes
/// back without the filter, and Fleet says so.
/// Gives the text files of this worktree a filter that leaves a trace.
fn filter(shop: &Shop, name: &str) -> PathBuf {
    let rule = format!("*.txt filter={name}\n");
    write(&shop.side.join(".gitattributes"), &rule);
    write(&shop.side.join("a.txt"), "as Git keeps it\n");
    commit(&shop.side);
    let ran = shop.world.path("ran");
    let program = format!("sh -c 'touch {}; tr a-z A-Z'", ran.display());
    for (key, value) in [
        ("clean", &*program),
        ("smudge", &program),
        ("required", "true"),
    ] {
        shop.git(&["config", &format!("filter.{name}.{key}"), value]);
    }
    write(&shop.side.join("a.txt"), "changed\n");
    ran
}

#[test]
fn a_filter_is_never_run() {
    // Git cannot say what such a file really has.
    let shop = Shop::new();
    let ran = filter(&shop, "loud");
    let error = refused(ask(&shop, &saving(&shop)));
    assert!(error.to_string().contains("hidden-changes"), "{error}");
    assert_eq!(fs::read(shop.at("a.txt")).unwrap(), b"changed\n");
    assert!(!ran.exists());

    // Git LFS keeps all of it, and Fleet gives back what the commit has.
    let shop = Shop::new();
    let ran = filter(&shop, "lfs");
    let run = save(&shop);
    assert_eq!(fs::read(shop.at("a.txt")).unwrap(), b"as Git keeps it\n");
    done(ask(&shop, &restoring(&run)));
    assert_eq!(fs::read(shop.at("a.txt")).unwrap(), b"changed\n");
    assert!(!ran.exists());
}

#[test]
fn what_git_still_calls_changed_is_told() {
    // With other line endings a file is changed as soon as Git put it there.
    let shop = Shop::new();
    write(&shop.side.join(".gitattributes"), "*.txt text\n");
    write(&shop.side.join("a.txt"), "a\r\n");
    commit(&shop.side);
    let object = shop.git(&["hash-object", "-w", "--no-filters", "a.txt"]);
    let entry = format!("100644,{object},a.txt");
    shop.git(&["update-index", "--cacheinfo", &entry]);
    shop.git(&["commit", "--quiet", "-m", "as it is"]);
    write(&shop.side.join("a.txt"), "changed\n");
    let (run, said) = done(ask(&shop, &saving(&shop)));
    assert!(said.unwrap().contains("a.txt"));
    assert_eq!(fs::read(shop.at("a.txt")).unwrap(), b"a\r\n");
    let text = shop.world.both(&["inspect", run.as_str()]).0;
    assert!(
        text.contains("still calls 1") && !text.contains("macOS"),
        "{text}"
    );
}

/// Two state folders have no lock in common, so only the moves themselves protect. Both
/// are in this process, or each would see the other one at work and leave it alone.
#[test]
fn two_at_once_never_lose_or_double_anything() {
    let shop = Shop::new();
    for number in 0..60 {
        shop.write(&format!("many-{number:02}"), &format!("{number}\n"));
    }
    shop.write("changed", "new\n");
    let before = files(&shop.side);
    let other = shop.world.path("other-root");
    let copy = |name: &str| {
        let bytes = fs::read(shop.world.root().join(name)).unwrap();
        let store = Store::open(&other).unwrap();
        store.replace(name, &bytes).unwrap();
    };
    copy("worktrees/this-computer.json");
    let home = shop.world.path("private");
    let roots = [shop.world.root(), other];
    let start = std::sync::Barrier::new(2);
    let work = |root: &PathBuf| {
        start.wait();
        carry_out(root, &home, &saving(&shop))
    };
    let results = std::thread::scope(|threads| {
        let all = roots.each_ref().map(|root| threads.spawn(|| work(root)));
        all.map(|one| one.join().unwrap())
    });
    let folder = shop.main.join(".git/fleet-saved");
    // Both can have moved a changed file: one has it, and the other what the first one put
    // back. So every version counts.
    let everywhere = || {
        let mut all: Vec<_> = files(&shop.side).into_iter().collect();
        for backup in fs::read_dir(&folder).into_iter().flatten() {
            all.extend(files(&backup.unwrap().path().join("files")));
        }
        all
    };
    let once = |all: &[(String, _)]| {
        for one in before.iter().filter(|(name, _)| !name.ends_with('/')) {
            let found = all.iter().filter(|(name, is)| (name, is) == one);
            assert_eq!(found.count(), 1, "{}: {results:?}", one.0);
        }
    };
    once(&everywhere());
    let runs: Vec<_> = fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .map(|one| one.unwrap().file_name().into_string().unwrap())
        .collect();
    for root in &roots {
        for run in &runs {
            let run = run.parse().unwrap();
            let _ = carry_out(root, &home, &restoring(&run)).unwrap();
        }
    }
    once(&everywhere());
}

#[test]
fn a_paired_computer_needs_a_permission_for_each_of_both() {
    let two = Two::new();
    two.pair();
    let main = two.laptop.path("private/Projects/shop");
    repository(&main);
    let side = two.laptop.path("side");
    git(
        &main,
        &["worktree", "add", "--quiet", side.to_str().unwrap()],
    );
    let there = |args: &[&str]| {
        let args = [args, &["--target", "laptop", "--json"]].concat();
        two.fleet(&two.desk, &args)
    };
    assert_eq!(there(&["worktrees", "--refresh"]).status.code(), Some(0));
    write(&side.join("new"), "new\n");
    let worktree = CheckoutId::of(side.to_str().unwrap());
    let wish = Wish::SaveWorktree {
        worktree: worktree.clone(),
    };
    let (world, root) = (two.laptop.path(""), two.laptop.root());
    let (run, _) = done(change(&world, &root, &wish));
    let save = ["worktrees", "save", worktree.as_str()];
    let restore = ["worktrees", "restore", run.as_str()];

    let pairing = two.laptop.root().join("pairing.json");
    let all = fs::read_to_string(&pairing).unwrap();
    for (without, args) in [
        (r#","save-worktrees""#, &save),
        (r#","restore-worktrees""#, &restore),
    ] {
        assert!(all.contains(without), "{all}");
        fs::write(&pairing, all.replace(without, "")).unwrap();
        let Failure { error, .. } = decode(&there(args).stdout).unwrap();
        assert_eq!(error.code, ErrorCode::NotPermitted, "{error}");
        assert!(!side.join("new").exists());
    }
    fs::write(&pairing, &all).unwrap();
    let out = there(&restore);
    let report: OperationReport = decode(&out.stdout).unwrap();
    assert_eq!(report.outcome, Outcome::Done, "{report:?}");
    assert_eq!(fs::read(side.join("new")).unwrap(), b"new\n");
    // It has the permission, and finds a reason of its own.
    let proposal: Proposal = decode(&there(&save).stdout).unwrap();
    let error = proposal.refused[0].error.to_string();
    assert!(error.contains("recently-active"), "{error}");
}

/// Any program of the user can write in the repository.
#[test]
fn a_backup_that_somebody_changed_leads_nowhere_else() {
    let shop = Shop::new();
    shop.write("new", "new\n");
    let run = save(&shop);
    let manifest = folder_of(&shop, &run).join("manifest.json");
    let good = fs::read(&manifest).unwrap();
    let text = String::from_utf8(good.clone()).unwrap();
    for wrong in ["../new", "/new", ".git/new", "a/../new", "a/.Git/new"] {
        let other = text.replace("\"path\":\"new\"", &format!("\"path\":{wrong:?}"));
        assert_ne!(other, text);
        fs::write(&manifest, other).unwrap();
        let error = refused(ask(&shop, &restoring(&run))).to_string();
        assert!(
            error.contains("a path that Fleet does not write"),
            "{error}"
        );
    }
    let side = shop.side.to_str().unwrap();
    let other = text.replace(&format!("{side:?}"), &format!("{:?}", shop.main));
    assert_ne!(other, text);
    fs::write(&manifest, other).unwrap();
    let error = refused(ask(&shop, &restoring(&run)));
    assert!(error.to_string().contains("another worktree"), "{error}");
    fs::write(&manifest, &good).unwrap();
    let files = folder_of(&shop, &run).join("files");
    let away = shop.world.path("away");
    fs::rename(&files, &away).unwrap();
    symlink(&away, &files).unwrap();
    refused(ask(&shop, &restoring(&run)));
    assert!(away.join("new").exists() && !shop.at("new").exists());
}

/// Work for a process of its own, which can be stopped at any moment.
struct Job;

impl Job {
    fn perform(folder: &Path) {
        let variable = |name| std::env::var(name).unwrap();
        let wish: Wish = serde_json::from_str(&variable("TEST_WISH")).unwrap();
        let (root, home) = (variable("FLEET_HOME"), folder.join("private"));
        let result = match carry_out(Path::new(&root), &home, &wish) {
            Ok(Answered::Report(report)) => encode(&report),
            Ok(Answered::Proposal(proposal)) => encode(&proposal),
            Err(e) => encode(&Failure::from(e)),
        };
        fs::write(result_of(Path::new(&root)), result.unwrap()).unwrap();
        std::process::exit(0);
    }

    fn command(folder: &Path, root: &Path, wish: &Wish) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["other_process", "--exact", "--nocapture"])
            .env("TEST_JOB", folder)
            .env("TEST_WISH", serde_json::to_string(wish).unwrap())
            .env("FLEET_HOME", root);
        #[cfg(feature = "crash-test")]
        if fleet::crash::skips_flushes() {
            command.env("FLEET_NO_FLUSH", "1");
        }
        command
    }
}

/// Fleet is killed, or somebody else is at work, at each moment of a save and a restore.
#[cfg(feature = "crash-test")]
mod crash_test {
    use std::fs::File;
    use std::io::Write as _;

    use super::*;
    use terminal::{Done, Terminal, each, quickly, until_done};

    const NEW: &[u8] = b"alice made this just now";

    /// One change of each kind that moves in its own way.
    fn start() -> Shop {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let shop = Shop::new();
        shop.write("changed", "new\n");
        shop.write("staged", "staged\n");
        shop.write("added", "added\n");
        shop.git(&["add", "staged", "added"]);
        shop.write("announced", "announced\n");
        shop.git(&["add", "--intent-to-add", "announced"]);
        fs::remove_dir_all(shop.at("deep")).unwrap();
        shop.write("new/a", "a\n");
        shop.write("dist/server/.env", "TOKEN=secret\n");
        chmod(&shop.at("changed"), 0o600);
        shop
    }

    /// The names of all moments of it.
    fn moments(shop: &Shop, wish: &Wish) -> Vec<String> {
        let terminal = begin(shop, wish, "FLEET_PAUSE_AT", "1-");
        let mut names = Vec::new();
        while let Some(name) = terminal.pause() {
            names.push(name);
            terminal.answer("\n");
        }
        assert_eq!(terminal.end().exit, Some(0));
        assert_eq!(result(shop).outcome, Outcome::Done);
        names
    }

    fn begin(shop: &Shop, wish: &Wish, variable: &str, at: &str) -> Terminal {
        let command = Job::command(&shop.world.path(""), &shop.world.root(), wish);
        quickly(command, &[(variable, at.to_owned())])
    }

    fn result(shop: &Shop) -> OperationReport {
        decode(&fs::read(result_of(&shop.world.root())).unwrap()).unwrap()
    }

    /// Does this at the moment with this number, and lets it go on.
    fn during(shop: &Shop, wish: &Wish, at: usize, act: impl FnOnce()) -> Done {
        let terminal = begin(shop, wish, "FLEET_PAUSE_AT", &at.to_string());
        if !terminal.pauses() {
            let done = terminal.end();
            let result = fs::read_to_string(result_of(&shop.world.root()));
            panic!("there is no moment {at}: {} {result:?}", done.screen);
        }
        act();
        terminal.answer("\n");
        terminal.end()
    }

    fn is_all() -> bool {
        std::env::var_os("FLEET_TEST_ALL").is_some()
    }

    /// Scratch-file and folder-flush points of `src/store/dir.rs` whose atomic
    /// write durability is already covered by `tests/store.rs`. Every
    /// `before publishing` and `after publishing` boundary is still kept.
    fn is_scratch_point(name: &str) -> bool {
        matches!(
            name,
            "before making a temporary file"
                | "after making a temporary file"
                | "after writing a part"
                | "after flushing the folder"
                | "before making a folder"
                | "after making a folder"
        )
    }

    /// All meaningful moments (or every moment with `FLEET_TEST_ALL`), for a save
    /// or for the restore after it.
    fn all_of(is_restore: bool) -> Vec<usize> {
        let all = is_all();
        names_of(is_restore)
            .iter()
            .enumerate()
            .filter(|(_, name)| all || !is_scratch_point(name))
            .map(|(index, _)| index + 1)
            .collect()
    }

    /// The moments from the last look until the step is taken, for a save and for a
    /// restore. At the others Fleet only writes in its own journal.
    fn during_the_step() -> Vec<(bool, usize)> {
        let all = is_all();
        let of = |is_restore| {
            let names = names_of(is_restore);
            let at = |name| names.iter().position(|one| one == name).unwrap() + 1;
            let first = at("before a step of an operation");
            let last = at("after a step of an operation");
            (first..=last)
                .filter(move |&idx| all || !is_scratch_point(&names[idx - 1]))
                .map(move |at| (is_restore, at))
        };
        of(false).chain(of(true)).collect()
    }

    fn names_of(is_restore: bool) -> Vec<String> {
        static SAVE_NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        static RESTORE_NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        let cell = if is_restore {
            &RESTORE_NAMES
        } else {
            &SAVE_NAMES
        };
        cell.get_or_init(|| {
            let shop = start();
            let wish = match is_restore {
                true => restoring(&save(&shop)),
                false => saving(&shop),
            };
            let names = moments(&shop, &wish);
            assert!(names.len() > 30, "{names:?}");
            names
        })
        .clone()
    }

    type Version = (u32, i64, i64, Vec<u8>);

    /// Every file and link in the worktree and in the backups, and how often it is there.
    fn everything(shop: &Shop) -> BTreeMap<Version, usize> {
        let mut all = BTreeMap::new();
        for folder in [&shop.side, &shop.main.join(".git/fleet-saved")] {
            let found = files(folder).into_iter();
            for (_, one) in found.filter(|(name, _)| !name.ends_with('/')) {
                *all.entry(one).or_default() += 1;
            }
        }
        all
    }

    /// Each file that somebody made is still there, once.
    fn nothing_is_lost(shop: &Shop, before: &BTreeMap<String, Version>, what: &str) {
        all_are_in(&everything(shop), before, what);
    }

    fn all_are_in(all: &BTreeMap<Version, usize>, before: &BTreeMap<String, Version>, what: &str) {
        for (name, one) in before.iter().filter(|(name, _)| !name.ends_with('/')) {
            // Two files that Git made at the same moment can be the same in everything.
            let count = before.values().filter(|other| *other == one).count();
            assert_eq!(all.get(one), Some(&count), "{what}: {name}");
        }
    }

    /// What a test compares at the end. Git made these folders for a version of the commit.
    fn end(shop: &Shop) -> BTreeMap<String, Version> {
        let mut all = files(&shop.side);
        all.retain(|name, _| !["deep/", "deep/er/"].contains(&&**name));
        all
    }

    fn backups(shop: &Shop) -> Backups {
        let out = shop.world.fleet(&["worktrees", "saved", "--json"]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        decode(&out.stdout).unwrap()
    }

    /// Puts all backups back that have something, until everything is as before.
    fn put_all_back(shop: &Shop, before: &BTreeMap<String, Version>, what: &str) {
        let mut refused = Vec::new();
        for one in backups(shop).backups {
            match ask(shop, &restoring(&one.backup)) {
                Answered::Report(report) => {
                    assert_eq!(report.outcome, Outcome::Done, "{what}: {report:?}");
                }
                Answered::Proposal(proposal) => refused.push(proposal),
            }
        }
        assert_eq!(end(shop), *before, "{what}, refused: {refused:?}");
    }

    fn last_run(shop: &Shop) -> Option<String> {
        let store = shop.world.store();
        let run = store.list("operations/courses").unwrap().pop()?;
        Some(run.strip_suffix(".json").unwrap().to_owned())
    }

    #[test]
    fn a_save_that_is_killed_anywhere_can_be_put_back_exactly() {
        let counted = std::sync::Mutex::new((0, 0));
        let [moved, nothing] = [0, 0].map(std::sync::atomic::AtomicUsize::new);
        let names = names_of(false);
        let last = names
            .iter()
            .position(|one| one == "after changing the index");
        let last = last.unwrap() + 1;
        each(&all_of(false), |&at| {
            let shop = start();
            let (before, was) = (files(&shop.side), status(&shop));
            let killed = begin(&shop, &saving(&shop), "FLEET_CRASH_AT", &at.to_string()).end();
            assert!(killed.signal.is_some(), "{at}: {killed:?}");
            let what = format!("{at} {}", killed.screen.lines().last().unwrap());
            nothing_is_lost(&shop, &before, &what);
            let has_moved = files(&shop.side) != before;
            if let Some(run) = last_run(&shop) {
                let out = shop.world.fleet(&["reconcile", &run, "--json"]);
                let report: OperationReport = decode(&out.stdout).unwrap();
                let step = &report.course.unwrap().steps[0];
                match step.state {
                    StepState::Waiting => assert!(!has_moved, "{what}"),
                    StepState::Done => assert_eq!(status(&shop), "", "{what}"),
                    StepState::Failed => {
                        let error = step.error.as_ref().unwrap().to_string();
                        let text = shop.world.both(&["inspect", &run]).0;
                        let part = "changes are in the backup now";
                        let has_part = step.said.as_ref().is_some_and(|said| said.contains(part));
                        assert_eq!(has_part, has_moved, "{what}: {step:?}");
                        assert_eq!(
                            error.contains("Nothing moved"),
                            !has_moved,
                            "{what}: {error}"
                        );
                        let has_command = text.contains("fleet worktrees restore");
                        assert_eq!(has_command, has_moved, "{what}: {text}");
                        if has_moved {
                            moved.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        } else {
                            nothing.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        }
                    }
                    ref other => panic!("{what}: {other:?}"),
                }
            }
            let is_unstaged = !shop
                .git(&["diff", "--cached", "--name-only"])
                .contains("staged");
            put_all_back(&shop, &before, &what);
            // The index changes last. Before that it brings back what was staged too.
            assert_eq!(is_unstaged, at >= last, "{what}");
            if !is_unstaged {
                assert_eq!(status(&shop), was, "{what}");
            }
            let mut counted = counted.lock().unwrap();
            counted.0 += usize::from(has_moved);
            counted.1 += usize::from(is_unstaged);
        });
        let least_nothing = if is_all() { 5 } else { 2 };
        assert!(moved.into_inner() > 5 && nothing.into_inner() > least_nothing);
        let (moved, unstaged) = counted.into_inner().unwrap();
        assert!(moved > 10 && unstaged > 1, "{moved} {unstaged}");
    }

    #[test]
    fn a_restore_that_is_killed_anywhere_is_finished_by_the_next() {
        each(&all_of(true), |&at| {
            let shop = start();
            let before = files(&shop.side);
            let run = save(&shop);
            let kill = at.to_string();
            let killed = begin(&shop, &restoring(&run), "FLEET_CRASH_AT", &kill).end();
            assert!(killed.signal.is_some(), "{at}: {killed:?}");
            let what = format!("{at} {}", killed.screen.lines().last().unwrap());
            nothing_is_lost(&shop, &before, &what);
            put_all_back(&shop, &before, &what);
        });
    }

    /// Kills it at each moment with this name.
    fn kills(names: &[String], wanted: &str) -> Vec<usize> {
        let names = names.iter().enumerate();
        let found: Vec<_> = names
            .filter(|(_, name)| *name == wanted)
            .map(|(at, _)| at + 1)
            .collect();
        assert!(!found.is_empty(), "{wanted}");
        found
    }

    /// Git makes the file again, as somebody could ask it to when it is gone.
    fn check_out(shop: &Shop) -> bool {
        let is_mine = fs::read(shop.at("changed")).is_ok_and(|text| text == b"new\n");
        if !is_mine {
            shop.git(&["checkout", "--", "changed"]);
        }
        !is_mine
    }

    #[test]
    fn a_version_of_the_commit_that_git_made_again_is_not_in_the_way() {
        let mut all = Vec::new();
        for (is_restore, name) in [
            (false, "after a change moved"),
            (true, "after the version of the commit went aside"),
        ] {
            let found = kills(&names_of(is_restore), name);
            all.extend(found.into_iter().map(|at| (is_restore, at)));
        }
        let again = std::sync::atomic::AtomicUsize::new(0);
        each(&all, |&(is_restore, at)| {
            let shop = start();
            let before = files(&shop.side);
            let wish = match is_restore {
                true => restoring(&save(&shop)),
                false => saving(&shop),
            };
            let kill = |wish: &Wish, at: usize| {
                let killed = begin(&shop, wish, "FLEET_CRASH_AT", &at.to_string()).end();
                assert!(killed.signal.is_some(), "{at}: {killed:?}");
                killed.screen.lines().last().unwrap().to_owned()
            };
            kill(&wish, at);
            let what = format!("restore {is_restore} {at}");
            let run = backups(&shop).backups[0].backup.clone();
            let folder = folder_of(&shop, &run);
            let twice = folder.join("twice/changed");
            let was_made = check_out(&shop);
            if was_made && folder.join("committed/changed").exists() {
                again.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // A newer one still is.
                let text = fs::read(shop.at("changed")).unwrap();
                shop.write("changed", "mine\n");
                let error = refused(ask(&shop, &restoring(&run))).to_string();
                assert!(error.contains("a newer file is at"), "{what}: {error}");
                fs::write(shop.at("changed"), text).unwrap();
                // Stopped once more, just after the old one made room.
                let terminal = begin(&shop, &restoring(&run), "FLEET_PAUSE_AT", "1-");
                let mut count = 0;
                while let Some(name) = terminal.pause() {
                    count += 1;
                    if name == "after the version in the backup made room" {
                        break;
                    }
                    terminal.answer("\n");
                }
                assert!(twice.exists(), "{what} {count}");
                for _ in 0..200 {
                    terminal.answer("\n");
                    if terminal.pause().is_none() {
                        break;
                    }
                }
                assert_eq!(terminal.end().exit, Some(0), "{what}");
                assert_eq!(fs::read(&twice).unwrap(), b"old\n");
            }
            put_all_back(&shop, &before, &what);
        });
        assert!(again.into_inner() > 1);
    }

    /// The files are there, but the disk did not promise to keep them.
    #[test]
    fn a_flush_that_failed_is_told_although_it_is_done() {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        for is_restore in [false, true] {
            let told = std::sync::atomic::AtomicUsize::new(0);
            until_done(60, |at| {
                let shop = start();
                let before = files(&shop.side);
                let wish = match is_restore {
                    true => restoring(&save(&shop)),
                    false => saving(&shop),
                };
                let mut job = Job::command(&shop.world.path(""), &shop.world.root(), &wish);
                let out = job.env("FLEET_FAIL_AT", at.to_string()).output().unwrap();
                let has_failed = String::from_utf8_lossy(&out.stderr).contains("a flush failed");
                let result = fs::read(result_of(&shop.world.root())).unwrap();
                let what = format!("restore {is_restore} {at}");
                if let Ok(report) = decode::<OperationReport>(&result) {
                    let step = &report.course.unwrap().steps[0];
                    if step.state == StepState::Done {
                        assert_eq!(step.said.is_some(), has_failed, "{what}: {step:?}");
                        let count = usize::from(has_failed);
                        told.fetch_add(count, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                nothing_is_lost(&shop, &before, &what);
                has_failed
            });
            assert!(told.into_inner() > 0, "{is_restore}");
        }
    }

    /// Makes a file at each path that is free now, where one of these wants to be. Gives
    /// how many, and the folders that it made for them.
    fn occupy(shop: &Shop, before: &BTreeMap<String, Version>) -> (usize, Vec<PathBuf>) {
        let mut folders = vec![shop.side.clone()];
        let saved = shop.main.join(".git/fleet-saved");
        for run in fs::read_dir(&saved).into_iter().flatten() {
            let run = run.unwrap().path();
            if run.join("manifest.json").exists() {
                folders.extend(["files", "committed"].map(|name| run.join(name)));
            }
        }
        let names = before.keys().filter(|name| !name.ends_with('/'));
        let names: Vec<_> = names.map(String::as_str).chain(["deep/er/one"]).collect();
        let (mut made, mut around) = (0, Vec::new());
        for path in folders
            .iter()
            .flat_map(|one| names.iter().map(|name| one.join(name)))
        {
            if fs::symlink_metadata(&path).is_err() {
                let above = path.ancestors().skip(1);
                let new: Vec<_> = above.take_while(|folder| !folder.exists()).collect();
                around.extend(new.into_iter().rev().map(Path::to_owned));
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, NEW).unwrap();
                made += 1;
            }
        }
        (made, around)
    }

    fn news(shop: &Shop) -> usize {
        let all = everything(shop).into_iter();
        let new = all.filter(|((.., contents), _)| contents == NEW);
        new.map(|(_, count)| count).sum()
    }

    /// Takes all of these files away again.
    fn clear(folder: &Path) {
        for entry in fs::read_dir(folder).into_iter().flatten() {
            let path = entry.unwrap().path();
            let stat = fs::symlink_metadata(&path).unwrap();
            if stat.is_dir() {
                clear(&path);
            } else if stat.is_file() && fs::read(&path).unwrap() == NEW {
                fs::remove_file(&path).unwrap();
            }
        }
    }

    #[test]
    fn a_new_file_is_never_overwritten_wherever_and_whenever_it_comes() {
        each(&during_the_step(), |&(is_restore, at)| {
            let shop = start();
            let before = files(&shop.side);
            let wish = match is_restore {
                true => restoring(&save(&shop)),
                false => saving(&shop),
            };
            let (mut made, mut around) = (0, Vec::new());
            let done = during(&shop, &wish, at, || {
                (made, around) = occupy(&shop, &before);
            });
            let what = format!("restore {is_restore} {at} {}", done.screen);
            assert_eq!(done.exit, Some(0), "{what}");
            nothing_is_lost(&shop, &before, &what);
            assert_eq!(news(&shop), made, "{what}");
            clear(&shop.side);
            clear(&shop.main.join(".git/fleet-saved"));
            // The folders too, from the inside out. Those of Fleet itself stay.
            for folder in around.iter().rev() {
                let _ = fs::remove_dir(folder);
            }
            put_all_back(&shop, &before, &what);
        });
    }

    /// Somebody goes on with a file that the save put there, just before it goes aside.
    #[test]
    fn what_somebody_edits_during_a_restore_stays_where_it_is() {
        let names = names_of(true).into_iter().enumerate();
        let is_it = |name: &str| name == "before the version of the commit goes aside";
        let all: Vec<_> = names
            .filter(|(_, name)| is_it(name))
            .map(|(at, _)| at + 1)
            .collect();
        assert_eq!(all.len(), 3);
        each(&all, |&at| {
            let shop = start();
            let before = files(&shop.side);
            let run = save(&shop);
            let mut edited = Vec::new();
            let done = during(&shop, &restoring(&run), at, || {
                for name in ["changed", "deep/er/one", "staged"] {
                    if fs::read(shop.at(name)).is_ok_and(|text| text == b"old\n") {
                        shop.write(name, "old, and more\n");
                        edited.push(name);
                    }
                }
            });
            assert_eq!(done.exit, Some(0), "{at}");
            let course = result(&shop).course.unwrap();
            let error = course.steps[0].error.as_ref().unwrap().to_string();
            assert!(error.contains("It is there again"), "{at}: {error}");
            assert!(!edited.is_empty());
            for name in edited {
                let text = fs::read(shop.at(name)).unwrap();
                assert_eq!(text, b"old, and more\n", "{at}: {name}");
            }
            nothing_is_lost(&shop, &before, &at.to_string());
        });
    }

    /// After the last look at everything, and before the backup has its list.
    #[test]
    fn what_changes_just_before_the_first_move_stops_all_of_it() {
        let names = names_of(false);
        let at = names
            .iter()
            .position(|one| one == "before a step of an operation");
        let shop = start();
        let done = during(&shop, &saving(&shop), at.unwrap() + 1, || {
            shop.write("changed", "newer\n");
        });
        assert_eq!(done.exit, Some(0), "{}", done.screen);
        let step = result(&shop).course.unwrap().steps[0].clone();
        assert_eq!(step.state, StepState::Failed, "{step:?}");
        assert_eq!(fs::read(shop.at("changed")).unwrap(), b"newer\n");
        assert!(shop.at("added").exists() && shop.at("new").exists());
        assert!(last_run(&shop).is_none_or(|run| {
            let run = run.parse().unwrap();
            !folder_of(&shop, &run).join("manifest.json").exists()
        }));
    }

    /// The disk with the backup is away when somebody asks how it ended, and later a part
    /// of the backup cannot be read.
    #[test]
    fn what_nobody_could_look_at_has_the_right_advice_later() {
        let names = names_of(false);
        for (moment, least) in [
            ("before a change moves", "at least 0 of"),
            ("after a change moved", "at least 1 of"),
        ] {
            let at = names.iter().position(|one| one == moment).unwrap() + 1;
            let shop = start();
            let before = files(&shop.side);
            let killed = begin(&shop, &saving(&shop), "FLEET_CRASH_AT", &at.to_string());
            assert!(killed.end().signal.is_some());
            let run = last_run(&shop).unwrap();
            let look = || {
                let out = shop.world.fleet(&["reconcile", &run, "--json"]);
                let report: OperationReport = decode(&out.stdout).unwrap();
                let step = report.course.unwrap().steps[0].clone();
                (step, report.can_be_partial)
            };
            let (here, away) = (shop.main.clone(), shop.world.path("away"));
            fs::rename(&here, &away).unwrap();
            let (unknown, _) = look();
            assert_eq!(unknown.state, StepState::Unknown, "{unknown:?}");
            let error = unknown.error.unwrap().to_string();
            assert!(error.contains("Its disk can be away"), "{error}");
            fs::rename(&away, &here).unwrap();
            // A folder in the backup that nobody can look in now.
            let is_root = rustix::process::geteuid().is_root();
            let deep = folder_of(&shop, &run.parse().unwrap()).join("committed/deep");
            chmod(&deep, 0o000);
            let (failed, judged) = look();
            chmod(&deep, 0o700);
            assert_eq!(failed.state, StepState::Failed, "{failed:?}");
            // Root can look in it, and then sees that nothing moved.
            if !is_root {
                let error = failed.error.unwrap().to_string();
                assert!(error.contains("can be put back"), "{error}");
                let said = failed.said.unwrap();
                assert!(said.starts_with(least), "{said}");
                assert_eq!(judged, Some(vec![true]));
            }
            put_all_back(&shop, &before, "the disk is back");
        }
    }

    #[test]
    fn what_somebody_stages_or_commits_during_a_save_stays() {
        let names = names_of(false);
        let at = names
            .iter()
            .position(|one| one == "before changing the index");
        let at = at.unwrap() + 1;
        each(&[false, true], |&is_commit| {
            let shop = start();
            let before = files(&shop.side);
            let done = during(&shop, &saving(&shop), at, || {
                shop.write("staged", "mine\n");
                shop.git(&["add", "staged"]);
                if is_commit {
                    shop.git(&["commit", "-qm", "mine", "staged"]);
                }
            });
            assert_eq!(done.exit, Some(0), "{}", done.screen);
            let course = result(&shop).course.unwrap();
            let error = course.steps[0].error.as_ref().unwrap().to_string();
            assert!(error.contains("somebody staged or committed"), "{error}");
            assert_eq!(shop.git(&["show", ":staged"]).trim(), "mine");
            assert_eq!(fs::read(shop.at("staged")).unwrap(), b"mine\n");
            nothing_is_lost(&shop, &before, "staged by somebody");
        });
    }

    #[test]
    fn a_folder_that_becomes_a_link_leads_nowhere() {
        each(&during_the_step(), |&(is_restore, at)| {
            let shop = start();
            let outside = shop.world.path("outside");
            for name in [".env", "er/one", "a"] {
                write(&outside.join(name), "theirs\n");
            }
            let before = files(&shop.side);
            let wish = match is_restore {
                true => restoring(&save(&shop)),
                false => saving(&shop),
            };
            let theirs = snapshot(&outside);
            let away = shop.world.path("away");
            fs::create_dir(&away).unwrap();
            let done = during(&shop, &wish, at, || {
                for (number, name) in ["dist/server", "deep", "new"].iter().enumerate() {
                    // It can be gone at this moment.
                    let _ = fs::rename(shop.at(name), away.join(number.to_string()));
                    symlink(&outside, shop.at(name)).unwrap();
                }
            });
            let what = format!("restore {is_restore} {at} {}", done.screen);
            assert_eq!(done.exit, Some(0), "{what}");
            assert_eq!(snapshot(&outside), theirs, "{what}");
            let mut all = everything(&shop);
            for (name, one) in files(&away) {
                if !name.ends_with('/') {
                    *all.entry(one).or_default() += 1;
                }
            }
            all_are_in(&all, &before, &what);
        });
    }

    /// A program that has a file open goes on with that file, wherever it is.
    #[test]
    fn what_is_written_during_the_move_is_never_lost() {
        each(&during_the_step(), |&(is_restore, at)| {
            let shop = start();
            let wish = match is_restore {
                true => restoring(&save(&shop)),
                false => saving(&shop),
            };
            let mut open = Vec::new();
            let done = during(&shop, &wish, at, || {
                for name in ["changed", "staged", "added", "new/a", "dist/server/.env"] {
                    let file = File::options().append(true).open(shop.at(name));
                    let Ok(mut file) = file else { continue };
                    let mut text = fs::read(shop.at(name)).unwrap();
                    let line = format!("two of {name}\n");
                    file.write_all(line.as_bytes()).unwrap();
                    text.extend(format!("{line}three\n").bytes());
                    open.push((name, file, text));
                }
            });
            let what = format!("restore {is_restore} {at} {}", done.screen);
            assert_eq!(done.exit, Some(0), "{what}");
            for (name, mut file, text) in open {
                file.write_all(b"three\n").unwrap();
                let all = everything(&shop);
                let found = all.keys().filter(|one| one.3 == text).count();
                assert_eq!(found, 1, "{what}: {name}");
            }
        });
    }
}
