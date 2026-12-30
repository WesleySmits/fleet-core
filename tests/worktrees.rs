//! `fleet worktrees`: each reason to keep one, with real repositories. In each case the
//! worktree could go before, and only one thing changes.

#[allow(dead_code)]
#[path = "support/app.rs"]
mod app;
#[path = "support/did.rs"]
mod did;
#[cfg(target_os = "macos")]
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

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime};

use app::App;
use did::did;
use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::look::{Here, Seen};
use fleet::measure::clock;
use fleet::model::worktree::{Paths, Place, Reason, Verdict, Worktree};
use fleet::model::{CheckoutId, MergeState, Millis, SinceState, SourceState, StepState};
use fleet::worker::Reply;
use fleet::worktrees::{List, Refresh, Worktrees, answer, examine};
use repository::{commit, git, let_go, make_slow, repository};
use route::{Two, perform};
use world::*;

const RESULT: &str = "worktrees/this-computer.json";

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

/// Everything in a test happened just now. So look at it as somebody will in three
/// days, when it is quiet for long enough.
fn later() -> Millis {
    clock() + 3 * 24 * 60 * 60 * 1000
}

/// A repository `origin` and a clone of it in the folder with projects.
struct Shop {
    world: World,
    origin: PathBuf,
    main: PathBuf,
}

fn shop() -> Shop {
    let world = World::new();
    fs::remove_file(world.path("fleet.toml")).unwrap();
    let (origin, main) = (world.path("origin"), world.path("private/Projects/shop"));
    repository(&origin);
    fs::write(origin.join(".gitignore"), ".env*\nnode_modules\ndist\n").unwrap();
    fs::write(origin.join("package.json"), "{}").unwrap();
    commit(&origin);
    fs::create_dir_all(main.parent().unwrap()).unwrap();
    let (from, to) = (origin.to_str().unwrap(), main.to_str().unwrap());
    git(&world.path(""), &["clone", "--quiet", from, to]);
    Shop {
        world,
        origin,
        main,
    }
}

impl Shop {
    /// A new worktree with a branch of the same name.
    fn add(&self, name: &str) -> PathBuf {
        let path = self.world.path(name);
        let add = ["worktree", "add", "--quiet", "-b", name];
        git(&self.main, &[&add[..], &[path.to_str().unwrap()]].concat());
        path
    }

