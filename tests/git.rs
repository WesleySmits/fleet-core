//! Reading a repository starts none of its programs, changes nothing and knows
//! the same as Git does.

#[allow(dead_code)]
#[path = "support/repository.rs"]
mod repository;
#[allow(dead_code)]
mod support;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fleet::error::ErrorCode;
use fleet::git::{Git, Quiet, dirs, operation};
use fleet::model::GitOperation;
use repository::{ask, commit, git, make_slow, repository};
use tempfile::TempDir;
use world::{chmod, snapshot};

fn scratch() -> (TempDir, PathBuf) {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().canonicalize().unwrap();
    (scratch, path)
}

fn reader() -> Git {
    Git::find(Default::default()).unwrap()
}

/// A program that leaves a sign, and passes its input on.
fn program(at: &Path, sign: &Path) -> String {
    let script = format!("#!/bin/sh\necho x >> '{}'\ncat\n", sign.display());
    fs::write(at, script).unwrap();
    chmod(at, 0o755);
    at.display().to_string()
}

#[test]
fn a_repository_cannot_start_a_program() {
    let (_scratch, path) = scratch();
    let (shop, sign) = (path.join("shop"), path.join("sign"));
    repository(&shop);
    let evil = program(&path.join("evil"), &sign);
    fs::write(
        shop.join(".gitattributes"),
        "* filter=x=y diff=z\nb filter=w\n",
    )
    .unwrap();
    fs::write(shop.join("b"), "b\n").unwrap();
    // A name that is no text.
    let inside = shop.join("inside");
    fs::create_dir(&inside).unwrap();
    fs::write(inside.join(".gitattributes"), b"c filter=v\xff\n").unwrap();
    fs::write(inside.join("c"), "c\n").unwrap();
    commit(&shop);
    let hooks = path.join("hooks");
    fs::create_dir(&hooks).unwrap();
    program(&hooks.join("post-index-change"), &sign);
    for (name, value) in [
        ("filter.x=y.clean", &*evil),
        ("filter.x=y.required", "true"),
        ("filter.w.process", &evil),
        ("filter.w.required", "true"),
        ("core.fsmonitor", &evil),
        ("core.hooksPath", hooks.to_str().unwrap()),
        ("core.sshCommand", &evil),
        ("core.pager", &evil),
        ("diff.external", &evil),
        ("diff.z.textconv", &evil),
        ("gpg.program", &evil),
        ("log.showSignature", "true"),
        ("status.submoduleSummary", "true"),
    ] {
        git(&shop, &["config", name, value]);
    }
    let settings = shop.join(".git/config");
    let odd = [
        &b"[filter \"v\xff\"]\n\tclean = "[..],
        evil.as_bytes(),
        b"\n",
    ]
    .concat();
    fs::write(&settings, [fs::read(&settings).unwrap(), odd].concat()).unwrap();
    // The same size at another time, so that Git has to read the contents.
    let touch = || {
        for name in ["a", "b", "inside/c"] {
            let file = fs::File::options().write(true).open(shop.join(name));
            let long_ago = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
            file.unwrap().set_modified(long_ago).unwrap();
        }
    };
    touch();
    let before = snapshot(&path);
    let status = reader().status(&shop).unwrap();
    assert_eq!((status.changed, status.staged, status.untracked), (0, 0, 0));
    let head = status.head.unwrap();
    let times = reader().commit_times(&shop, &[&*head].into()).unwrap();
    assert_eq!(times[&head], 1_700_000_000_000);
    assert_eq!(reader().worktrees(&shop).unwrap().all.len(), 1);
    assert_eq!(snapshot(&path), before);
    assert!(!sign.exists());

    // And they do run for everybody else, each one.
    ask(&shop, &["status", "a", "b"]);
    assert!(sign.exists());
    fs::remove_file(&sign).unwrap();
    touch();
    ask(&shop, &["-c", "core.fsmonitor=false", "status", "inside"]);
    assert!(sign.exists());
}

#[test]
fn a_checkout_cannot_say_that_its_files_are_elsewhere() {
    let (_scratch, path) = scratch();
    let (shop, side, clean) = (path.join("shop"), path.join("side"), path.join("clean"));
    repository(&shop);
    git(&shop, &["worktree", "add", side.to_str().unwrap()]);
    fs::create_dir(&clean).unwrap();
    fs::write(clean.join("a"), "a\n").unwrap();
    git(&shop, &["config", "core.worktree", clean.to_str().unwrap()]);
    git(&shop, &["config", "extensions.worktreeConfig", "true"]);
    let own = shop.join(".git/worktrees/side/config.worktree");
    fs::write(own, format!("[core]\nworktree = {clean:?}\n")).unwrap();
    for checkout in [&shop, &side] {
        assert_eq!(reader().status(checkout).unwrap().untracked, 0);
        fs::write(checkout.join("a"), "changed\n").unwrap();
        fs::write(checkout.join("new"), "").unwrap();
        let status = reader().status(checkout).unwrap();
        assert_eq!((status.changed, status.untracked), (1, 1), "{checkout:?}");
    }
}

