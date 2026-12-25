//! Throwaway Git repositories. They read no settings of the user.

use std::fs;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output};
use std::thread;
use std::time::Duration;

use fleet::contract::{Room, decode};
use fleet::model::{
    ByProject, CheckoutId, Edit, MAX_PREFERENCES, Preferences, Problems, ProjectId, ProjectState,
    Source, Tasks,
};
use fleet::projects::Projects;
use fleet::projects::prefer::Shown;

/// Bypasses the slow `/usr/bin/git` shim on macOS by resolving the real binary once.
pub fn real_git() -> &'static str {
    static PATH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        if cfg!(target_os = "macos")
            && let Ok(out) = Command::new("/usr/bin/xcode-select").arg("-p").output()
            && out.status.success()
        {
            let path = format!(
                "{}/usr/bin/git",
                String::from_utf8_lossy(&out.stdout).trim()
            );
            if Path::new(&path).exists() {
                return path;
            }
        }
        "/usr/bin/git".to_owned()
    })
}

/// Asks Git without checking how it ends.
pub fn ask(folder: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(real_git());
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
    // Git tidies up in the background after some commands. That would change files while a
    // test checks that nobody does.
    for setting in [
        "init.defaultBranch=main",
        "maintenance.auto=false",
        "gc.auto=0",
    ] {
        command.args(["-c", setting]);
    }
    command.arg("-C").arg(folder).args(args).output().unwrap()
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

/// From now on `git status` waits here until `let_go` is called.
pub fn make_slow(repository: &Path) {
    let ignored = repository.join(".git/info/exclude");
    fs::create_dir_all(ignored.parent().unwrap()).unwrap();
    let _ = fs::remove_file(&ignored);
    let made = Command::new("mkfifo").arg(&ignored).status();
    assert!(made.unwrap().success());
}

/// Lets the Git of this Fleet go on, and waits until both have ended. If Fleet were
/// killed instead, its Git would wait for ever.
pub fn let_go(repository: &Path, fleet: &mut Child) -> ExitStatus {
    loop {
        if let Some(status) = fleet.try_wait().unwrap() {
            return status;
        }
        // Without a reader this is an error, and it does not wait for one.
        let _ = fs::OpenOptions::new()
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(repository.join(".git/info/exclude"));
        thread::sleep(Duration::from_millis(10));
    }
}

/// As large as a result can become: this one, with thousands of checkouts more in
/// its first project. Not all of them fit.
pub fn large(seen: &Projects) -> Projects {
    let source = seen.projects.as_ref().unwrap();
    let mut listing = source.data().unwrap().clone();
    let checkouts = &mut listing.projects[0].checkouts;
    for number in 0..5000 {
        let mut more = checkouts[0].clone();
        more.path = format!("/home/example/worktrees/shop/task-{number:05}");
        more.id = CheckoutId::of(&more.path);
        more.is_main = false;
        checkouts.push(more);
    }
    listing
        .fit(&mut Tasks::default(), &mut Room::default())
        .unwrap();
    assert!(listing.projects[0].checkouts_left_out > 1000);
    Projects {
        now_ms: seen.now_ms,
        tasks: seen.tasks.clone(),
        projects: Some(Source::new(
            source.read_at_ms(),
            listing,
            Problems::default(),
        )),
    }
}

/// What `fleet projects --json` printed, if nobody wants anything special.
pub fn printed(out: &Output) -> Projects {
    let shown: Shown = decode(&out.stdout).unwrap();
    assert_eq!(shown.preferences, Some(ByProject::new()), "{shown:?}");
    assert_eq!(shown.preferences_error, None);
    Projects {
        now_ms: shown.now_ms,
        projects: shown.projects,
        tasks: shown.tasks,
    }
}

/// As many preferences as there can be. One of them is for the first project of this
/// list, which has the last checkout that fits.
pub fn many_preferences(seen: &Projects) -> Preferences {
    let listing = seen.projects.as_ref().unwrap().data().unwrap();
    let first = &listing.projects[0];
    let last = first.checkouts.last().unwrap().id.clone();
    let parked = Edit::State(ProjectState::Parked);
    let mut all = Preferences::default();
    for part in 0..MAX_PREFERENCES - 2 {
        let id = ProjectId::of(&part.to_string());
        all.change(None, &[id].into(), &parked).unwrap();
    }
    let chosen = Edit::Checkout(Some(last));
    all.change(None, &[first.id.clone()].into(), &chosen)
        .unwrap();
    all
}