    fn with<T>(&self, clock: fn() -> Millis, read: impl FnOnce(&Here<'_>) -> T) -> T {
        self.world.here(clock, read)
    }

    fn try_examine(&self, path: &Path) -> Result<Worktree, Error> {
        self.with(later, |here| examine(here, path, &mut |_| Ok(())))
    }

    fn examine(&self, path: &Path) -> Worktree {
        self.try_examine(path).unwrap()
    }

    fn refresh(&self) -> Worktrees {
        self.with(later, |here| {
            answer(here, Some(Refresh::default()), &mut |_| Ok(()))
        })
        .unwrap()
    }

    fn reasons(&self, path: &Path) -> Vec<Reason> {
        reasons(&self.examine(path))
    }

    /// Checks that it could go before the change, and not after it because of this.
    fn only(&self, path: &Path, change: impl FnOnce(&Path), reason: Reason) -> Worktree {
        assert_eq!(self.reasons(path), [], "before {reason:?}");
        change(path);
        let found = self.examine(path);
        assert_eq!(reasons(&found), [reason], "{found:?}");
        found
    }
}

fn reasons(found: &Worktree) -> Vec<Reason> {
    match &found.verdict {
        Verdict::Removable => Vec::new(),
        Verdict::Protected { reasons } => reasons.clone(),
    }
}

fn list(seen: &Worktrees) -> &List {
    seen.worktrees.as_ref().unwrap().data().unwrap()
}

/// The folder that the repository keeps for this worktree.
fn own(path: &Path) -> PathBuf {
    git(path, &["rev-parse", "--absolute-git-dir"]).into()
}

#[test]
fn each_reason_that_git_knows_keeps_a_worktree() {
    type Case = (&'static str, fn(&Path), Reason);
    let cases: [Case; 21] = [
        (
            "locked",
            |at| drop(git(at, &["worktree", "lock", "."])),
            Reason::Locked,
        ),
        (
            "changed",
            |at| fs::write(at.join("a"), "b\n").unwrap(),
            Reason::Uncommitted,
        ),
        ("silent", change_in_silence, Reason::Uncommitted),
        (
            "mode",
            |at| chmod(&at.join("a"), 0o755),
            Reason::Uncommitted,
        ),
        (
            "gone",
            |at| fs::remove_file(at.join("a")).unwrap(),
            Reason::Uncommitted,
        ),
        // For Git the file is only gone, and it does not say that something is new.
        (
            "replaced",
            |at| {
                fs::remove_file(at.join("a")).unwrap();
                fs::create_dir(at.join("a")).unwrap();
                fs::write(at.join("a/new"), "new\n").unwrap();
            },
            Reason::Uncommitted,
        ),
        (
            "staged",
            |at| {
                fs::write(at.join("a"), "b\n").unwrap();
                git(at, &["add", "a"]);
            },
            Reason::Staged,
        ),
        (
            "untracked",
            |at| fs::write(at.join("new"), "").unwrap(),
            Reason::Untracked,
        ),
        ("conflicted", conflict, Reason::Conflicted),
        (
            "bisect",
            |at| drop(git(at, &["bisect", "start"])),
            Reason::OperationInProgress,
        ),
        (
            "local",
            |at| fs::write(at.join(".env.test"), "TOKEN=secret").unwrap(),
            Reason::LocalFiles,
        ),
        (
            "secret",
            |at| {
                fs::create_dir_all(at.join("dist/server")).unwrap();
                fs::write(at.join("dist/server/.env.test"), "TOKEN=secret").unwrap();
            },
            Reason::LocalFiles,
        ),
        (
            "key",
            |at| {
                fs::create_dir(at.join("dist")).unwrap();
                fs::write(at.join("dist/server.KEY"), "secret").unwrap();
            },
            Reason::LocalFiles,
        ),
        (
            "skipped",
            |at| hide(at, "--skip-worktree"),
            Reason::HiddenChanges,
        ),
        (
            "assumed",
            |at| hide(at, "--assume-unchanged"),
            Reason::HiddenChanges,
        ),
        (
            "left",
            |at| {
                // A commit that was made and left again. Only the log still has it.
                git(at, &["checkout", "--quiet", "--detach"]);
                // Not what "work" has: in the same second that would be the same commit.
                fs::write(at.join("a"), "left\n").unwrap();
                commit(at);
                git(at, &["checkout", "--quiet", "left"]);
            },
            Reason::OnlyHere,
        ),
        (
            "work",
            |at| {
                fs::write(at.join("a"), "b\n").unwrap();
                commit(at);
            },
            Reason::NotMerged,
        ),
        (
            "modules",
            |at| fs::create_dir_all(own(at).join("modules/part")).unwrap(),
            Reason::Submodules,
        ),
        (
            "nested",
            |at| repository(&at.join("node_modules/part")),
            Reason::NestedRepository,
        ),
        (
            "bare",
            |at| {
                let part = at.join("node_modules/part");
                fs::create_dir_all(&part).unwrap();
                git(&part, &["init", "--quiet", "--bare"]);
            },
            Reason::NestedRepository,
        ),
        (
            "unread",
            |at| {
                fs::create_dir_all(at.join("node_modules/part")).unwrap();
                chmod(&at.join("node_modules/part"), 0);
            },
            Reason::Incomplete,
        ),
    ];
    let shop = shop();
    // With these Git itself does not see some of the changes.
    let blind = [
        ("trustctime", "false"),
        ("checkStat", "minimal"),
        ("fileMode", "false"),
    ];
    for (name, value) in blind {
        git(&shop.main, &["config", &format!("core.{name}"), value]);
    }
    // Git makes one at a time. Looking at each of them takes longest.
    let cases = cases.map(|case| (shop.add(case.0), case));
    let shop = &shop;
    std::thread::scope(|scope| {
        for some in cases.chunks(4) {
            scope.spawn(move || {
                for (path, (name, change, reason)) in some {
                    check(name, &shop.only(path, change, *reason));
                }
            });
        }
    });
    chmod(&shop.world.path("unread/node_modules/part"), 0o755);
}

/// The worktree also says where to look.
fn check(name: &str, found: &Worktree) {
    let at = |paths: &Option<Paths>| paths.clone().unwrap().first;
    match name {
        "local" => {
            assert_eq!(at(&found.facts.local_files), [".env.test"]);
            assert!(!format!("{found:?}").contains("secret"));
        }
        "secret" => assert_eq!(at(&found.facts.local_files), ["dist/server/.env.test"]),
        "key" => assert_eq!(at(&found.facts.local_files), ["dist/server.KEY"]),
        "skipped" | "assumed" => assert_eq!(at(&found.facts.hidden_files), ["a"]),
        "nested" | "bare" => assert_eq!(at(&found.facts.repositories), ["node_modules/part"]),
        "unread" => assert!(!found.problems.is_empty() && found.size.unwrap().is_at_least),
        _ => {}
    }
}

/// Other contents of the same length, with the time from before. Git reads a file that is
/// as new as its index anyway, so this one is old.
fn change_in_silence(at: &Path) {
    let file = at.join("a");
    let old = SystemTime::now() - Duration::from_secs(3600);
    let set_old = || {
        let file = fs::File::options().write(true).open(&file).unwrap();
        file.set_modified(old).unwrap();
    };
    set_old();
    git(at, &["update-index", "--refresh"]);
    // Git compares whole seconds.
    std::thread::sleep(Duration::from_millis(1100));
    let length = fs::read(&file).unwrap().len();
    fs::write(&file, vec![b'x'; length]).unwrap();
    set_old();
    assert_eq!(git(at, &["status", "--porcelain"]), "");
}

/// Git does not say any more that this file changed.
fn hide(at: &Path, how: &str) {
    git(at, &["update-index", how, "a"]);
    fs::write(at.join("a"), "hidden\n").unwrap();
}

/// A file with two versions in the index, and no merge that goes on.
fn conflict(at: &Path) {
    let blob = git(at, &["rev-parse", "HEAD:a"]);
    git(at, &["update-index", "--force-remove", "a"]);
    let mut git = Command::new("/usr/bin/git");
    git.arg("-C").arg(at).args(["update-index", "--index-info"]);
    let mut git = git.stdin(Stdio::piped()).spawn().unwrap();
    let lines = [1, 2, 3].map(|stage| format!("100644 {blob} {stage}\ta\n"));
    let mut input = git.stdin.take().unwrap();
    input.write_all(lines.concat().as_bytes()).unwrap();
    drop(input);
    assert!(git.wait().unwrap().success());
}

#[test]
fn what_can_be_made_again_does_not_keep_a_worktree() {
    let shop = shop();
    let side = shop.add("side");
    for folder in ["node_modules/x", "dist"] {
        fs::create_dir_all(side.join(folder)).unwrap();
        fs::write(side.join(folder).join("made"), vec![1; 50_000]).unwrap();
    }
    // What a link leads to stays.
    fs::write(shop.world.path("secret"), "").unwrap();
    symlink(shop.world.path("secret"), side.join(".env")).unwrap();
    let found = shop.examine(&side);
    assert_eq!(reasons(&found), []);
    assert!(found.size.unwrap().disk_bytes > 100_000);
    assert_eq!(found.facts.place, Place::Linked);
    assert_eq!(found.facts.merge.is_unused, Some(true));

    // A package has these from the internet, and one that Git knows is in a commit.
    fs::write(side.join("node_modules/x/test.pem"), "").unwrap();
    fs::create_dir_all(side.join("dist/python/certifi")).unwrap();
    fs::write(side.join("dist/python/certifi/cacert.pem"), "").unwrap();
    assert_eq!(shop.reasons(&side), []);

    // The same names say nothing if nothing is there to make them from.
    fs::create_dir(side.join("docs")).unwrap();
    fs::create_dir(side.join("docs/dist")).unwrap();
    fs::write(side.join("docs/dist/only"), "").unwrap();
    let found = shop.examine(&side);
    assert_eq!(reasons(&found), [Reason::LocalFiles]);
    assert_eq!(found.facts.local_files.unwrap().first, ["docs/dist/"]);
}

/// Says in the file of the owner that the build of this project writes `assets/js`.
fn configure(shop: &Shop, project: &Path, more: &str) {
    let path = shop.world.path("private/.config/fleet/worktrees.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text = format!(
        "schema = 1\n[[outputs]]\nproject = '{}'\nfolder = 'assets/js'\n\
         from = ['package.json']\nfiles = ['*.js', 'chunks/*.js']\n{more}",
        project.display()
    );
    fs::write(path, text).unwrap();
}

/// A worktree with a build in `assets/js`, which Git ignores.
fn built(shop: &Shop) -> PathBuf {
    let side = shop.add("side");
    fs::write(shop.main.join(".git/info/exclude"), "/assets/js/\n").unwrap();
    fs::create_dir_all(side.join("assets/js/chunks")).unwrap();
    fs::write(side.join("assets/js/app.js"), "").unwrap();
    fs::write(side.join("assets/js/chunks/a.js"), "").unwrap();
    side
}

#[test]
fn only_the_owner_of_the_computer_says_what_a_build_writes() {
    let shop = shop();
    let side = built(&shop);
    assert_eq!(shop.reasons(&side), [Reason::LocalFiles]);
    // A checkout cannot say it about itself.
    configure(&shop, &shop.main, "");
    let own = shop.world.path("private/.config");
    fs::rename(&own, side.join(".config")).unwrap();
    let found = reasons(&shop.examine(&side));
    assert!(found.contains(&Reason::LocalFiles), "{found:?}");
    fs::rename(side.join(".config"), &own).unwrap();
    assert_eq!(shop.reasons(&side), []);

    configure(&shop, &shop.origin, "");
    assert_eq!(shop.reasons(&side), [Reason::LocalFiles]);
    configure(&shop, &shop.world.path("nothing"), "");
    assert_eq!(shop.reasons(&side), [Reason::LocalFiles]);
    // It is about each checkout of the project, whichever one it names.
    configure(&shop, &side, "");
    assert_eq!(shop.reasons(&side), []);

    // Nobody knows what somebody meant with half a file.
    configure(&shop, &shop.main, "what = 1\n");
    let error = shop.try_examine(&side).unwrap_err();
    assert!(
        error.to_string().contains("worktrees.toml, line"),
        "{error}"
    );
}

#[test]
fn anything_that_the_build_does_not_write_keeps_a_worktree() {
    let shop = shop();
    let side = built(&shop);
    configure(&shop, &shop.main, "");
    let at = |name: &str| side.join("assets/js").join(name);
    for name in ["notes.md", "deep/er/app.js", ".env.js", "app.js.map"] {
        fs::create_dir_all(at(name).parent().unwrap()).unwrap();
        fs::write(at(name), "").unwrap();
        assert_eq!(shop.reasons(&side), [Reason::LocalFiles], "{name}");
        fs::remove_file(at(name)).unwrap();
        assert_eq!(shop.reasons(&side), [], "{name}");
    }
    // Neither does a link, whatever its name is.
    symlink(shop.world.path("origin/a"), at("link.js")).unwrap();
    assert_eq!(shop.reasons(&side), [Reason::LocalFiles]);
    fs::remove_file(at("link.js")).unwrap();

    // Git knows this one, so it is work and no build.
    git(&side, &["add", "--force", "assets/js/app.js"]);
    assert_eq!(shop.reasons(&side), [Reason::Staged]);
    git(&side, &["reset", "--quiet"]);
    assert_eq!(shop.reasons(&side), []);

    // Without what it is made from, nothing can make it again.
    fs::remove_file(side.join("package.json")).unwrap();
    let found = shop.reasons(&side);
    assert!(found.contains(&Reason::LocalFiles), "{found:?}");
}

#[test]
fn what_a_build_is_made_from_has_to_be_in_git() {
    let shop = shop();
    let side = built(&shop);
    configure(&shop, &shop.main, "");
    let text = fs::read_to_string(shop.world.path("private/.config/fleet/worktrees.toml"));
    let text = text.unwrap().replace("package.json", ".env.build");
    fs::write(
        shop.world.path("private/.config/fleet/worktrees.toml"),
        text,
    )
    .unwrap();
    fs::write(side.join(".env.build"), "").unwrap();
    let found = shop.examine(&side);
    assert_eq!(found.facts.local_files.unwrap().count, 2);
}

#[test]
fn merged_work_can_go_and_without_a_default_branch_nobody_knows() {
    let shop = shop();
    let side = shop.add("side");
    fs::write(side.join("b"), "b\n").unwrap();
    commit(&side);
    fs::write(side.join("b"), "b\nc\n").unwrap();
    commit(&side);
    assert_eq!(shop.reasons(&side), [Reason::NotMerged]);
    git(&side, &["push", "--quiet", "origin", "side"]);
    git(&shop.origin, &["merge", "--quiet", "--squash", "side"]);
    commit(&shop.origin);
    git(&shop.main, &["fetch", "--quiet"]);
    let found = shop.examine(&side);
    assert_eq!(reasons(&found), []);
    assert_eq!(found.facts.merge.state, MergeState::SameResult);

    let no_default = |_: &Path| {
        git(&shop.main, &["remote", "set-head", "origin", "--delete"]);
    };
    shop.only(&side, no_default, Reason::MergeUnknown);
}

#[test]
fn a_submodule_keeps_every_worktree_that_has_it() {
    let shop = shop();
    let side = shop.add("side");
    let with_module = |side: &Path| {
        let part = git(&shop.origin, &["rev-parse", "HEAD"]);
        let entry = format!("160000,{part},part");
        git(
            &shop.origin,
            &["update-index", "--add", "--cacheinfo", &entry],
        );
        git(
            &shop.origin,
            &["commit", "--quiet", "--message", "add a part"],
        );
        git(&shop.main, &["fetch", "--quiet"]);
        git(side, &["merge", "--quiet", "--ff-only", "origin/main"]);
    };
    let found = shop.only(&side, with_module, Reason::Submodules);
    assert_eq!(found.facts.submodules.unwrap().first, ["part"]);
}

#[test]
fn something_that_happened_a_short_time_ago_keeps_a_worktree() {
    let shop = shop();
    let side = shop.add("side");
    assert_eq!(shop.reasons(&side), []);
    let now = |clock| {
        let found = shop.with(clock, |here| examine(here, &side, &mut |_| Ok(())));
        reasons(&found.unwrap())
    };
    assert_eq!(now(clock), [Reason::RecentlyActive]);
    // This clock was wrong at one of the two moments.
    assert_eq!(now(|| 1_000_000_000_000), [Reason::RecentlyActive]);

    // An old time that somebody gives a file does not hide that it is new.
    fs::create_dir_all(side.join("node_modules")).unwrap();
    let file = side.join("node_modules/old");
    fs::write(&file, "").unwrap();
    let old = std::time::SystemTime::UNIX_EPOCH;
    let opened = fs::File::options().write(true).open(&file).unwrap();
    opened.set_modified(old).unwrap();
    let last = shop.examine(&side).facts.last_change_ms.unwrap();
    assert!(last.abs_diff(clock()) < 60_000, "{last}");
}

/// A program of this test, which always ends with it.
struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Git keeps what the filter leaves, and remembers only how large and how old the file
/// was. So it says that nothing changed.
#[test]
fn a_file_that_a_filter_changes_keeps_a_worktree() {
    let shop = shop();
    let attributes = shop.origin.join(".gitattributes");
    fs::write(shop.origin.join("conf"), "password=\n").unwrap();
    fs::write(&attributes, "conf filter=lfs\n").unwrap();
    commit(&shop.origin);
    git(&shop.main, &["pull", "--quiet"]);
    let whole = shop.add("whole");
    assert_eq!(shop.reasons(&whole), []);

    fs::write(&attributes, "conf filter=x\n").unwrap();
    commit(&shop.origin);
    git(&shop.main, &["pull", "--quiet"]);
    let clean = "sed s/password=.*/password=/";
    git(&shop.main, &["config", "filter.x.clean", clean]);
    let side = shop.add("side");
    let conf = side.join("conf");
    fs::write(&conf, "password=secret\n").unwrap();
    let old = SystemTime::now() - Duration::from_secs(2);
    fs::File::options()
        .write(true)
        .open(&conf)
        .unwrap()
        .set_modified(old)
        .unwrap();
    git(&side, &["add", "--all"]);
    assert_eq!(git(&side, &["status", "--porcelain"]), "");
    let found = shop.examine(&side);
    assert_eq!(reasons(&found), [Reason::HiddenChanges]);
    assert_eq!(found.facts.hidden_files.unwrap().first, ["conf"]);
}

#[test]
fn a_filter_in_the_own_settings_of_a_person_counts_wherever_they_are() {
    let shop = shop();
    shop.add("side");
    let other = shop.world.path("other");
    let (settings, attributes) = (other.join("settings"), other.join("git/attributes"));
    fs::create_dir_all(other.join("git")).unwrap();
    fs::write(&attributes, "package.json filter=x\n").unwrap();
    let text = format!("[core]\n\tattributesFile = {}\n", attributes.display());
    fs::write(&settings, text).unwrap();
    let is_hidden = |places: &[(&str, &Path)]| {
        let mut command = shop.world.command(&["worktrees", "--refresh", "--json"]);
        let out = command.envs(places.iter().copied()).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("recently-active"), "{text}");
        text.contains("hidden-changes")
    };
    assert!(!is_hidden(&[]));
    assert!(is_hidden(&[("XDG_CONFIG_HOME", &other)]));
    assert!(is_hidden(&[("GIT_CONFIG_GLOBAL", &settings)]));
}

#[test]
fn a_setting_of_one_worktree_does_not_hide_what_git_was_told_to_skip() {
    let shop = shop();
    git(&shop.main, &["config", "extensions.worktreeConfig", "true"]);
    let side = shop.add("side");
    let above = side.parent().unwrap().to_str().unwrap().to_owned();
    let hidden = |side: &Path| {
        hide(side, "--skip-worktree");
        git(side, &["config", "--worktree", "core.worktree", &above]);
    };
    shop.only(&side, hidden, Reason::HiddenChanges);
}

/// Such a setting comes along with a repository from a disk that sees no capitals.
#[test]
#[cfg(target_os = "linux")]
fn a_new_file_that_differs_only_in_capitals_is_seen() {
    let shop = shop();
    let side = shop.add("side");
    git(&shop.main, &["config", "core.ignoreCase", "true"]);
    let new = |side: &Path| fs::write(side.join("A"), "new").unwrap();
    shop.only(&side, new, Reason::Untracked);
}

/// Git keeps the path as somebody wrote it, and `lsof` writes the short one.
#[test]
#[cfg(target_os = "macos")]
fn a_program_is_seen_by_each_path_of_a_worktree() {
    let shop = shop();
    let side = shop.world.path("side").to_str().unwrap().to_owned();
    let side = PathBuf::from(format!("/System/Volumes/Data{side}"));
    let add = ["worktree", "add", "--quiet", "-b", "side"];
    git(&shop.main, &[&add[..], &[side.to_str().unwrap()]].concat());
    let mut works = None;
    let work = |side: &Path| {
        let mut sleep = Command::new("/bin/sleep");
        let sleep = sleep.args(["600"]).current_dir(side);
        works = Some(Program(sleep.stdout(Stdio::null()).spawn().unwrap()));
    };
    let found = shop.only(&side, work, Reason::InUse);
    assert_eq!(Path::new(&found.path), side);
}

/// Somebody can tell Git not to use a repository without files that it finds by itself.
#[test]
fn a_bare_repository_is_read_whatever_the_settings_say() {
    let shop = shop();
    let bare = shop.world.path("private/Projects/bare.git");
    let from = shop.origin.to_str().unwrap();
    let clone = ["clone", "--quiet", "--bare", from, bare.to_str().unwrap()];
    git(&shop.world.path(""), &clone);
    let side = shop.world.path("side");
    let add = ["worktree", "add", "--quiet", "-b", "side"];
    git(&bare, &[&add[..], &[side.to_str().unwrap()]].concat());
    let settings = "[safe]\n\tbareRepository = explicit\n";
    fs::write(shop.world.path("private/.gitconfig"), settings).unwrap();
    let out = shop.world.fleet(&["worktrees", "--refresh", "--json"]);
    let seen: Worktrees = decode(&out.stdout).unwrap();
    let paths: Vec<_> = list(&seen).worktrees.iter().map(|one| &*one.path).collect();
    assert!(paths.contains(&side.to_str().unwrap()), "{seen:?}");
}

/// `lsof` writes this name in a way that can also mean another one.
#[test]
#[cfg(target_os = "macos")]
fn a_worktree_that_lsof_cannot_name_is_never_quiet() {
    let shop = shop();
    let side = shop.world.path("side\u{1}x");
    let add = ["worktree", "add", "--quiet", "-b", "side"];
    git(&shop.main, &[&add[..], &[side.to_str().unwrap()]].concat());
    let found = shop.examine(&side);
    assert_eq!(reasons(&found), [Reason::ActivityUnknown]);
    assert_eq!(found.facts.processes, None);
}

#[test]
fn a_program_that_uses_a_worktree_keeps_it() {
    let shop = shop();
    let start = |command: &mut Command| {
        let command = command.stdin(Stdio::null()).stdout(Stdio::null());
        Program(command.spawn().unwrap())
    };
    // A name that `lsof` writes in another way.
    let side = shop.world.path("side ü");
    git(
        &shop.main,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "side",
            side.to_str().unwrap(),
        ],
    );
    let mut works = None;
    let work = |side: &Path| {
        let mut sleep = Command::new("/bin/sleep");
        works = Some(start(sleep.args(["600"]).current_dir(side)));
    };
    let found = shop.only(&side, work, Reason::InUse);
    assert_eq!(found.facts.processes.unwrap().count, 1);
    // Not which one.
    assert!(!format!("{found:?}").contains("sleep"), "{found:?}");
    drop(works.take());