#[test]
fn a_folder_that_git_cannot_open_is_not_clean() {
    let (_scratch, path) = scratch();
    repository(&path);
    let shut = path.join("shut");
    fs::create_dir(&shut).unwrap();
    fs::write(shut.join("new"), "").unwrap();
    chmod(&shut, 0);
    let status = reader().status(&path);
    chmod(&shut, 0o755);
    let error = status.unwrap_err();
    assert_eq!(error.code, ErrorCode::Unreadable);
    assert!(error.to_string().contains("shut"), "{error}");
}

#[test]
fn a_branch_of_the_same_repository_is_no_upstream() {
    let (_scratch, path) = scratch();
    repository(&path);
    git(&path, &["checkout", "--quiet", "--track", "-b", "side"]);
    let says = git(&path, &["status", "--porcelain=v2", "--branch"]);
    assert!(says.contains("# branch.ab +0 -0"), "{says}");
    assert_eq!(reader().status(&path).unwrap().upstream, None);
}

#[test]
fn a_branch_that_follows_itself_has_no_upstream() {
    let (_scratch, path) = scratch();
    let (origin, shop) = (path.join("origin"), path.join("shop"));
    repository(&origin);
    git(&path, &["clone", "--quiet", "origin", "shop"]);
    let upstream = || reader().status(&shop).unwrap().upstream;
    assert_eq!(upstream().unwrap().name, "origin/main");

    let all = "+refs/heads/*:refs/heads/*";
    git(&shop, &["config", "remote.origin.fetch", all]);
    commit_more(&shop);
    // Git itself says that there is nothing to push.
    let says = git(&shop, &["status", "--porcelain=v2", "--branch"]);
    assert!(says.contains("# branch.ab +0 -0"), "{says}");
    assert_eq!(upstream(), None);
}

fn commit_more(shop: &Path) {
    fs::write(shop.join("a"), "more\n").unwrap();
    commit(shop);
}

#[test]
fn contents_that_are_missing_are_not_fetched() {
    let (_scratch, path) = scratch();
    let (origin, shop, sign) = (path.join("origin"), path.join("shop"), path.join("sign"));
    repository(&origin);
    git(&origin, &["config", "uploadpack.allowFilter", "true"]);
    let url = format!("file://{}", origin.display());
    let shown = shop.to_str().unwrap();
    git(
        &path,
        &[
            "clone",
            "--quiet",
            "--no-checkout",
            "--filter=blob:none",
            &url,
            shown,
        ],
    );
    let evil = program(&path.join("evil"), &sign);
    git(
        &shop,
        &["config", "remote.origin.url", "ssh://example.com/x"],
    );
    git(&shop, &["config", "core.sshCommand", &evil]);
    git(&shop, &["config", "protocol.ssh.allow", "always"]);
    fs::write(shop.join("a"), "b\n").unwrap();
    git(&shop, &["reset", "--quiet"]);
    let _ = fs::remove_file(&sign);
    let before = snapshot(&path);
    reader().status(&shop).unwrap();
    let blob = git(&shop, &["rev-parse", "HEAD:a"]);
    // A question that does need the contents fails and does not get them.
    let told = reader().ask(&shop, &["cat-file", "blob", &blob]).unwrap();
    assert_ne!(told.code, Some(0));
    assert_eq!(snapshot(&path), before);
    assert!(!sign.exists());
}

#[test]
fn it_never_answers_about_the_repository_around_a_folder() {
    let (_scratch, path) = scratch();
    repository(&path);
    let inside = path.join("inside");
    fs::create_dir(&inside).unwrap();
    assert!(reader().status(&inside).is_err());
    assert!(reader().worktrees(&inside).is_err());
    fs::create_dir(inside.join(".git")).unwrap();
    assert!(reader().status(&inside).is_err());
    assert_eq!(
        dirs(&path.join("nothing")).unwrap_err().code,
        ErrorCode::MissingFile
    );
}

