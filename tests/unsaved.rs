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
use fleet::model::{SourceState, Staged, Unsaved, UnsavedKind};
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
}