    let open = |side: &Path| {
        let mut tail = Command::new("/usr/bin/tail");
        works = Some(start(tail.arg("-f").arg(side.join("a")).current_dir("/")));
    };
    shop.only(&side, open, Reason::InUse);
    drop(works);
    assert_eq!(shop.reasons(&side), []);
}

#[test]
fn a_task_that_is_at_work_or_unknown_keeps_a_worktree() {
    let shop = shop();
    let side = shop.add("side");
    // Without the app there is nothing to know.
    assert_eq!(shop.reasons(&side), []);
    // It is used here, but nobody can see how. The same goes without a home folder.
    let folder = shop.world.path("private/.t3");
    shop.only(
        &side,
        |_| fs::create_dir(&folder).unwrap(),
        Reason::ActivityUnknown,
    );
    fs::remove_dir(&folder).unwrap();
    let here = |home| {
        let root = &shop.world.root();
        let here = Here {
            root,
            home,
            clock: later,
            places: None,
        };
        reasons(&examine(&here, &side, &mut |_| Ok(())).unwrap())
    };
    let home = shop.world.path("private");
    assert_eq!(here(Some(&home)), []);
    assert_eq!(here(None), [Reason::ActivityUnknown]);
    let gone = shop.world.path("gone");
    assert_eq!(here(Some(&gone)), [Reason::ActivityUnknown]);
    let mut app = App::new(&shop.world);
    // One that is ready, in a folder of the worktree.
    app.task("a", Some(&side.join("deep/er")), "null", "null");
    let found = shop.examine(&side);
    assert_eq!(reasons(&found), []);
    assert_eq!(found.facts.tasks.unwrap().tasks, 1);
    assert!(!format!("{found:?}").contains("private title"));

    let runs = "orchestration_v2_projection_runs";
    let asks = "orchestration_v2_projection_runtime_requests";
    for (table, state) in [(runs, "running"), (runs, "queued"), (asks, "pending")] {
        let work = |_: &Path| app.does(&format!("insert into {table} values ('a', '{state}');"));
        shop.only(&side, work, Reason::TaskActive);
        app.does(&format!("delete from {table};"));
    }
    let recent = |_: &Path| {
        app.does(
            "update orchestration_v2_projection_threads
             set updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '+3 days', '-1 hour');",
        );
    };
    shop.only(&side, recent, Reason::RecentlyActive);
    app.does("update orchestration_v2_projection_threads set updated_at = '2026-01-01T00:00:00Z';");
    let other_form = |_: &Path| app.does(&format!("drop table {runs};"));
    shop.only(&side, other_form, Reason::ActivityUnknown);
}

