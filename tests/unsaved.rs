//! `fleet worktrees changes`: what is in a worktree that no commit has.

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

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::symlink;
use std::process::{Command, Stdio};

use fleet::contract::{Message, decode, encode};
use fleet::error::ErrorCode;
use fleet::measure::clock;
use fleet::model::{
    ABOUT, BackupRecord, Committed, Digest, Form, Manifest, RunId, SavedEntry, SourceState, Staged,
    Unsaved, UnsavedKind,
};
use fleet::worktrees::backup::{BackupContents, Backups};
use fleet::worktrees::changes::{WorktreeChanges, answer};
use repository::{git, repository};
use route::{Two, perform};
use shop::{Shop, write};
use world::*;

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

fn look(shop: &Shop) -> WorktreeChanges {
    shop.here(clock, |here| answer(here, &shop.id, &mut |_| Ok(())))
        .unwrap()
}

fn all(seen: &WorktreeChanges) -> &[Unsaved] {
    &seen.changes.data().unwrap().changes
}

fn named<'a>(seen: &'a WorktreeChanges, path: &str) -> &'a Unsaved {
    let mut all = all(seen).iter();
    all.find(|one| one.path == path)
        .unwrap_or_else(|| panic!("{path} is not in {seen:?}"))
}

#[test]
fn it_shows_everything_that_no_commit_has_and_nothing_else() {
    use UnsavedKind::*;
    let shop = Shop::new();
    assert_eq!(all(&look(&shop)), []);
    shop.change_everything();
    let before = snapshot(&shop.world.path(""));

    let id = shop.id.as_str();
    let (text, out) = shop.world.both(&["worktrees", "changes", id]);
    assert_eq!(out.status.code(), Some(0), "{text}");
    let seen: WorktreeChanges = decode(&out.stdout).unwrap();
    assert_eq!(seen.changes.state(), SourceState::Complete, "{seen:?}");
    let found: Vec<_> = all(&seen)
        .iter()
        .map(|one| (&*one.path, one.kind, one.staged, one.is_folder))
        .collect();
    let (no, yes) = (Staged::No, Staged::Yes);
    let expected = [
        (".env", Ignored, no, false),
        ("added", New, yes, false),
        ("announced", New, yes, false),
        ("changed", Changed, no, false),
        ("conf/local.db", Ignored, no, false),
        ("dead", New, no, false),
        ("deep/er/one", Deleted, no, false),
        ("dist/server/.env", Ignored, no, false),
        ("gone", Deleted, no, false),
        ("link", Changed, no, false),
        ("new", New, no, true),
        ("run.sh", Changed, no, false),
        ("staged", Changed, yes, false),
        ("unlisted", Changed, yes, false),
    ];
    assert_eq!(found, expected);
    let list = seen.changes.data().unwrap();
    let head = shop.git(&["rev-parse", "HEAD"]);
    assert_eq!(list.head.as_deref(), Some(&*head));
    assert_eq!(list.branch.as_deref(), Some("side"));
    assert_eq!(named(&seen, "gone").disk_bytes, None);
    assert!(named(&seen, "new").disk_bytes.unwrap() >= 3 * 512);
    let sum: u64 = found
        .iter()
        .filter_map(|one| named(&seen, one.0).disk_bytes)
        .sum();
    assert_eq!(list.disk_bytes, sum);

    for part in [
        "new/\n",
        "added  (staged)",
        "deep/er/one",
        "14 in no commit",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    for part in ["TOKEN", "secret", "node_modules", "app.js"] {
        assert!(
            !text.contains(part) && !stdout(&out).contains(part),
            "{part}"
        );
    }
    // It stores nothing, and touches nothing.
    assert_eq!(snapshot(&shop.world.path("")), before);
}

#[test]
fn a_version_that_only_the_index_has_is_told() {
    let shop = Shop::new();
    for name in ["changed", "staged", "added"] {
        shop.write(name, "staged\n");
        shop.git(&["add", name]);
    }
    shop.write("changed", "later\n");
    fs::remove_file(shop.at("added")).unwrap();
    // A file that stays, while the next commit deletes it, is no version of its own.
    shop.git(&["rm", "--quiet", "--cached", "same"]);
    let seen = look(&shop);
    for (name, staged) in [
        ("changed", Staged::Other),
        ("added", Staged::Other),
        ("staged", Staged::Yes),
        ("same", Staged::Yes),
    ] {
        assert_eq!(named(&seen, name).staged, staged, "{name}");
    }
    let text = shop
        .world
        .both(&["worktrees", "changes", shop.id.as_str()])
        .0;
    assert!(text.contains("another version is staged"), "{text}");
}

/// `lstat` over a link would find the file of somebody else.
/// A file of which Git was told to look away has other contents, and Git says nothing.
#[test]
fn what_git_says_nothing_about_is_told() {
    let shop = Shop::new();
    shop.git(&["update-index", "--skip-worktree", "changed"]);
    shop.git(&["update-index", "--assume-unchanged", "same"]);
    for name in ["changed", "same"] {
        shop.write(name, "new\n");
    }
    fs::write(shop.main.join(".git/info/attributes"), "gone filter=odd\n").unwrap();
    let args = ["worktrees", "changes", shop.id.as_str()];
    let (text, out) = shop.world.both(&args);
    let seen: WorktreeChanges = decode(&out.stdout).unwrap();
    assert_eq!(all(&seen), []);
    let hidden = &seen.changes.data().unwrap().hidden;
    assert_eq!(
        (hidden.count, &*hidden.first),
        (3, &["changed", "same", "gone"].map(String::from)[..])
    );
    assert!(text.contains("what changed in 3 of the files"), "{text}");
    assert!(!text.contains("Everything"), "{text}");
}

#[test]
fn what_is_behind_a_link_is_not_in_the_worktree() {
    let shop = Shop::new();
    let outside = shop.world.path("outside");
    write(&outside.join("er/one"), "theirs\n");
    fs::remove_dir_all(shop.at("deep")).unwrap();
    symlink(&outside, shop.at("deep")).unwrap();
    symlink(&outside, shop.at("dist")).unwrap();
    let seen = look(&shop);
    assert_eq!(named(&seen, "deep/er/one").kind, UnsavedKind::Deleted);
    assert_eq!(named(&seen, "deep").kind, UnsavedKind::New);
    assert!(!named(&seen, "deep").is_folder);
    assert_eq!(all(&seen).len(), 2);
}

/// Git only says that the file is gone, and nothing about what is in its place.
#[test]
fn what_came_in_the_place_of_a_file_is_told() {
    let shop = Shop::new();
    for name in ["changed", "gone", "staged", "same"] {
        fs::remove_file(shop.at(name)).unwrap();
    }
    shop.write("changed/deep/new", "new\n");
    shop.write("gone/.env", "TOKEN=secret\n");
    shop.git(&["rm", "--quiet", "--cached", "staged"]);
    shop.write("staged/new", "new\n");
    fs::create_dir(shop.at("same")).unwrap();
    let id = shop.id.as_str();
    let text = shop.world.both(&["worktrees", "changes", id]).0;
    let seen = look(&shop);
    let (no, yes) = (Staged::No, Staged::Yes);
    let names = [("changed", no), ("gone", no), ("same", no), ("staged", yes)];
    for (name, staged) in names {
        let one = named(&seen, name);
        let expected = (UnsavedKind::Changed, true, staged);
        assert_eq!((one.kind, one.is_folder, one.staged), expected, "{name}");
        assert!(name == "same" || one.disk_bytes.unwrap() >= 512, "{one:?}");
        assert!(text.contains(&format!("{name}/")), "{text}");
    }
    assert_eq!(all(&seen).len(), 4);

    // Git looks in it itself if the index has something there.
    shop.git(&["rm", "--quiet", "--cached", "changed"]);
    shop.git(&["add", "changed/deep/new"]);
    shop.write("changed/other", "other\n");
    let seen = look(&shop);
    let expected = [
        ("changed", UnsavedKind::Deleted),
        ("changed/deep/new", UnsavedKind::New),
        ("changed/other", UnsavedKind::New),
    ];
    for (name, kind) in expected {
        let one = named(&seen, name);
        assert_eq!((one.kind, one.is_folder), (kind, false), "{name}");
    }
    assert_eq!(all(&seen).len(), 6);

    // A folder that Git does not follow any more is there once, with all that is in it.
    shop.git(&["rm", "--quiet", "-r", "--cached", "deep"]);
    let seen = look(&shop);
    assert_eq!(named(&seen, "deep").kind, UnsavedKind::New);
    let one = named(&seen, "deep/er/one");
    assert_eq!((one.kind, one.disk_bytes), (UnsavedKind::Deleted, None));
}

/// On most disks of a Mac both names lead to the same file, and only one of them is there.
#[test]
fn a_file_with_a_new_name_in_other_capitals_is_not_also_the_old_one() {
    let shop = Shop::new();
    shop.git(&["mv", "changed", "Changed"]);
    shop.git(&["mv", "deep", "other"]);
    shop.git(&["mv", "other", "Deep"]);
    let seen = look(&shop);
    let found: Vec<_> = all(&seen)
        .iter()
        .map(|one| (&*one.path, one.kind))
        .collect();
    let (new, deleted) = (UnsavedKind::New, UnsavedKind::Deleted);
    let expected = [
        ("Changed", new),
        ("Deep/er/one", new),
        ("changed", deleted),
        ("deep/er/one", deleted),
    ];
    assert_eq!(found, expected);
}

/// Git reads the accent of a file on a Mac as one letter, and then it takes the folder for
/// the file that is gone, and says nothing about what is in it.
#[cfg(target_os = "macos")]
#[test]
fn what_came_in_the_place_of_a_file_in_another_spelling_is_a_problem() {
    let shop = Shop::new();
    let (file, folder) = ("caf\u{e9}", "cafe\u{301}");
    shop.write(file, "old\n");
    shop.git(&["add", "."]);
    shop.git(&["commit", "-qm", "one more"]);
    fs::remove_file(shop.at(file)).unwrap();
    shop.write(&format!("{folder}/new"), "new\n");
    let seen = look(&shop);
    assert_eq!(named(&seen, file).kind, UnsavedKind::Deleted);
    assert_eq!(seen.changes.state(), SourceState::Partial);
    let problem = seen.changes.problems()[0].error.to_string();
    assert!(problem.contains("came in its place"), "{problem}");

    // If Git tells about the other one too, there is nothing more to say.
    shop.git(&["config", "core.precomposeUnicode", "false"]);
    let seen = look(&shop);
    assert_eq!(named(&seen, folder).kind, UnsavedKind::New);
    assert_eq!(seen.changes.state(), SourceState::Complete);
}

/// Git says that the commit has an empty file with that name.
#[test]
fn a_file_that_was_only_announced_and_is_gone_is_told() {
    let shop = Shop::new();
    shop.write("empty", "");
    shop.git(&["add", "empty"]);
    shop.git(&["commit", "--quiet", "-m", "empty"]);
    shop.write("announced", "");
    shop.git(&["add", "--intent-to-add", "announced"]);
    for name in ["empty", "announced"] {
        fs::remove_file(shop.at(name)).unwrap();
    }
    let seen = look(&shop);
    let of = |name| {
        let one = named(&seen, name);
        (one.kind, one.staged, one.disk_bytes)
    };
    assert_eq!(of("empty"), (UnsavedKind::Deleted, Staged::No, None));
    assert_eq!(of("announced"), (UnsavedKind::New, Staged::Other, None));
}

/// Git refuses to check such a commit out, but not to go to it.
#[test]
fn a_name_in_the_commit_that_leads_out_of_the_worktree_is_told_and_not_followed() {
    let shop = Shop::new();
    write(&shop.world.path("evil"), "theirs\n");
    shop.go_to_commit_with(&["..", "evil"]);
    let before = shop
        .world
        .path("evil")
        .metadata()
        .unwrap()
        .modified()
        .unwrap();
    let seen = look(&shop);
    assert_eq!(seen.changes.state(), SourceState::Partial);
    let problem = &seen.changes.problems()[0].error;
    assert_eq!(problem.code, ErrorCode::UnsafePath);
    assert!(problem.to_string().contains("../evil"), "{problem}");
    assert!(all(&seen).iter().all(|one| !one.path.contains("evil")));
    let after = shop
        .world
        .path("evil")
        .metadata()
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(before, after);
}

#[test]
fn a_conflict_is_one_change() {
    let shop = Shop::new();
    let blob = shop.git(&["rev-parse", "HEAD:changed"]);
    let mut git = Command::new("/usr/bin/git");
    git.arg("-C")
        .arg(&shop.side)
        .args(["update-index", "--index-info"]);
    let mut git = git.stdin(Stdio::piped()).spawn().unwrap();
    let none = "0".repeat(40);
    let lines = [1, 2, 3].map(|stage| format!("100644 {blob} {stage}\tchanged\n"));
    let text = format!("0 {none}\tchanged\n") + &lines.concat();
    git.stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(git.wait().unwrap().success());
    let seen = look(&shop);
    assert_eq!(named(&seen, "changed").kind, UnsavedKind::Conflicted);
    assert_eq!(all(&seen).len(), 1);
}

/// A Mac refuses such a name itself.
#[cfg(target_os = "linux")]
#[test]
fn a_name_that_is_no_text_is_counted() {
    use std::os::unix::ffi::OsStrExt as _;
    let shop = Shop::new();
    let name = std::ffi::OsStr::from_bytes(b"odd\xff");
    fs::write(shop.side.join(name), "").unwrap();
    let seen = look(&shop);
    assert_eq!(seen.changes.state(), SourceState::Partial);
    assert!(
        seen.changes.problems()[0]
            .error
            .to_string()
            .contains("UTF-8")
    );
}

#[test]
fn a_worktree_that_nobody_knows_is_an_error_and_one_that_is_broken_says_why() {
    let shop = Shop::new();
    let unknown = ["worktrees", "changes", "0123456789ab"];
    assert_eq!(shop.world.error(&unknown).0, ErrorCode::InvalidValue);
    for wrong in [&unknown[..2], &["worktrees", "changes", "x"]] {
        assert_eq!(shop.world.error(wrong).0, ErrorCode::Usage);
    }
    fs::write(shop.at(".git"), "gitdir: /nowhere\n").unwrap();
    let known = ["worktrees", "changes", shop.id.as_str()];
    let (text, out) = shop.world.both(&known);
    assert_eq!(out.status.code(), Some(1), "{text}");
    let seen: WorktreeChanges = decode(&out.stdout).unwrap();
    assert_eq!(seen.changes.state(), SourceState::Failed);
}

#[test]
fn more_than_fits_is_never_cut_in_silence() {
    let shop = Shop::new();
    for number in 0..9000 {
        fs::write(shop.at(&format!("new-{number:04}")), "").unwrap();
    }
    let seen = look(&shop);
    let list = seen.changes.data().unwrap();
    assert!(list.left_out > 0);
    assert_eq!(list.changes.len() + list.left_out as usize, 9000);
    assert_eq!(seen.changes.state(), SourceState::Partial);
    encode(&seen).unwrap();
}

#[test]
fn a_paired_computer_shows_its_own_changes() {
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
        let out = two.fleet(&two.desk, &args);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        out.stdout
    };
    there(&["worktrees", "--refresh"]);
    write(&side.join("new"), "");
    let id = fleet::model::CheckoutId::of(side.to_str().unwrap());
    let seen: WorktreeChanges = decode(&there(&["worktrees", "changes", id.as_str()])).unwrap();
    assert_eq!(all(&seen)[0].path, "new");
}