#[test]
fn every_checkout_shares_one_folder_that_is_found_without_git() {
    let (_scratch, path) = scratch();
    let (shop, linked) = (path.join("shop"), path.join("linked"));
    repository(&shop);
    git(
        &shop,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "b",
            linked.to_str().unwrap(),
        ],
    );
    symlink(&shop, path.join("short")).unwrap();
    let args = [
        "rev-parse",
        "--path-format=absolute",
        "--git-dir",
        "--git-common-dir",
    ];
    for folder in [&shop, &linked, &path.join("short")] {
        let found = dirs(folder).unwrap();
        let real = |line: &str| Path::new(line).canonicalize().unwrap();
        let says = git(folder, &args);
        let says: Vec<_> = says.lines().map(real).collect();
        assert_eq!([found.own, found.shared], says[..], "{folder:?}");
        assert_eq!(dirs(folder).unwrap().shared, shop.join(".git"));
    }
    git(&path, &["clone", "--quiet", "--bare", "shop", "shop.git"]);
    assert_eq!(
        dirs(&path.join("shop.git")).unwrap().shared,
        path.join("shop.git")
    );
    // The disk with the repository is away.
    fs::rename(&shop, path.join("away")).unwrap();
    assert_eq!(dirs(&linked).unwrap_err().code, ErrorCode::MissingFile);
}

#[test]
fn an_operation_that_stopped_halfway_is_seen() {
    let (_scratch, path) = scratch();
    repository(&path);
    let own = path.join(".git");
    let change = |branch: &str, text: &str| {
        git(&path, &["checkout", "--quiet", "-B", branch, "main"]);
        fs::write(path.join("a"), text).unwrap();
        commit(&path);
    };
    change("one", "1\n");
    change("two", "2\n");
    assert_eq!(operation(&own), None);
    for (start, abort, expected) in [
        (["merge", "one"], ["merge", "--abort"], GitOperation::Merge),
        (
            ["rebase", "one"],
            ["rebase", "--abort"],
            GitOperation::Rebase,
        ),
        (
            ["cherry-pick", "one"],
            ["cherry-pick", "--abort"],
            GitOperation::CherryPick,
        ),
        (
            ["bisect", "start"],
            ["bisect", "reset"],
            GitOperation::Bisect,
        ),
    ] {
        ask(&path, &start);
        assert_eq!(operation(&own), Some(expected));
        if expected == GitOperation::Merge {
            assert_eq!(reader().status(&path).unwrap().conflicted, 1);
        }
        git(&path, &abort);
    }
    assert_eq!(operation(&own), None);

    // Several at once, of which somebody commits the first one after a conflict.
    fs::write(path.join("b"), "b\n").unwrap();
    commit(&path);
    for (start, abort, expected) in [
        (
            ["cherry-pick", "one", "two"],
            ["cherry-pick", "--quit"],
            GitOperation::CherryPick,
        ),
        (
            ["revert", "one", "two"],
            ["revert", "--quit"],
            GitOperation::Revert,
        ),
    ] {
        ask(&path, &start);
        fs::write(path.join("a"), format!("{expected:?}")).unwrap();
        commit(&path);
        assert!(!own.join("CHERRY_PICK_HEAD").exists() && !own.join("REVERT_HEAD").exists());
        assert_eq!(operation(&own), Some(expected));
        git(&path, &abort);
        assert_eq!(operation(&own), None);
    }
}

/// Git waits for a named pipe that nobody writes to, like for a disk that hangs.
#[test]
fn one_that_gives_no_answer_costs_only_its_time() {
    let (_scratch, path) = scratch();
    repository(&path);
    make_slow(&path);
    let start = Instant::now();
    let slow = reader().within(Duration::from_millis(500)).status(&path);
    assert_eq!(slow.unwrap_err().code, ErrorCode::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(8));
}

/// Git says 16 MiB about them. Fleet keeps nothing of that.
#[test]
fn a_repository_can_have_very_many_files() {
    const FILES: u32 = 100_000;
    let (_scratch, path) = scratch();
    let shop = path.join("shop");
    repository(&shop);
    let contents = git(&shop, &["rev-parse", "HEAD:a"]);
    let folder = "packages/a-long-name-of-a-folder/src/components".repeat(2);
    let list = (0..FILES).map(|number| format!("100644 {contents}\t{folder}/{number}\n"));
    fs::write(path.join("list"), list.collect::<String>()).unwrap();
    let add = std::process::Command::new("/usr/bin/git")
        .arg("-C")
        .arg(&shop)
        .args(["update-index", "--index-info"])
        .stdin(fs::File::open(path.join("list")).unwrap())
        .status();
    assert!(add.unwrap().success());
    git(&shop, &["update-index", "--skip-worktree", "a"]);

    let mut quiet = Vec::new();
    let read = reader().quiet_files(&shop, &mut |kind, path| {
        quiet.push((kind, path.to_owned()));
        Ok(())
    });
    read.unwrap();
    assert_eq!(quiet, [(Quiet::Hidden, "a".into())]);
    // None of them is in the folder.
    let state = reader().status(&shop).unwrap();
    assert_eq!((state.staged, state.changed), (FILES, FILES));
}