#[test]
fn only_what_the_repository_means_is_a_worktree() {
    let shop = shop();
    let side = shop.add("side");
    let main = shop.examine(&shop.main);
    assert_eq!(reasons(&main), [Reason::MainCheckout]);

    // A copy looks the same, and shares everything that Git keeps for the real one.
    let copy = shop.world.path("copy");
    let copied = Command::new("/bin/cp")
        .arg("-R")
        .args([&side, &copy])
        .status();
    assert!(copied.unwrap().success());
    let refused = shop.try_examine(&copy).unwrap_err();
    assert_eq!(refused.code, ErrorCode::ContentMismatch, "{refused}");
    assert_eq!(shop.reasons(&side), []);
    // Now the copy is where the worktree was, and that is as good.
    fs::remove_dir_all(&side).unwrap();
    fs::rename(&copy, &side).unwrap();
    assert_eq!(shop.reasons(&side), []);

    // Moved without Git: it does not know this one, and misses the other one.
    fs::rename(&side, &copy).unwrap();
    let refused = shop.try_examine(&copy).unwrap_err();
    assert_eq!(refused.code, ErrorCode::ContentMismatch, "{refused}");
    let refused = shop.try_examine(&side).unwrap_err();
    assert_eq!(refused.code, ErrorCode::MissingFile, "{refused}");
    let seen = shop.refresh();
    let missing = &list(&seen).worktrees[0];
    assert_eq!(reasons(missing), [Reason::FolderMissing]);
    assert_eq!((missing.size, &missing.problems[..]), (None, &[][..]));

    // Only the files are left, for example after something cleaned up a folder.
    fs::create_dir(&side).unwrap();
    fs::write(side.join("a"), "a\n").unwrap();
    let seen = shop.refresh();
    let rest = &list(&seen).worktrees[0];
    assert!(reasons(rest).contains(&Reason::Incomplete), "{rest:?}");
    assert_eq!(rest.problems.len(), 1, "{rest:?}");
    fs::remove_dir_all(&side).unwrap();

    // Another repository in its place.
    repository(&side);
    let seen = shop.refresh();
    let other = &list(&seen).worktrees[0];
    assert!(reasons(other).contains(&Reason::Incomplete), "{other:?}");
    assert_eq!(other.problems[0].code, ErrorCode::ContentMismatch);

    let elsewhere = shop.world.path("private");
    assert!(shop.try_examine(&elsewhere).is_err());
    let link = shop.world.path("link");
    let next = shop.add("next");
    symlink(&next, &link).unwrap();
    assert_eq!(shop.examine(&link).path, next.to_str().unwrap());
}