fn saved(shop: &Shop) -> (String, Option<i32>, Backups) {
    let (text, out) = shop.world.both(&["worktrees", "saved"]);
    (text, out.status.code(), decode(&out.stdout).unwrap())
}

/// A backup as `save` makes it, of a file that was changed, one that was deleted, and
/// a new one.
fn backup(shop: &Shop, number: u8) -> BackupRecord {
    let backup = RunId::from_random([number; 16]);
    let folder = shop.main.join(format!(".git/fleet-saved/{backup}"));
    let committed = Committed {
        object: shop.git(&["rev-parse", "HEAD:gone"]),
        form: Form::File,
        bytes: 4,
        digest: Digest::of(b"old\n"),
    };
    let entry = |path: &str, kind, committed| SavedEntry {
        path: path.into(),
        kind,
        is_folder: false,
        was_staged: false,
        disk_bytes: (kind != UnsavedKind::Deleted).then_some(4096),
        committed,
    };
    let path = shop.side.to_str().unwrap().to_owned();
    let manifest = Manifest {
        about: ABOUT.into(),
        backup: backup.clone(),
        saved_at_ms: number.into(),
        worktree: shop.id.clone(),
        path: path.clone(),
        branch: Some("side".into()),
        head: None,
        entries: vec![
            entry("changed", UnsavedKind::Changed, Some(committed.clone())),
            entry("gone", UnsavedKind::Deleted, Some(committed)),
            entry("new", UnsavedKind::New, None),
        ],
    };
    write(&folder.join("files/changed"), "new\n");
    write(&folder.join("files/new"), "new\n");
    fs::create_dir(folder.join("committed")).unwrap();
    fs::write(folder.join("manifest.json"), encode(&manifest).unwrap()).unwrap();
    let record = BackupRecord {
        backup: backup.clone(),
        folder: folder.to_str().unwrap().into(),
        path,
        saved_at_ms: number.into(),
    };
    let store = shop.world.store();
    let name = format!("backups/{backup}.json");
    store.create(&name, &encode(&record).unwrap()).unwrap();
    record
}

