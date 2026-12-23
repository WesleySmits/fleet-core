//! Reading a repository starts none of its programs, changes nothing and knows
//! the same as Git does.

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
use fleet::git::{Git, dirs, operation};
use fleet::model::Operation;
use repository::{ask, commit, git, repository};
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
    // The same size at another time, so that Git has to read the contents.
    let touch = || {
        for name in ["a", "b"] {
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
    assert_eq!(reader().worktrees(&shop).unwrap().0.len(), 1);
    assert_eq!(snapshot(&path), before);
    assert!(!sign.exists());

    // And they do run for everybody else.
    ask(&shop, &["status"]);
    assert!(sign.exists());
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
        (["merge", "one"], ["merge", "--abort"], Operation::Merge),
        (["rebase", "one"], ["rebase", "--abort"], Operation::Rebase),
        (
            ["cherry-pick", "one"],
            ["cherry-pick", "--abort"],
            Operation::CherryPick,
        ),
        (["bisect", "start"], ["bisect", "reset"], Operation::Bisect),
    ] {
        ask(&path, &start);
        assert_eq!(operation(&own), Some(expected));
        if expected == Operation::Merge {
            assert_eq!(reader().status(&path).unwrap().conflicted, 1);
        }
        git(&path, &abort);
    }
    assert_eq!(operation(&own), None);
}

/// Git waits for a named pipe that nobody writes to, like for a disk that hangs.
#[test]
fn one_that_gives_no_answer_costs_only_its_time() {
    let (_scratch, path) = scratch();
    repository(&path);
    let ignored = path.join(".git/info/exclude");
    let _ = fs::remove_file(&ignored);
    fs::create_dir_all(ignored.parent().unwrap()).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&ignored).status();
    assert!(made.unwrap().success());
    let start = Instant::now();
    let slow = reader().within(Duration::from_millis(500)).status(&path);
    assert_eq!(slow.unwrap_err().code, ErrorCode::TimedOut);
    assert!(start.elapsed() < Duration::from_secs(8));
}