#[test]
#[cfg(target_os = "macos")]
fn another_disk_in_a_worktree_keeps_it() {
    let shop = shop();
    let side = shop.add("side");
    let at = side.join("node_modules/disk");
    fs::create_dir_all(&at).unwrap();
    let mut image = None;
    let attach = |_: &Path| image = Some(image::Image::new(&shop.world, &at));
    let found = shop.only(&side, attach, Reason::OtherDisk);
    let first = found.facts.mount_points.unwrap().first;
    assert_eq!(first, ["node_modules/disk"]);
}

/// Everything that a repository can say to start a program.
#[test]
fn a_hostile_repository_starts_nothing_and_nothing_in_it_changes() {
    let shop = shop();
    let (side, ran) = (shop.add("side"), shop.world.path("ran"));
    let program = shop.world.path("program");
    let script = format!("#!/bin/sh\necho x >> {:?}\ncat\n", ran.to_str().unwrap());
    fs::write(&program, script).unwrap();
    chmod(&program, 0o755);
    fs::write(side.join("b"), "b\n").unwrap();
    commit(&side);
    let hooks = shop.main.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    for hook in ["post-index-change", "reference-transaction"] {
        fs::copy(&program, hooks.join(hook)).unwrap();
    }
    let program = program.to_str().unwrap();
    for name in [
        "core.fsmonitor",
        "core.pager",
        "core.sshCommand",
        "diff.external",
        "diff.evil.command",
        "diff.evil.textconv",
        "filter.evil.clean",
        "filter.evil.smudge",
        "filter.evil.process",
        "merge.evil.driver",
    ] {
        git(&shop.main, &["config", name, program]);
    }
    let attributes = "* filter=evil diff=evil merge=evil\n";
    fs::write(shop.main.join(".git/info/attributes"), attributes).unwrap();
    // The same contents with a new time, so that Git wants to read it again.
    fs::write(side.join("a"), "a\n").unwrap();
    let _ = fs::remove_file(&ran);

    let all = || [&shop.main, &side, &shop.origin].map(|folder| snapshot(folder));
    let before = all();
    let found = shop.examine(&side);
    let seen = shop.refresh();
    assert!(!ran.exists(), "a program of the repository ran");
    for (now, before) in all().iter().flatten().zip(before.iter().flatten()) {
        assert!(now == before, "{now:.200} {before:.200}");
    }
    assert!(reasons(&found).contains(&Reason::NotMerged), "{found:?}");
    assert_eq!(list(&seen).worktrees[0].verdict, found.verdict);
}