#[test]
fn it_tells_which_backups_there_are_and_what_is_still_in_them() {
    let shop = Shop::new();
    let (text, code, seen) = saved(&shop);
    assert_eq!((code, seen.backups.len()), (Some(0), 0), "{text}");
    let (old, new) = (backup(&shop, 1), backup(&shop, 2));
    // One went back to the worktree, and of the other the deletion.
    let folder = std::path::Path::new(&old.folder);
    fs::remove_file(folder.join("files/new")).unwrap();
    write(&folder.join("committed/gone"), "old\n");
    let before = snapshot(&shop.world.path(""));
    let (text, code, seen) = saved(&shop);
    assert_eq!(code, Some(0), "{text}");
    let of = |record: &BackupRecord| {
        let one = seen.backups.iter().find(|one| one.backup == record.backup);
        one.unwrap().contents.clone().unwrap()
    };
    assert_eq!(seen.backups[0].backup, new.backup);
    assert_eq!(
        of(&new),
        BackupContents {
            branch: Some("side".into()),
            head: None,
            changes: 3,
            left: 3,
            left_bytes: 8192,
        }
    );
    assert_eq!((of(&old).left, of(&old).left_bytes), (1, 4096));
    assert!(text.contains(&new.folder), "{text}");
    assert!(text.contains("1 of 3 changes"), "{text}");
    assert_eq!(snapshot(&shop.world.path("")), before);
}

