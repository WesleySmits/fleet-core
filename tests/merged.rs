//! Whether the work of a checkout is in the default branch of the remote, with real
//! repositories.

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
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use fleet::error::ErrorCode;
use fleet::git::{self, Git};
use fleet::merged::{Head, Work};
use fleet::model::{Merge, MergeState};
use fleet::store::Store;
use repository::{ask, commit, git, repository};
use world::*;

/// A repository `origin`, a clone of it, and a linked checkout `side` of the clone.
struct Three {
    world: World,
    origin: PathBuf,
    shop: PathBuf,
    side: PathBuf,
}

/// Changes in lines that are close to each other do not go together.
const LINES: usize = 40;

fn three(default: &str) -> Three {
    let world = World::new();
    let path = |name| world.path(name);
    let (origin, shop, side) = (path("origin"), path("shop"), path("side"));
    repository(&origin);
    let lines: String = (0..LINES).map(|n| format!("{n}\n")).collect();
    fs::write(origin.join("lines"), lines).unwrap();
    commit(&origin);
    git(&origin, &["branch", "--move", default]);
    git(&world.path(""), &["clone", "--quiet", "origin", "shop"]);
    let add = ["worktree", "add", "--quiet", "-b", "side"];
    git(&shop, &[&add[..], &[side.to_str().unwrap()]].concat());
    Three {
        world,
        origin,
        shop,
        side,
    }
}

impl Three {
    /// Commits a change of one line of the file `lines`.
    fn change(&self, folder: &Path, line: usize, text: &str) {
        let file = folder.join("lines");
        let old = fs::read_to_string(&file).unwrap();
        let mut lines: Vec<_> = old.lines().collect();
        lines[line] = text;
        fs::write(&file, lines.join("\n") + "\n").unwrap();
        commit(folder);
    }

    /// Brings the branch `side` to `origin`, does this there, and fetches the result.
    fn there(&self, commands: &[&[&str]]) {
        git(
            &self.shop,
            &["push", "--quiet", "--force", "origin", "side"],
        );
        for args in commands {
            git(&self.origin, args);
        }
        git(&self.shop, &["fetch", "--quiet"]);
    }