#[test]
fn the_list_has_every_worktree_and_shows_what_was_stored() {
    let shop = shop();
    let names = ["small", "large", "stays", "gone"];
    let [small, large, stays, gone] = names.map(|name| shop.add(name));
    for (path, bytes) in [(&small, 20_000), (&large, 200_000)] {
        fs::create_dir(path.join("dist")).unwrap();
        fs::write(path.join("dist/made"), vec![1; bytes]).unwrap();
    }
    fs::write(stays.join("new"), "").unwrap();
    fs::remove_dir_all(&gone).unwrap();

    let (text, out) = shop.world.both(&["worktrees"]);
    assert!(
        text.contains("Nobody looked at the worktrees yet"),
        "{text}"
    );
    let none: Worktrees = decode(&out.stdout).unwrap();
    assert!(none.worktrees.is_none() && !shop.world.root().exists());

    let all = || [&shop.main, &small, &large, &stays].map(|folder| snapshot(folder));
    let before = all();
    let seen = shop.refresh();
    assert!(all() == before, "looking changed something");
    let source = seen.worktrees.as_ref().unwrap();
    assert_eq!(source.state(), SourceState::Complete, "{source:?}");
    assert_eq!(seen.tasks.as_ref().unwrap().state(), SourceState::Absent);
    let found = list(&seen);
    let paths: Vec<_> = found.worktrees.iter().map(|w| Path::new(&w.path)).collect();
    assert_eq!(paths, [&large, &small, &stays, &gone]);
    let sizes: Vec<_> = found.worktrees.iter().map(|w| w.size).collect();
    let free = sizes[0].unwrap().disk_bytes + sizes[1].unwrap().disk_bytes;
    assert_eq!(
        (found.removable, found.removable_size.disk_bytes),
        (2, free)
    );
    let one = &found.worktrees[2];
    assert_eq!(one.id, CheckoutId::of(stays.to_str().unwrap()));
    assert_eq!(
        (&*one.project_name, one.branch.as_deref()),
        ("shop", Some("stays"))
    );
    // One at a time gives the same as all together.
    for one in &found.worktrees[..3] {
        assert_eq!(shop.examine(Path::new(&one.path)), *one);
    }

    // The stored result is a view: it does not know what happened after.
    fs::write(large.join("new"), "").unwrap();
    let (text, out) = shop.world.both(&["worktrees"]);
    let stored: Worktrees = decode(&out.stdout).unwrap();
    assert_eq!(stored.worktrees, seen.worktrees);
    let at = |name: &str| text.find(name).unwrap_or_else(|| panic!("{name}: {text}"));
    let order = [
        "Can go",
        large.to_str().unwrap(),
        small.to_str().unwrap(),
        "Stays",
        stays.to_str().unwrap(),
        gone.to_str().unwrap(),
        "2 can go. Together they take ",
    ];
    assert!(order.is_sorted_by_key(|name| at(name)), "{text}");
    assert!(text.contains("never used"), "{text}");
    // Only the programs of root and in a container of one user are all to be seen.
    let sees_all = found.worktrees[0].facts.processes.unwrap().has_other_users;
    assert_eq!(text.contains("a program of another user works"), !sees_all);
    #[cfg(target_os = "macos")]
    assert_eq!(sees_all, rustix::process::geteuid().is_root());
    assert!(
        text.contains("untracked") && text.contains("folder missing"),
        "{text}"
    );
    assert_eq!(shop.reasons(&large), [Reason::Untracked]);
}