#[test]
fn a_backup_that_cannot_be_read_does_not_hide_the_others() {
    let shop = Shop::new();
    let [gone, broken, _] = [1, 2, 3].map(|number| backup(&shop, number));
    // A project that was thrown away takes its backups with it. That is no failure.
    fs::remove_dir_all(&gone.folder).unwrap();
    let (text, code, seen) = saved(&shop);
    assert_eq!(code, Some(0), "{text}");
    let problem = seen.backups[2].problem.as_ref().unwrap();
    assert_eq!(problem.code, ErrorCode::MissingFile);
    // A link would lead to files that are not in the backup.
    let files = std::path::Path::new(&broken.folder).join("files");
    fs::remove_dir_all(&files).unwrap();
    symlink(&shop.main, &files).unwrap();
    let (text, code, seen) = saved(&shop);
    assert_eq!(code, Some(1), "{text}");
    assert!(seen.backups[0].contents.is_some());
    assert!(seen.backups[1].contents.is_none(), "{text}");
}

#[test]
fn a_damaged_record_does_not_hide_the_others() {
    let shop = Shop::new();
    let [one, two, three] = [1, 2, 3].map(|number| backup(&shop, number));
    let record = |of: &BackupRecord| {
        let name = format!("backups/{}.json", of.backup);
        shop.world.root().join(name)
    };
    let good = fs::read(record(&two)).unwrap();
    for wrong in [b"{".to_vec(), Vec::new(), fs::read(record(&three)).unwrap()] {
        fs::write(record(&two), &wrong).unwrap();
        let (text, code, seen) = saved(&shop);
        assert_eq!((code, seen.backups.len()), (Some(1), 3), "{text}");
        for other in [&one, &three] {
            let other = seen.backups.iter().find(|seen| seen.backup == other.backup);
            assert!(other.unwrap().contents.is_some(), "{text}");
        }
        let damaged = seen.backups.iter().find(|seen| seen.backup == two.backup);
        let problem = damaged.unwrap().problem.as_ref().unwrap().to_string();
        let place = format!("fleet-saved/{}", two.backup);
        assert!(problem.contains(&place), "{problem}");
        assert!(text.contains(two.backup.as_str()), "{text}");
    }
    fs::write(record(&two), good).unwrap();
    assert_eq!(saved(&shop).1, Some(0));
}

/// The fields and values that a client can count on, and no others.
#[test]
fn clients_can_rely_on_this_document() {
    fn keeps<T: Message>(promised: &[u8]) {
        let read: T = decode(promised).unwrap();
        let [now, promised] = [&encode(&read).unwrap()[..], promised]
            .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap());
        assert_eq!(now, promised);
    }
    keeps::<WorktreeChanges>(include_bytes!("client/worktree-changes.json"));
    keeps::<Backups>(include_bytes!("client/backups.json"));
}