    fn with<T>(&self, folder: &Path, read: impl FnOnce(&Work<'_>) -> T) -> T {
        let store = Store::open(&self.world.root()).unwrap();
        let commit = git(folder, &["rev-parse", "HEAD"]);
        let branch = git(folder, &["branch", "--show-current"]);
        let found = read(&Work {
            git: &Git::find(Arc::new(AtomicBool::new(false))).unwrap(),
            folder,
            head: Head {
                commit: &commit,
                branch: Some(&*branch).filter(|branch| !branch.is_empty()),
            },
            store: &store,
        });
        let left = fs::read_dir(self.world.root()).unwrap();
        let left = left.map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let left: Vec<_> = left.filter(|name| !name.starts_with(".lock-")).collect();
        assert!(left.is_empty(), "{left:?}");
        found
    }

    /// Looks at `side` and checks that nothing in the project is another one after.
    fn merge(&self) -> Merge {
        let all = || [&self.shop, &self.side, &self.origin].map(|folder| snapshot(folder));
        let before = all();
        let found = self.with(&self.side, |work| work.merge());
        for (now, before) in all().iter().flatten().zip(before.iter().flatten()) {
            assert!(now == before, "{now:.200} {before:.200}");
        }
        found
    }

    fn state(&self) -> MergeState {
        let found = self.merge();
        assert_eq!(found.problem, None);
        found.state
    }

    fn only_here(&self) -> u32 {
        self.with(&self.side, |work| work.only_here()).unwrap()
    }
}

#[test]
fn a_new_branch_is_merged_but_unused_and_a_finished_one_is_not() {
    let three = three("main");
    let found = three.merge();
    assert_eq!(found.state, MergeState::Ancestor);
    assert_eq!(found.into.as_deref(), Some("refs/remotes/origin/main"));
    assert_eq!((found.own_commits, found.is_unused), (Some(0), Some(true)));

    three.change(&three.side, 0, "ours");
    let found = three.merge();
    assert_eq!(found.state, MergeState::NotMerged);
    assert_eq!((found.own_commits, found.is_unused), (Some(1), Some(false)));
    three.there(&[&["merge", "--quiet", "--no-ff", "--message", "x", "side"]]);
    let found = three.merge();
    assert_eq!(found.state, MergeState::Ancestor);
    assert_eq!((found.own_commits, found.is_unused), (Some(0), Some(false)));

    // Without a log nobody can tell.
    let dirs = git::dirs(&three.side).unwrap();
    fs::remove_file(dirs.own.join("logs/HEAD")).unwrap();
    fs::remove_file(dirs.shared.join("logs/refs/heads/side")).unwrap();
    let found = three.merge();
    assert_eq!((found.state, found.is_unused), (MergeState::Ancestor, None));
}

#[test]
fn a_rebase_and_a_squash_are_found_with_any_name_of_the_default_branch() {
    for default in ["main", "trunk/next"] {
        let three = three(default);
        three.change(&three.side, 0, "one");
        three.change(&three.side, 10, "two");
        three.change(&three.origin, 35, "theirs");
        // As other commits, each with the same changes.
        three.there(&[&["cherry-pick", "HEAD..side"]]);
        let found = three.merge();
        assert_eq!(found.state, MergeState::SameResult, "{default}");
        assert_eq!(found.own_commits, Some(2));
        let into = format!("refs/remotes/origin/{default}");
        assert_eq!(found.into, Some(into));

        three.change(&three.side, 20, "three");
        assert_eq!(three.state(), MergeState::NotMerged, "{default}");
        three.change(&three.side, 30, "four");
        three.there(&[
            &["merge", "--quiet", "--squash", "side"],
            &["commit", "--quiet", "--message", "all of it"],
        ]);
        assert_eq!(three.state(), MergeState::SameResult, "{default}");
        // Somebody changes the same lines later. That is the safe side.
        three.change(&three.origin, 30, "better");
        three.there(&[]);
        assert_eq!(three.state(), MergeState::NotMerged, "{default}");
    }
}

#[test]
fn a_squash_that_was_undone_is_not_merged() {
    let three = three("main");
    three.change(&three.side, 0, "one");
    three.change(&three.side, 10, "two");
    three.there(&[
        &["merge", "--quiet", "--squash", "side"],
        &["commit", "--quiet", "--message", "all of it"],
    ]);
    assert_eq!(three.state(), MergeState::SameResult);
    three.there(&[&["revert", "--no-edit", "HEAD"]]);
    assert_eq!(three.state(), MergeState::NotMerged);
}

#[test]
fn work_that_was_undone_and_made_again_is_not_merged() {
    let three = three("main");
    three.change(&three.side, 0, "one");
    git(&three.side, &["revert", "--no-edit", "HEAD"]);
    three.change(&three.origin, 35, "theirs");
    three.there(&[&["cherry-pick", "HEAD..side"]]);
    three.change(&three.side, 0, "one");
    // For Git each of the three commits has one with the same changes.
    let says = git(&three.side, &["cherry", "origin/main", "side"]);
    assert_eq!(says.matches("- ").count(), 3, "{says}");
    assert_eq!(three.state(), MergeState::NotMerged);
}

#[test]
fn a_change_of_only_spaces_is_a_change() {
    let three = three("main");
    three.change(&three.side, 0, "    return total");
    three.change(&three.origin, 35, "theirs");
    three.there(&[&["cherry-pick", "side"]]);
    assert_eq!(three.state(), MergeState::SameResult);
    git(&three.side, &["reset", "--quiet", "--hard", "HEAD~1"]);
    three.change(&three.side, 0, "        return total");
    let says = git(&three.side, &["cherry", "origin/main", "side"]);
    assert!(says.starts_with("- "), "{says}");
    assert_eq!(three.state(), MergeState::NotMerged);
}

/// A commit after `parent` with 50 folders of 1,000 files with this text and a long
/// name. Nobody has to write the files for that.
fn with_many_files(folder: &Path, parent: &str, text: &str) -> String {
    let own = folder.join(".git/text");
    fs::write(&own, text).unwrap();
    let text = git(folder, &["hash-object", "-w", ".git/text"]);
    let list = folder.join(".git/list");
    let tree = |lines: String| {
        fs::write(&list, lines).unwrap();
        let made = std::process::Command::new("/usr/bin/git")
            .arg("-C")
            .args([folder, Path::new("mktree")])
            .stdin(fs::File::open(&list).unwrap())
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        String::from_utf8(made.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    };
    let long = "x".repeat(100);
    let files = (0..1000).map(|n| format!("100644 blob {text}\t{long}{n}\n"));
    let files = tree(files.collect());
    let folders = (0..50).map(|n| format!("040000 tree {files}\tmany{n:02}\n"));
    let before = git(folder, &["ls-tree", parent]) + "\n";
    let before = before.lines().filter(|line| !line.contains("\tmany"));
    let before: String = before.map(|line| format!("{line}\n")).collect();
    let all = tree(before + &folders.collect::<String>());
    git(folder, &["commit-tree", &all, "-p", parent, "-m", "many"])
}

#[test]
fn what_others_changed_does_not_have_to_fit() {
    let three = three("main");
    let first = with_many_files(&three.origin, "main", "one\n");
    git(&three.origin, &["reset", "--quiet", "--soft", &first]);
    git(&three.shop, &["fetch", "--quiet"]);
    git(&three.side, &["sparse-checkout", "set", "nothing"]);
    git(&three.side, &["reset", "--quiet", "--hard", "origin/main"]);
    // A name that would mean all of them.
    fs::write(three.side.join("*"), "star\n").unwrap();
    git(&three.side, &["add", "--sparse", "*"]);
    git(&three.side, &["commit", "--quiet", "--message", "star"]);
    git(&three.shop, &["push", "--quiet", "origin", "side"]);

    let next = with_many_files(&three.origin, "side", "two\n");
    git(&three.origin, &["update-ref", "refs/heads/main", &next]);
    // As one commit of others, so that the work is not in the history.
    let tree = format!("{next}^{{tree}}");
    let alone = git(
        &three.origin,
        &["commit-tree", &tree, "-p", &first, "-m", "squash"],
    );
    git(&three.origin, &["update-ref", "refs/heads/main", &alone]);
    git(&three.shop, &["fetch", "--quiet"]);
    assert_eq!(three.state(), MergeState::SameResult);

    // The other way around the work itself has them all, and that is too much.
    let own = with_many_files(&three.shop, "side", "three\n");
    git(&three.side, &["reset", "--quiet", "--soft", &own]);
    let found = three.merge();
    assert_eq!(found.state, MergeState::Unknown);
    assert_eq!(found.problem.unwrap().code, ErrorCode::MessageTooLarge);
}

#[test]
fn a_submodule_that_may_differ_in_silence_is_still_a_change() {
    let three = three("main");
    let link = |folder: &Path, commit: &str| {
        let entry = format!("160000,{commit},inner");
        git(folder, &["update-index", "--add", "--cacheinfo", &entry]);
        git(folder, &["commit", "--quiet", "--message", "inner"]);
    };
    link(&three.origin, &"1".repeat(40));
    git(&three.origin, &["checkout", "--quiet", "--detach"]);
    three.there(&[]);
    git(&three.side, &["reset", "--quiet", "--hard", "origin/main"]);
    // It can say so in two places.
    git(&three.shop, &["config", "diff.ignoreSubmodules", "all"]);
    let settings = "[submodule \"inner\"]\n\tpath = inner\n\turl = ../x\n\tignore = all\n";
    fs::write(three.side.join(".gitmodules"), settings).unwrap();
    git(&three.side, &["add", ".gitmodules"]);
    git(&three.side, &["commit", "--quiet", "--message", "quiet"]);
    git(&three.shop, &["push", "--quiet", "origin", "side:main"]);
    link(&three.side, &"2".repeat(40));
    git(&three.shop, &["fetch", "--quiet"]);
    assert_eq!(three.state(), MergeState::NotMerged);
}

#[test]
fn each_kind_of_change_has_to_be_there() {
    type Change = fn(&Path);
    let kinds: [(&str, Change); 6] = [
        ("new", |side| fs::write(side.join("new"), "x\n").unwrap()),
        ("deleted", |side| fs::remove_file(side.join("a")).unwrap()),
        ("other name", |side| {
            fs::rename(side.join("a"), side.join("b")).unwrap();
        }),
        ("program", |side| chmod(&side.join("a"), 0o755)),
        ("link", |side| {
            fs::remove_file(side.join("a")).unwrap();
            symlink("lines", side.join("a")).unwrap();
        }),
        ("no text", |side| {
            fs::write(side.join("a"), b"\0\xff").unwrap()
        }),
    ];
    for (kind, change) in kinds {
        let three = three("main");
        // Two commits, or it would be the same change.
        change(&three.side);
        commit(&three.side);
        three.change(&three.side, 0, "one");
        three.change(&three.origin, 35, "theirs");
        three.there(&[
            &["merge", "--quiet", "--squash", "side"],
            &["commit", "--quiet", "--message", "all of it"],
        ]);
        assert_eq!(three.state(), MergeState::SameResult, "{kind}");
        // All but this one change.
        let changed = git(&three.side, &["diff", "--name-only", "HEAD~2", "HEAD~1"]);
        for name in changed.lines() {
            let before = ["checkout", "--quiet", "HEAD~1", "--", name];
            if !ask(&three.origin, &before).status.success() {
                git(&three.origin, &["rm", "--quiet", name]);
            }
        }
        commit(&three.origin);
        three.there(&[]);
        assert_eq!(three.state(), MergeState::NotMerged, "{kind}");
    }
}

#[test]
fn what_git_cannot_compare_is_unknown() {
    let three = three("main");
    let write = |folder: &Path, text: &str| {
        (0..=100).for_each(|n| fs::write(folder.join(format!("f{n}")), text).unwrap());
        commit(folder);
    };
    write(&three.side, "ours\n");
    write(&three.origin, "theirs\n");
    three.there(&[]);
    let found = three.merge();
    assert_eq!(
        (found.state, found.own_commits),
        (MergeState::Unknown, Some(1))
    );
    assert_eq!(found.problem.unwrap().code, ErrorCode::MessageTooLarge);

    let three = self::three("main");
    three.change(&three.side, 0, "ours");
    three.change(&three.origin, 35, "theirs");
    three.there(&[]);
    let text = git(&three.side, &["rev-parse", "HEAD:lines"]);
    let object = format!("objects/{}/{}", &text[..2], &text[2..]);
    fs::remove_file(three.shop.join(".git").join(object)).unwrap();
    let found = three.merge();
    assert_eq!(found.state, MergeState::Unknown);
    assert_eq!(found.problem.unwrap().code, ErrorCode::Internal);
}

#[test]
fn a_merge_with_changes_of_its_own_is_not_merged() {
    let three = three("main");
    three.change(&three.side, 0, "one");
    three.change(&three.origin, 35, "theirs");
    three.there(&[&["cherry-pick", "side"]]);
    assert_eq!(three.state(), MergeState::SameResult);
    // All other commits are there, but not what the merge itself added.
    git(
        &three.side,
        &["merge", "--quiet", "--no-commit", "origin/main"],
    );
    fs::write(three.side.join("extra"), "only here\n").unwrap();
    commit(&three.side);
    assert_eq!(three.state(), MergeState::NotMerged);
}

#[test]
fn without_a_known_default_branch_nothing_is_guessed() {
    let three = three("main");
    let missing = |three: &Three| {
        let found = three.merge();
        assert_eq!((found.state, found.into), (MergeState::Unknown, None));
        assert_eq!(found.problem.unwrap().code, ErrorCode::MissingFile);
    };
    git(&three.shop, &["remote", "set-head", "origin", "--delete"]);
    missing(&three);
    // It names a branch that was never fetched, or that is no branch of the remote.
    let head = "refs/remotes/origin/HEAD";
    let point = |to| git(&three.shop, &["symbolic-ref", head, to]);
    point("refs/remotes/origin/other");
    missing(&three);
    // Work is not merged because a branch of this computer has it.
    point("refs/heads/side");
    missing(&three);
    point("refs/remotes/other/main");
    git(&three.shop, &["update-ref", head, "side"]);
    missing(&three);
    git(&three.shop, &["symbolic-ref", "--delete", head]);
    git(&three.shop, &["update-ref", head, "refs/heads/main"]);
    missing(&three);
}

#[test]
fn another_history_that_somebody_put_in_its_place_does_not_count() {
    let three = three("main");
    three.change(&three.side, 0, "one");
    let own = git(&three.side, &["rev-parse", "HEAD"]);
    git(&three.shop, &["replace", "--graft", "origin/main", &own]);
    let ancestor = ["merge-base", "--is-ancestor", &own, "origin/main"];
    git(&three.shop, &ancestor);
    assert_eq!(three.state(), MergeState::NotMerged);
}

/// Each side merged an earlier commit of the other one. From one of the two places
/// where they part, what was undone here looks as if it was always so.
#[test]
fn two_sides_that_were_merged_into_each_other_are_not_known() {
    let three = three("main");
    three.change(&three.side, 0, "ours");
    let ours = git(&three.side, &["rev-parse", "HEAD"]);
    three.there(&[]);
    three.change(&three.origin, 9, "theirs");
    let theirs = git(&three.origin, &["rev-parse", "HEAD"]);
    let merge = ["merge", "--quiet", "--message", "x"];
    git(&three.origin, &[&merge[..], &[&ours]].concat());
    git(&three.shop, &["fetch", "--quiet"]);
    git(&three.side, &[&merge[..], &[&theirs]].concat());
    let start = git(&three.shop, &["merge-base", "--all", "origin/main", "side"]);
    assert_eq!(start.lines().count(), 2);
    three.change(&three.side, 9, "10");
    let found = three.merge();
    assert_eq!(found.state, MergeState::Unknown);
    let problem = found.problem.unwrap().to_string();
    assert!(problem.contains("merged into each other"), "{problem}");
}

#[test]
fn a_repository_cannot_start_a_program_or_say_that_a_merge_changes_nothing() {
    let three = three("main");
    let ran = three.world.path("ran");
    // This is how people keep their own version of a file: nothing to merge.
    let program = format!("touch '{}'; true", ran.display());
    for name in ["ours", "a=b"] {
        git(
            &three.shop,
            &["config", &format!("merge.{name}.driver"), &program],
        );
    }
    git(&three.shop, &["config", "merge.default", "a=b"]);
    git(&three.shop, &["config", "diff.external", &program]);
    git(&three.shop, &["config", "diff.x.textconv", &program]);
    fs::write(
        three.side.join(".gitattributes"),
        "lines merge=ours diff=x\n",
    )
    .unwrap();
    three.change(&three.side, 0, "one");
    three.change(&three.origin, 35, "theirs");
    three.there(&[]);
    assert!(!ran.exists());
    assert_eq!(three.state(), MergeState::NotMerged);
    assert!(!ran.exists());
}

#[test]
fn commits_that_only_this_checkout_knows_are_counted() {
    let three = three("main");
    three.change(&three.side, 0, "one");
    assert_eq!(three.only_here(), 0);
    // The log of the branch has the old one too.
    git(
        &three.side,
        &["commit", "--quiet", "--amend", "--message", "y"],
    );
    assert_eq!(three.only_here(), 0);
    git(&three.side, &["checkout", "--quiet", "--detach"]);
    assert_eq!(three.only_here(), 1);
    three.change(&three.side, 10, "two");
    three.change(&three.side, 20, "three");
    assert_eq!(three.only_here(), 3);
    // Only its log still has them.
    git(&three.side, &["checkout", "--quiet", "side"]);
    assert_eq!(three.only_here(), 2);
    git(&three.side, &["branch", "kept", "side@{0}"]);
    let last = git(&three.side, &["rev-parse", "HEAD@{1}"]);
    git(&three.shop, &["branch", "--quiet", "all", &last]);
    assert_eq!(three.only_here(), 0);
    git(&three.shop, &["branch", "--quiet", "-D", "all"]);
    git(&three.side, &["reflog", "expire", "--expire=now", "HEAD"]);
    assert_eq!(three.only_here(), 0);
    // A name that only counts in this checkout.
    git(&three.side, &["update-ref", "refs/worktree/mine", &last]);
    assert_eq!(three.only_here(), 2);
}

#[test]
fn without_a_log_git_still_says_where_a_checkout_was_before() {
    let three = three("main");
    git(&three.shop, &["config", "core.logAllRefUpdates", "false"]);
    let logs = three.shop.join(".git/logs");
    let own = three.shop.join(".git/worktrees/side");
    for logs in [logs, own.join("logs")] {
        fs::remove_dir_all(logs).unwrap();
    }
    assert_eq!(three.only_here(), 0);
    three.change(&three.side, 0, "one");
    assert_eq!(three.only_here(), 0);
    git(&three.side, &["reset", "--quiet", "--hard", "HEAD~1"]);
    assert_eq!(three.only_here(), 1);
    let last = git(&three.side, &["rev-parse", "ORIG_HEAD"]);
    fs::rename(own.join("ORIG_HEAD"), own.join("REBASE_HEAD")).unwrap();
    assert_eq!(three.only_here(), 1);
    git(&three.shop, &["branch", "--quiet", "kept", &last]);
    assert_eq!(three.only_here(), 0);
}

#[test]
fn a_branch_that_was_rebased_has_nothing_that_only_its_checkout_knows() {
    let three = three("main");
    three.change(&three.side, 0, "one");
    three.change(&three.origin, 35, "theirs");
    git(&three.shop, &["fetch", "--quiet"]);
    git(&three.side, &["rebase", "--quiet", "origin/main"]);
    let before = git(&three.side, &["rev-parse", "ORIG_HEAD"]);
    assert_ne!(before, git(&three.side, &["rev-parse", "HEAD"]));
    // The log of the branch has the old commit.
    assert_eq!(three.only_here(), 0);
}

#[test]
fn a_scratch_folder_is_empty_and_belongs_to_one() {
    let world = World::new();
    let store = Store::open(&world.root()).unwrap();
    let (one, two) = (store.scratch().unwrap(), store.scratch().unwrap());
    assert_ne!(one.path(), two.path());
    let left = one.path().join("deep/er");
    fs::create_dir_all(&left).unwrap();
    let path = one.path().to_owned();
    drop(one);
    assert!(!path.exists() && two.path().exists());
    // As if the process was killed.
    fs::create_dir_all(&left).unwrap();
    let again = store.scratch().unwrap();
    assert_eq!(again.path(), path);
    assert_eq!(fs::read_dir(&path).unwrap().count(), 0);

    // Also one that nobody would get now, but not one that is in use, or that has only
    // almost such a name.
    let (left, other) = (
        world.root().join("scratch-9"),
        world.root().join("scratch-x"),
    );
    fs::create_dir_all(left.join("deep")).unwrap();
    fs::create_dir(&other).unwrap();
    drop(store.scratch().unwrap());
    assert!(!left.exists() && other.exists());
    assert!(again.path().exists() && two.path().exists());
}