#[test]
fn a_worktree_that_git_leaves_out_is_told_and_keeps_the_others() {
    let shop = shop();
    let [side, lost] = ["side", "lost"].map(|name| shop.add(name));
    fs::write(lost.join("new"), "").unwrap();
    assert_eq!(shop.reasons(&side), []);
    let all = shop.main.join(".git/worktrees");
    let look = || {
        let seen = shop.refresh();
        let source = seen.worktrees.as_ref().unwrap();
        let told = source.problems().iter();
        let told = told.filter(|p| p.error.to_string().contains("not all worktrees of shop"));
        assert_eq!(list(&seen).removable, 0, "{seen:?}");
        assert_eq!((source.state(), told.count()), (SourceState::Partial, 1));
        list(&seen).worktrees.len()
    };
    // As a crash can leave it.
    let file = all.join("lost/gitdir");
    let before = fs::read(&file).unwrap();
    fs::write(&file, "").unwrap();
    assert_eq!(look(), 1);
    let found = shop.examine(&side);
    assert_eq!(reasons(&found), [Reason::Incomplete]);
    assert!(
        found.problems[0]
            .to_string()
            .contains("left out a checkout")
    );
    assert!(found.problems[0].to_string().contains("worktree repair"));
    // Or if somebody stopped while the notes were deleted.
    fs::remove_file(&file).unwrap();
    let found = shop.examine(&side);
    let told = found.problems[0].to_string();
    assert!(told.contains("'git worktree prune -n'"), "{told}");
    fs::write(&file, before).unwrap();

    chmod(&all, 0);
    assert_eq!(look(), 0);
    assert!(shop.try_examine(&side).is_err());
    chmod(&all, 0o755);
    assert_eq!(shop.reasons(&side), []);
}

#[test]
fn what_a_killed_look_left_behind_is_removed() {
    let shop = shop();
    shop.add("side");
    shop.refresh();
    let left = shop.world.root().join("scratch-7");
    fs::create_dir(&left).unwrap();
    fs::write(left.join("theirs"), "private").unwrap();
    shop.refresh();
    assert!(!left.exists());
}

#[test]
fn a_damaged_or_busy_result_is_told() {
    let shop = shop();
    shop.add("side");
    shop.refresh();
    let store = shop.world.store();
    store.replace(RESULT, b"{\"schema\":").unwrap();
    let (text, _) = shop.world.both(&["worktrees"]);
    assert!(text.contains("fleet worktrees --refresh"), "{text}");
    assert_eq!(list(&shop.refresh()).worktrees.len(), 1);
    // One of a newer Fleet stays.
    let newer = br#"{"data":{},"schema":"fleet.worktrees","version":{"major":2,"minor":0}}"#;
    store.replace(RESULT, newer).unwrap();
    let args = ["worktrees", "--refresh"];
    assert_eq!(shop.world.error(&args).0, ErrorCode::UnsupportedVersion);
    assert_eq!(store.read(RESULT).unwrap().unwrap(), newer);

    let _lock = store.lock("worktrees").unwrap();
    assert_eq!(shop.world.error(&args).0, ErrorCode::Busy);
}

/// Whatever happened, the scan is still the one of then, and nobody looks again.
#[test]
fn the_list_says_what_fleet_did_after_it() {
    let shop = shop();
    let paths = ["one", "two", "three", "four"].map(|name| shop.add(name));
    let read = |here: &Here<'_>| answer(here, None, &mut |_| Ok(())).unwrap();
    let before = shop.with(clock, |here| {
        answer(here, Some(Refresh::default()), &mut |_| Ok(()))
    });
    let before = before.unwrap();
    let sum = list(&before).changes_since_scan.clone().unwrap();
    assert_eq!((sum.is_changed, sum.error), (false, None));
    let store = shop.world.store();
    let bytes = store.read(RESULT).unwrap();
    // An older Fleet here can read it: there is nothing new in it.
    assert!(!String::from_utf8_lossy(bytes.as_ref().unwrap()).contains("since_scan"));

    fs::remove_dir_all(&paths[0]).unwrap();
    let run = did(&store, did::remove(&paths[0]), StepState::Done, clock());
    did(&store, did::remove(&paths[1]), StepState::Blocked, clock());
    did(&store, did::remove(&paths[2]), StepState::Failed, clock());
    let target = did::clean(&paths[3].join("target"));
    did(&store, target, StepState::Done, clock());
    let (text, out) = shop.world.both(&["worktrees"]);
    let after: Worktrees = decode(&out.stdout).unwrap();
    assert_eq!(store.read(RESULT).unwrap(), bytes);
    let mut found = list(&after).clone();
    assert!(found.changes_since_scan.as_ref().unwrap().is_changed);
    let of = |path: &PathBuf| {
        let mut all = found.worktrees.iter();
        let one = all.find(|one| Path::new(&one.path) == path).unwrap();
        one.since_scan.clone()
    };
    let states = paths.each_ref().map(|path| of(path).map(|one| one.state));
    let expected = [
        Some(SinceState::Gone),
        None,
        Some(SinceState::Unknown),
        Some(SinceState::Changed),
    ];
    assert_eq!(states, expected);
    assert_eq!(of(&paths[0]).unwrap().run, run);
    let gone = text.split_once("  Gone\n").unwrap().1;
    assert!(gone.contains(paths[0].to_str().unwrap()), "{text}");
    // The verdict is from before, so none of these stands with what can go.
    let (first, other) = text.split_once("  Look again\n").unwrap();
    for (path, is_marked) in paths.iter().zip([true, false, true, true]) {
        assert_ne!(first.contains(path.to_str().unwrap()), is_marked, "{text}");
    }
    assert!(other.contains("  (not certain since then)"), "{text}");
    assert!(text.contains("  (changed since then)"), "{text}");
    // All that the scan found is as it was.
    for one in &mut found.worktrees {
        one.since_scan = None;
    }
    found.changes_since_scan = list(&before).changes_since_scan.clone();
    assert_eq!(&found, list(&before));
    let read_at = |seen: &Worktrees| seen.worktrees.as_ref().unwrap().read_at_ms();
    assert_eq!(read_at(&after), read_at(&before));

    // A journal that nobody can read can be about any of them.
    let course = format!("operations/courses/{run}.json");
    store.replace(&course, b"{").unwrap();
    let damaged = shop.with(clock, read);
    let sum = list(&damaged).changes_since_scan.clone().unwrap();
    assert_eq!(sum.error.unwrap().code, ErrorCode::DamagedJournal);
    let first = &list(&damaged).worktrees;
    let first = first.iter().find(|one| Path::new(&one.path) == paths[0]);
    assert_eq!(first.unwrap().since_scan, None);
    let out = shop.world.fleet(&["worktrees"]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.contains("Nobody can tell all"), "{text}");
    // One of these is the one that went.
    assert!(
        !text.contains("  Can go\n") && !text.contains(" can go."),
        "{text}"
    );
}

