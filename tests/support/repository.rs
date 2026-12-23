//! Throwaway Git repositories. They read no settings of the user.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

/// Asks Git without checking how it ends.
pub fn ask(folder: &Path, args: &[&str]) -> Output {
    let mut command = Command::new("/usr/bin/git");
    for (name, value) in [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "alice"),
        ("GIT_AUTHOR_EMAIL", "alice@example.com"),
        ("GIT_AUTHOR_DATE", "1700000000 +0000"),
        ("GIT_COMMITTER_NAME", "alice"),
        ("GIT_COMMITTER_EMAIL", "alice@example.com"),
        ("GIT_COMMITTER_DATE", "1700000000 +0000"),
    ] {
        command.env(name, value);
    }
    let command = command.args(["-c", "init.defaultBranch=main", "-C"]);
    command.arg(folder).args(args).output().unwrap()
}

/// What Git answered, without the last line ending.
pub fn git(folder: &Path, args: &[&str]) -> String {
    let out = ask(folder, args);
    assert!(out.status.success(), "{args:?} {out:?}");
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

/// A repository with one commit that has the file `a`.
pub fn repository(folder: &Path) {
    fs::create_dir_all(folder).unwrap();
    git(folder, &["init", "--quiet"]);
    fs::write(folder.join("a"), "a\n").unwrap();
    commit(folder);
}

/// Everything that there is, in one commit.
pub fn commit(folder: &Path) {
    git(folder, &["add", "--all"]);
    git(folder, &["commit", "--quiet", "--message", "x"]);
}