/// It can have been measured before it went, so the new list does not bring it back.
#[test]
fn a_removal_during_the_look_is_in_the_list_until_a_look_that_began_later() {
    let shop = shop();
    let path = shop.add("one");
    let store = shop.world.store();
    let state = |out: &[u8]| {
        let seen: Worktrees = decode(out).unwrap();
        let mark = list(&seen).worktrees[0].since_scan.clone();
        let sum = list(&seen).changes_since_scan.as_ref().unwrap();
        assert_eq!(sum.is_changed, mark.is_some());
        mark.map(|mark| mark.state)
    };
    let refresh = ["worktrees", "--refresh", "--json"];
    // The projects are known then, so the next one only looks at the worktrees.
    assert_eq!(state(&shop.world.fleet(&refresh).stdout), None);
    make_slow(&shop.main);
    let mut command = shop.world.command(&refresh);
    let mut busy = command.stdout(Stdio::piped()).spawn().unwrap();
    // The time of the look is from before its first question to Git.
    let place = path.to_str().unwrap();
    let asks = || {
        let all = route::run("/bin/ps", &["-axww", "-o", "args="]);
        let all = String::from_utf8_lossy(&all).into_owned();
        all.lines().any(|line| line.contains(place))
    };
    while !asks() {
        assert!(busy.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    did(&store, did::remove(&path), StepState::Done, clock());
    assert!(let_go(&shop.main, &mut busy).success());
    let out = busy.wait_with_output().unwrap();
    // Something is there, whatever that is.
    assert_eq!(state(&out.stdout), Some(SinceState::Changed));
    let away = shop.world.path("away");
    fs::rename(&path, &away).unwrap();
    let out = shop.world.fleet(&["worktrees", "--json"]);
    assert_eq!(state(&out.stdout), Some(SinceState::Gone));
    fs::rename(&away, &path).unwrap();

    fs::remove_file(shop.main.join(".git/info/exclude")).unwrap();
    assert_eq!(state(&shop.world.fleet(&refresh).stdout), None);
}

/// What Fleet 0.4.0 stored, or says on another computer, has no word about it.
#[test]
fn an_older_list_says_nothing_about_what_happened_after_it() {
    let mut old: serde_json::Value =
        serde_json::from_slice(include_bytes!("client/worktrees.json")).unwrap();
    old["version"]["minor"] = 0.into();
    let list = &mut old["data"]["worktrees"]["data"];
    let list = list.as_object_mut().unwrap();
    list.remove("changes_since_scan").unwrap();
    let first = list["worktrees"][0].as_object_mut().unwrap();
    first.remove("since_scan").unwrap();
    let reply = serde_json::json!({
        "schema": "fleet.reply",
        "version": {"major": 1, "minor": 8},
        "data": {"seen": {"worktrees": old["data"]}},
    });
    let read: Worktrees = decode(old.to_string().as_bytes()).unwrap();
    let reply: Reply = decode(reply.to_string().as_bytes()).unwrap();
    assert_eq!(reply, Reply::Seen(Box::new(Seen::Worktrees(read.clone()))));
    assert_eq!(self::list(&read).changes_since_scan, None);

    // But if it is the one of this computer, this Fleet compares it.
    let shop = shop();
    let store = shop.world.store();
    store.replace(RESULT, old.to_string().as_bytes()).unwrap();
    let path = Path::new("/home/example/worktrees/shop/pay");
    did(&store, did::remove(path), StepState::Done, clock());
    let read = |here: &Here<'_>| answer(here, None, &mut |_| Ok(())).unwrap();
    let seen = shop.with(clock, read);
    let mark = self::list(&seen).worktrees[0].since_scan.as_ref().unwrap();
    assert_eq!(mark.state, SinceState::Gone);
}

#[test]
fn a_repository_that_is_gone_hides_no_other_and_the_list_says_so() {
    let shop = shop();
    shop.add("side");
    let other = shop.world.path("private/Projects/other");
    repository(&other);
    shop.refresh();
    fs::remove_dir_all(&other).unwrap();
    let seen = shop.refresh();
    let source = seen.worktrees.as_ref().unwrap();
    assert_eq!(source.state(), SourceState::Partial);
    assert!(source.problems()[0].error.to_string().contains("other"));
    assert_eq!(list(&seen).worktrees.len(), 1);
}

#[test]
fn a_paired_computer_judges_its_own_worktrees() {
    let two = Two::new();
    two.pair();
    let main = two.laptop.path("private/Projects/shop");
    repository(&main);
    let side = two.laptop.path("side");
    let add = ["worktree", "add", "--quiet", side.to_str().unwrap()];
    git(&main, &add);
    let before = two.desk.state();
    let read = |args: &[&str]| {
        let args = [&["worktrees", "--target", "laptop", "--json"], args].concat();
        let out = two.fleet(&two.desk, &args);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        decode::<Worktrees>(&out.stdout).unwrap()
    };
    assert_eq!(read(&[]).worktrees, None);
    let seen = read(&["--refresh"]);
    let found = &list(&seen).worktrees[0];
    assert_eq!(Path::new(&found.path), side);
    // It is new, and this repository has no remote.
    let expected = [Reason::RecentlyActive, Reason::MergeUnknown];
    assert_eq!(reasons(found), expected);
    assert_eq!(read(&[]).worktrees, seen.worktrees);
    assert_eq!(two.desk.state(), before);
}

/// The fields and values that a client can count on, and no others.
#[test]
fn clients_can_rely_on_this_document() {
    let promised = include_bytes!("client/worktrees.json");
    let read: Worktrees = decode(promised).unwrap();
    let [now, promised] = [&encode(&read).unwrap()[..], promised]
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap());
    assert_eq!(now, promised);
}
