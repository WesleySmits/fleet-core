//! `fleet worktrees remove` cannot be undone, so each test looks at everything that has
//! to stay too. All of it happens in repositories and on disks that the test made.

#[allow(dead_code)]
#[path = "support/app.rs"]
mod app;
#[allow(dead_code)]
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

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::model::{CheckoutId, Proposal};
use repository::{commit, git, repository};
use route::perform;
use world::*;

/// Elsewhere all of this would only prove that Fleet refuses it.
#[cfg(target_os = "linux")]
#[test]
fn these_tests_are_on_the_kind_of_disk_that_they_are_about() {
    let place = World::new();
    let args = ["-f", "-c", "%T", text(&place.path(""))].map(str::to_owned);
    let kind = Command::new("/usr/bin/stat").args(args).output().unwrap();
    assert_eq!(kind.stdout, b"ext2/ext3\n");
}

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn text(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A project with two worktrees. The work in `side` is merged.
struct Shop {
    world: World,
    main: PathBuf,
    side: PathBuf,
}

impl Shop {
    fn new() -> Self {
        let world = World::new();
        let (main, side) = (world.path("private/Projects/shop"), world.path("side"));
        Self::at(world, main, side)
    }

    fn at(world: World, main: PathBuf, side: PathBuf) -> Self {
        fs::remove_file(world.path("fleet.toml")).unwrap();
        let origin = world.path("origin");
        repository(&origin);
        write(&origin.join(".gitignore"), ".env*\nnode_modules\ndist\n");
        write(&origin.join("deep/er/one"), "one\n");
        write(&origin.join("package.json"), "{}\n");
        commit(&origin);
        fs::create_dir_all(main.parent().unwrap()).unwrap();
        git(
            &world.path(""),
            &["clone", "--quiet", text(&origin), text(&main)],
        );
        let shop = Self { world, main, side };
        shop.add("side", &shop.side);
        shop.add("other", &shop.world.path("other"));
        // A folder with something that only counts here.
        let own = ["update-ref", "refs/worktree/first", "HEAD"];
        git(&shop.side, &own);

        // Three ways out of the worktree.
        let outside = shop.side.parent().unwrap().join("outside");
        write(&outside.join("in/file"), "outside\n");
        write(&shop.side.join("work"), "work\n");
        symlink("../outside", shop.side.join("link")).unwrap();
        commit(&shop.side);
        git(&origin, &["pull", "--quiet", text(&shop.side), "side"]);
        git(&shop.main, &["fetch", "--quiet"]);
        for made in ["node_modules/x/index.js", "node_modules/y/a", "dist/app.js"] {
            write(&shop.side.join(made), "made\n");
        }
        let modules = shop.side.join("node_modules");
        fs::hard_link(outside.join("in/file"), modules.join("linked")).unwrap();
        symlink(&outside, modules.join("out")).unwrap();
        // What has to stay for the others.
        write(&shop.main.join("a"), "half\n");
        git(&shop.main, &["stash", "--quiet"]);
        write(&shop.main.join("a"), "again half\n");
        write(&shop.world.path("other/new"), "not merged\n");
        shop
    }

    fn add(&self, name: &str, path: &Path) {
        let add = ["worktree", "add", "--quiet", "-b", name, text(path)];
        git(&self.main, &add);
    }

    fn id(&self) -> CheckoutId {
        CheckoutId::of(text(&self.side))
    }

    /// Everything there is but what Fleet keeps.
    fn all(&self) -> Kept {
        kept(&self.world.path(""), &[])
    }

    fn removal(&self, ids: &[&CheckoutId], more: &[&str]) -> Command {
        let ids: Vec<_> = ids.iter().map(|id| id.to_string()).collect();
        let ids = ids.iter().map(String::as_str);
        let args = ["worktrees", "remove"].into_iter().chain(ids);
        let args: Vec<_> = args.chain(more.iter().copied()).collect();
        self.world.command(&args)
    }
}

/// Of each file and folder its mode, when it was written, and what is in it.
type Kept = BTreeMap<PathBuf, (u32, i64, Vec<u8>)>;

fn kept(folder: &Path, gone: &[&Path]) -> Kept {
    let mut all = BTreeMap::new();
    let mut left = vec![folder.to_owned()];
    while let Some(path) = left.pop() {
        // Git sets the time of a shared index when it only reads it.
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let is_read = name.starts_with("sharedindex.");
        let is_other = path.ends_with("private/fleet") || path.ends_with("disk.dmg");
        if is_read || is_other || gone.contains(&&*path) {
            continue;
        }
        let stat = path.symlink_metadata().unwrap();
        let (mut time, mut contents) = (stat.mtime_nsec() + stat.mtime(), Vec::new());
        if stat.is_dir() {
            time = 0;
            let below = fs::read_dir(&path).into_iter().flatten();
            left.extend(below.map(|entry| entry.unwrap().path()));
        } else if stat.is_symlink() {
            contents = fs::read_link(&path).unwrap().as_os_str().as_bytes().into();
        } else {
            contents = fs::read(&path).unwrap_or_default();
        }
        all.insert(path, (stat.mode(), time, contents));
    }
    all
}

/// Says only which files are not the same.
fn same(now: &Kept, before: &Kept, when: &str) {
    let all = now.keys().chain(before.keys());
    let other: Vec<_> = all
        .filter(|path| now.get(*path) != before.get(*path))
        .collect();
    assert!(other.is_empty(), "{when}: {other:?}");
}

/// The reason why the only one that was named has to stay.
fn refusal(mut command: Command) -> (ErrorCode, String) {
    let out = command.output().unwrap();
    let plan: Proposal = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert!(plan.operation.is_none(), "{plan:?}");
    let [refused] = &plan.refused[..] else {
        panic!("{plan:?}")
    };
    assert_eq!(
        out.status.code(),
        Some(refused.error.code.exit_code().into())
    );
    (refused.error.code, refused.error.to_string())
}

#[test]
fn what_has_to_stay_is_refused_before_any_question() {
    let shop = Shop::new();
    let all = shop.all();
    let (code, error) = refusal(shop.removal(&[&shop.id()], &["--json"]));
    assert_eq!(code, ErrorCode::InvalidValue);
    assert!(error.contains("fleet worktrees --refresh"), "{error}");

    let out = shop.world.fleet(&["worktrees", "--refresh"]);
    assert!(out.status.success(), "{out:?}");
    let (code, error) = refusal(shop.removal(&[&shop.id()], &["--json"]));
    // All of it was made just now.
    assert_eq!(code, ErrorCode::Busy, "{error}");
    let out = shop.world.fleet(&["projects", "--refresh"]);
    assert!(out.status.success(), "{out:?}");
    let main = CheckoutId::of(text(&shop.main));
    let (code, error) = refusal(shop.removal(&[&main], &["--json"]));
    assert_eq!(code, ErrorCode::NotPermitted);
    assert!(error.contains("main"), "{error}");
    for wrong in [
        &["worktrees", "remove"][..],
        &["worktrees", "remove", "--all"],
        &["worktrees", "remove", "side"],
        &["worktrees", "remove", text(&shop.side)],
        &["worktrees", "--refresh", "remove"],
    ] {
        assert_eq!(shop.world.error(wrong).0, ErrorCode::Usage, "{wrong:?}");
    }
    same(&shop.all(), &all, "refused");
}

/// Everything in a test happened just now. So Fleet has to think that it is some days
/// later, and only a program for tests can.
#[cfg(feature = "crash-test")]
mod crash_test {
    use std::any::Any;
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::{Child, Output, Stdio};
    #[cfg(target_os = "linux")]
    use std::sync::mpsc::channel;

    use super::*;
    use app::App;
    use fleet::model::worktree::{Reason, Revision, Verdict};
    use fleet::model::{OperationReport, Outcome, Recovery, SinceState, StepState, Task};
    use fleet::worktrees::Worktrees;
    use image::Image;
    use repository::ask;
    use route::Two;
    use serde_json::{Value, json};
    use terminal::{Done, Terminal, answered, code_in, each, is_no_question, quickly, reviewed};

    const DELETING: &str = "before something is deleted";
    const FORGETTING: &str = "before Git forgets a worktree";

    fn later(mut command: Command) -> Command {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        command
            .env("FLEET_DAYS_LATER", "3")
            .env("FLEET_NO_FLUSH", "1");
        command
    }

    impl Shop {
        /// Fleet knows where the worktrees are.
        fn seen() -> Self {
            let shop = Self::new();
            shop.look("projects");
            shop
        }

        fn look(&self, what: &str) {
            let out = later(self.world.command(&[what, "--refresh"])).output();
            assert!(out.as_ref().unwrap().status.success(), "{out:?}");
        }

        /// What the last list says that Fleet did to it after that. Nobody looks again.
        fn mark(&self, world: &World, more: &[&str]) -> Option<SinceState> {
            let args = [&["worktrees", "--json"], more].concat();
            let out = later(world.command(&args)).output().unwrap();
            let seen: Worktrees = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
            let list = seen.worktrees.as_ref().unwrap().data().unwrap();
            let mut all = list.worktrees.iter();
            let one = all.find(|one| one.id == self.id()).unwrap();
            let state = one.since_scan.as_ref().map(|mark| mark.state);
            let sum = list.changes_since_scan.as_ref().unwrap();
            assert_eq!((sum.is_changed, &sum.error), (state.is_some(), &None));
            state
        }

        fn command(&self) -> Command {
            later(self.removal(&[&self.id()], &["--json"]))
        }

        /// With `yes` to the question.
        fn removed(&self) -> Done {
            answered(self.command(), "yes\n")
        }

        fn dry_run(&self) -> Command {
            later(self.removal(&[&self.id()], &["--dry-run", "--json"]))
        }

        /// The folder that Git keeps for the worktree alone, without a link in its path.
        fn own(&self) -> PathBuf {
            let shared = self.main.join(".git").canonicalize().unwrap();
            shared.join("worktrees/side")
        }

        /// Everything there is but the worktree `side` and what Git keeps for it alone.
        fn rest(&self) -> Kept {
            kept(&self.world.path(""), &[&self.side, &self.own()])
        }

        /// Whether it is gone, and nothing else is.
        fn is_gone(&self, rest: &Kept) {
            assert!(!self.side.exists());
            assert!(!self.own().exists());
            same(&self.rest(), rest, "removed");
            let list = git(&self.main, &["worktree", "list", "--porcelain"]);
            assert!(!list.contains(text(&self.side)), "{list}");
            assert!(!list.contains("prunable"), "{list}");
        }
    }

    fn report(done: &Done) -> OperationReport {
        let report: OperationReport =
            decode(&done.stdout).unwrap_or_else(|e| panic!("{e}: {}", done.text()));
        report.check(&report.operation).unwrap();
        report
    }

    /// How the only step ended, and why.
    fn ended(report: &OperationReport) -> (StepState, String) {
        let [step] = &report.course.as_ref().unwrap().steps[..] else {
            panic!("{report:?}")
        };
        let error = step.error.as_ref().map(|error| error.to_string());
        (step.state, error.unwrap_or_default())
    }

    /// What Git ignores is in no commit, and all of it goes.
    #[test]
    fn a_yes_that_is_passed_on_is_for_the_files_that_were_there_then() {
        let shop = Shop::seen();
        let ask = |more: &[&str]| {
            let args = [&["--json"], more].concat();
            let out = later(shop.removal(&[&shop.id()], &args)).output();
            out.unwrap()
        };
        let yes = code_in(&ask(&[]));
        assert_eq!(code_in(&ask(&[])), yes);
        // As many files and bytes as before.
        write(&shop.side.join("dist/app.js"), "mine\n");
        let all = shop.all();
        let late = ask(&["--yes", &yes]);
        let fleet::failure::Failure { error, .. } = decode(&late.stdout).unwrap();
        assert_eq!(error.code, ErrorCode::NotApproved);
        same(&shop.all(), &all, "an old yes");
        let rest = shop.rest();
        let done = ask(&["--yes", &code_in(&late)]);
        let done: OperationReport = decode(&done.stdout).unwrap();
        assert_eq!(done.outcome, Outcome::Done);
        shop.is_gone(&rest);
    }

    #[test]
    fn a_review_asks_for_the_same_yes_and_removes_nothing() {
        let shop = Shop::seen();
        let ask = |more: &[&str]| {
            let out = later(shop.removal(&[&shop.id()], more)).output();
            out.unwrap()
        };
        let all = shop.all();
        let (question, yes) = reviewed(&ask(&["--review", "--json"]));
        for part in [text(&shop.side), "THIS CANNOT BE UNDONE"] {
            assert!(question.contains(part), "{part}: {question}");
        }
        assert_eq!(code_in(&ask(&["--json"])), yes);
        for wrong in [
            &["--review"][..],
            &["--review", "--dry-run", "--json"],
            &["--review", "--yes", &yes, "--json"],
            &["--yes", &yes, "--review", "--json"],
        ] {
            assert_eq!(ask(wrong).status.code(), Some(2), "{wrong:?}");
        }
        same(&shop.all(), &all, "a review");

        // What it has now is in no commit, so it has to stay, whatever somebody said before.
        write(&shop.side.join("mine"), "mine\n");
        is_no_question(&ask(&["--review", "--json"]));
        assert_ne!(ask(&["--yes", &yes, "--json"]).status.code(), Some(0));
        assert!(shop.side.join("mine").exists());
        fs::remove_file(shop.side.join("mine")).unwrap();

        let rest = shop.rest();
        let (_, yes) = reviewed(&ask(&["--review", "--json"]));
        let done = ask(&["--yes", &yes, "--json"]);
        let done: OperationReport = decode(&done.stdout).unwrap();
        assert_eq!(done.outcome, Outcome::Done);
        shop.is_gone(&rest);
    }

    /// A project on GitHub, as far as Git knows, with a worktree of which the work is not
    /// merged, and a `gh` that gives this answer.
    struct Hub {
        shop: Shop,
        head: String,
        programs: tempfile::TempDir,
    }

    impl Hub {
        fn new() -> Self {
            let shop = Shop::seen();
            write(&shop.side.join("work"), "nobody wants this\n");
            commit(&shop.side);
            let url = concat!("https://someone:password", "@github.com/shop/web.git");
            git(&shop.main, &["remote", "set-url", "origin", url]);
            let head = git(&shop.side, &["rev-parse", "HEAD"]).trim().to_owned();
            let hub = Self {
                shop,
                head,
                programs: tempfile::tempdir().unwrap(),
            };
            hub.runs(
                "cd \"${0%/*}\"; printf '%s\\n' \"$@\" >> asked; case \"$*\" in\n\
                 */compare/cccc*) cat compare ;;\n*/compare/*) cat within ;;\n\
                 */git/ref/*) cat ref ;;\n*number=*) cat source ;;\n*) cat answer ;;\nesac",
            );
            hub.put("source", &json!({"data": {"repository": null}}));
            hub.has(MERGE);
            hub.says("CLOSED", &hub.head);
            hub
        }

        fn runs(&self, script: &str) {
            let gh = self.programs.path().join("gh");
            fs::write(&gh, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn put(&self, name: &str, answer: &Value) {
            fs::write(self.programs.path().join(name), answer.to_string()).unwrap();
        }

        /// The state of its pull request, and where the branch on GitHub is.
        fn says(&self, state: &str, branch: &str) {
            self.answers(&pull(7, state, &self.head), branch);
        }

        fn answers(&self, pull: &Value, branch: &str) {
            let answer = json!({"data": {"repository": {"nameWithOwner": "shop/web",
                "defaultBranchRef": {"name": "main", "target": {"oid": TIP}},
                "ref": {"target": {"oid": branch}},
                "pullRequests": {"pageInfo": {"hasNextPage": false}, "nodes": [pull]}},
                "search": {"nodes": []}}});
            self.put("answer", &answer);
        }

        /// Up to where the default branch on GitHub has the merge commit.
        fn has(&self, base: &str) {
            self.put("compare", &json!({"base": base}));
        }

        /// A closed pull request 12 that ends with this commit, and a merged one with this text.
        /// GitHub still has the first.
        fn is_part(&self, end: &str, body: &str) {
            let mut source = pull(12, "CLOSED", end);
            let first = json!({"data": {"repository": {"nameWithOwner": "shop/web",
                "defaultBranchRef": {"name": "main", "target": {"oid": TIP}}, "ref": null,
                "pullRequests": {"pageInfo": {"hasNextPage": false}, "nodes": []}},
                "search": {"nodes": [source]}}});
            self.put("answer", &first);
            let mut by = pull(30, "MERGED", TIP);
            by["body"] = json!(body);
            source["commits"] = json!({"nodes": [{"commit": {"oid": self.head}}]});
            source["timelineItems"] = json!({"nodes": [{"source": by}]});
            let source = json!({"data": {"repository": {"pullRequest": source}}});
            self.put("source", &source);
            self.keeps(end, &self.head);
        }

        /// Where the reference of number 12 is, and up to where that has the commit.
        fn keeps(&self, tip: &str, base: &str) {
            self.put("ref", &json!({"name": "refs/pull/12/head", "oid": tip}));
            self.put("within", &json!({"base": base}));
        }

        fn asked(&self) -> String {
            fs::read_to_string(self.programs.path().join("asked")).unwrap_or_default()
        }

        fn command(&self, more: &[&str]) -> Command {
            let more = [more, &["--json"]].concat();
            let mut command = later(self.shop.removal(&[&self.shop.id()], &more));
            command.env("FLEET_STAND_INS", self.programs.path());
            command
        }

        fn table(&self) -> String {
            let mut command = later(self.shop.world.command(&["worktrees"]));
            stdout(&command.output().unwrap())
        }

        fn list(&self, more: &[&str]) -> fleet::model::worktree::Worktree {
            let args = [&["worktrees", "--json"], more].concat();
            let mut command = later(self.shop.world.command(&args));
            command.env("FLEET_STAND_INS", self.programs.path());
            let out = command.output().unwrap();
            let seen: Worktrees = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
            let list = seen.worktrees.as_ref().unwrap().data().unwrap();
            let mut all = list.worktrees.iter();
            all.find(|one| one.id == self.shop.id()).unwrap().clone()
        }
    }

    const INTEGRATED: &str = "--integrated-pull-request";
    const CLOSED: &str = "--closed-pull-request";
    const MERGED: &str = "--merged-pull-request";
    const MERGE: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const TIP: &str = "dddddddddddddddddddddddddddddddddddddddd";

    fn pull(number: u64, state: &str, head: &str) -> Value {
        let merge = (state == "MERGED").then(|| json!({"oid": MERGE}));
        json!({"number": number, "state": state, "headRefOid": head, "isCrossRepository": false,
            "baseRefName": "main", "mergeCommit": merge,
            "repository": {"nameWithOwner": "shop/web"}})
    }

    fn reasons(one: fleet::model::worktree::Worktree) -> Vec<Reason> {
        match one.verdict {
            Verdict::Protected { reasons } => reasons,
            Verdict::Removable => Vec::new(),
        }
    }

    #[test]
    fn a_squash_merge_that_only_github_knows_goes_if_somebody_asks_for_that() {
        let hub = Hub::new();
        hub.says("MERGED", "0123456789012345678901234567890123456789");
        assert_eq!(reasons(hub.list(&["--refresh"])), [Reason::NotMerged]);
        refusal(hub.command(&["--dry-run"]));
        assert_eq!(hub.asked(), "", "GitHub was asked without a reason");
        assert_eq!(reasons(hub.list(&["--refresh", "--pull-requests"])), []);
        // What the list says is no permission, and it is not a closed one.
        for more in [&["--dry-run"][..], &["--dry-run", CLOSED]] {
            assert_eq!(refusal(hub.command(more)).0, ErrorCode::NotPermitted);
        }
        let rest = hub.shop.rest();
        let done = answered(hub.command(&[MERGED]), "yes\n");
        assert!(done.screen.contains("#7") && done.screen.contains(MERGE));
        assert_eq!(report(&done).outcome, Outcome::Done);
        hub.shop.is_gone(&rest);
        let branch = git(&hub.shop.main, &["rev-parse", "side"]);
        assert_eq!(branch.trim(), hub.head);
    }

    #[test]
    fn without_a_merge_commit_in_the_default_branch_it_stays() {
        let hub = Hub::new();
        let good = pull(7, "MERGED", &hub.head);
        let with = |at: &str, new: Value| {
            let mut one = good.clone();
            *one.pointer_mut(at).unwrap() = new;
            one
        };
        let stays = |why: &str| {
            let (code, error) = refusal(hub.command(&["--dry-run", MERGED]));
            assert_eq!(code, ErrorCode::NotPermitted, "{why}: {error}");
        };
        for wrong in [
            with("/state", json!("CLOSED")),
            with("/headRefOid", json!(TIP)),
            with("/baseRefName", json!("next")),
            with("/repository/nameWithOwner", json!("else/web")),
            with("/mergeCommit", json!(null)),
        ] {
            hub.answers(&wrong, &hub.head);
            stays(&wrong.to_string());
        }
        hub.answers(&good, &hub.head);
        hub.has(TIP);
        stays("not reachable");
        hub.has(MERGE);
        // It is no answer to any other reason.
        let mine = hub.shop.side.join(".env");
        write(&mine, "mine\n");
        stays("local file");
        fs::remove_file(mine).unwrap();

        // After the plan GitHub is asked again.
        let terminal = Terminal::start(hub.command(&[MERGED]));
        assert!(terminal.wait());
        hub.has(TIP);
        let all = hub.shop.all();
        terminal.answer("yes\n");
        let (state, error) = ended(&report(&terminal.end()));
        assert_eq!(state, StepState::Blocked, "{error}");
        same(&hub.shop.all(), &all, "blocked");
        hub.has(MERGE);

        // Somebody went on after the merge. That is not in it.
        write(&hub.shop.side.join("work"), "more\n");
        commit(&hub.shop.side);
        stays("newer commit");
    }

    const LIST: &str = "## Integrated pull requests\n\n- #11 Cart\n- #12 Pay\n";

    /// A pull request 12 that went on after this commit, or not, and one that lists it.
    #[test]
    fn work_in_a_bigger_pull_request_goes_only_if_somebody_asks_for_that() {
        let hub = Hub::new();
        for (end, revision) in [(TIP, Revision::Earlier), (&hub.head, Revision::Exact)] {
            hub.is_part(end, LIST);
            let one = hub.list(&["--refresh", "--pull-requests"]);
            let found = one.facts.integration.clone().unwrap();
            assert_eq!((found.source, found.aggregate), (12, 30));
            assert_eq!(found.revision, revision);
            assert_eq!(reasons(one), [Reason::IntegratedPullRequest]);
            let table = hub.table();
            assert!(
                table.contains("Can go with confirmation") && table.contains(INTEGRATED),
                "{table}"
            );
            for more in [
                &["--dry-run"][..],
                &["--dry-run", CLOSED],
                &["--dry-run", MERGED],
            ] {
                assert_eq!(refusal(hub.command(more)).0, ErrorCode::NotPermitted);
            }
            let out = hub.command(&["--dry-run", INTEGRATED]).output().unwrap();
            let plan: Proposal = decode(&out.stdout).unwrap();
            assert!(plan.operation.is_some(), "{:?}", plan.refused);
        }
        // The branch here has another name than the one of the pull request.
        hub.is_part(TIP, LIST);
        let rest = hub.shop.rest();
        let done = answered(hub.command(&[INTEGRATED]), "yes\n");
        for part in [
            "NOT MERGED ITSELF",
            "#12",
            "#30",
            "did not compare",
            MERGE,
            TIP,
        ] {
            assert!(done.screen.contains(part), "{part}: {}", done.screen);
        }
        assert_eq!(report(&done).outcome, Outcome::Done);
        hub.shop.is_gone(&rest);
        let branch = git(&hub.shop.main, &["rev-parse", "side"]);
        assert_eq!(branch.trim(), hub.head);
    }

    #[test]
    fn an_integration_that_is_not_as_planned_any_more_removes_nothing() {
        let hub = Hub::new();
        let went_on = "e".repeat(40);
        let changes: [&dyn Fn(); 6] = [
            // Another list, another default branch, and another commit of the source.
            &|| hub.is_part(TIP, "Follows #12."),
            &|| hub.has(TIP),
            &|| hub.keeps(&went_on, &hub.head),
            &|| hub.keeps(TIP, MERGE),
            // This is a good proof too, and not the one that somebody said yes to.
            &|| hub.is_part(&went_on, LIST),
            &|| hub.runs("exit 4"),
        ];
        for (at, change) in changes.iter().enumerate() {
            hub.is_part(TIP, LIST);
            hub.has(MERGE);
            let terminal = Terminal::start(hub.command(&[INTEGRATED]));
            assert!(terminal.wait(), "{at}");
            change();
            let all = hub.shop.all();
            terminal.answer("yes\n");
            let (state, error) = ended(&report(&terminal.end()));
            assert_eq!(state, StepState::Blocked, "{at}: {error}");
            same(&hub.shop.all(), &all, "blocked");
        }
    }

    #[test]
    fn an_integration_takes_away_no_other_reason() {
        let hub = Hub::new();
        hub.is_part(TIP, LIST);
        let mine = hub.shop.side.join(".env");
        write(&mine, "mine\n");
        let (code, error) = refusal(hub.command(&["--dry-run", INTEGRATED]));
        assert_eq!(code, ErrorCode::NotPermitted);
        assert!(error.contains(".env"), "{error}");
        assert_eq!(hub.asked(), "", "GitHub was asked without a reason");
        hub.list(&["--refresh", "--pull-requests"]);
        let table = hub.table();
        assert!(
            table.contains("Stays") && !table.contains("Can go with confirmation"),
            "{table}"
        );
        fs::remove_file(mine).unwrap();
        // One option at a time.
        for other in [CLOSED, MERGED] {
            let out = hub.command(&["--dry-run", INTEGRATED, other]).output();
            assert_eq!(out.unwrap().status.code(), Some(2));
        }
        // Somebody went on here, and GitHub does not have that.
        write(&hub.shop.side.join("work"), "more\n");
        commit(&hub.shop.side);
        let (code, _) = refusal(hub.command(&["--dry-run", INTEGRATED]));
        assert_eq!(code, ErrorCode::NotPermitted);
        // This one is merged, so it needs no option.
        let shop = Shop::seen();
        let mut command = later(shop.removal(&[&shop.id()], &["--dry-run", INTEGRATED, "--json"]));
        command.env("FLEET_STAND_INS", hub.programs.path());
        assert_eq!(refusal(command).0, ErrorCode::NotPermitted);
    }

    #[test]
    fn work_of_a_closed_pull_request_goes_only_if_somebody_asks_for_that() {
        let hub = Hub::new();
        assert_eq!(reasons(hub.list(&["--refresh"])), [Reason::NotMerged]);
        let (code, error) = refusal(hub.command(&["--dry-run"]));
        assert_eq!(code, ErrorCode::NotPermitted);
        assert!(error.contains("not merged"), "{error}");
        assert_eq!(hub.asked(), "", "GitHub was asked without a reason");

        let refresh = ["--refresh", "--pull-requests"];
        assert_eq!(reasons(hub.list(&refresh)), [Reason::ClosedPullRequest]);
        let table = hub.table();
        assert!(
            table.contains("Can go with confirmation") && table.contains(CLOSED),
            "{table}"
        );
        let asked = hub.asked();
        assert!(asked.contains("owner=shop") && asked.contains("branch=side"));
        assert!(!asked.contains("password"), "{asked}");
        // What the list says is no permission.
        assert_eq!(
            refusal(hub.command(&["--dry-run"])).0,
            ErrorCode::NotPermitted
        );

        let rest = hub.shop.rest();
        let done = answered(hub.command(&[CLOSED]), "yes\n");
        assert!(done.screen.contains("NOT MERGED"), "{}", done.screen);
        assert_eq!(report(&done).outcome, Outcome::Done);
        hub.shop.is_gone(&rest);
        let branch = git(&hub.shop.main, &["rev-parse", "side"]);
        assert_eq!(branch.trim(), hub.head);
    }

    #[test]
    fn without_proof_from_github_it_stays() {
        let hub = Hub::new();
        let all = hub.shop.all();
        for (state, branch) in [
            ("OPEN", &*hub.head),
            ("MERGED", &hub.head),
            ("CLOSED", "0123456789012345678901234567890123456789"),
        ] {
            hub.says(state, branch);
            let (code, error) = refusal(hub.command(&["--dry-run", CLOSED]));
            assert_eq!(code, ErrorCode::NotPermitted, "{state}: {error}");
        }
        for script in ["echo no login >&2; exit 4", "echo '{}'", "true"] {
            hub.runs(script);
            refusal(hub.command(&["--dry-run", CLOSED]));
        }
        fs::remove_file(hub.programs.path().join("gh")).unwrap();
        let (code, _) = refusal(hub.command(&["--dry-run", CLOSED]));
        assert_eq!(code, ErrorCode::NotInstalled);
        same(&hub.shop.all(), &all, "refused");
    }

    #[test]
    fn a_closed_pull_request_takes_away_no_other_reason() {
        let hub = Hub::new();
        write(&hub.shop.side.join(".env"), "mine\n");
        let (code, error) = refusal(hub.command(&["--dry-run", CLOSED]));
        assert_eq!(code, ErrorCode::NotPermitted);
        assert!(error.contains(".env"), "{error}");
        fs::remove_file(hub.shop.side.join(".env")).unwrap();

        // After the plan GitHub is asked again.
        for (state, branch) in [
            ("OPEN", &*hub.head),
            ("CLOSED", "0123456789012345678901234567890123456789"),
        ] {
            hub.says("CLOSED", &hub.head);
            let terminal = Terminal::start(hub.command(&[CLOSED]));
            assert!(terminal.wait());
            hub.says(state, branch);
            let all = hub.shop.all();
            terminal.answer("yes\n");
            let (state, error) = ended(&report(&terminal.end()));
            assert_eq!(state, StepState::Blocked, "{error}");
            same(&hub.shop.all(), &all, "blocked");
        }
        // This one is merged, so it needs another command.
        let shop = Shop::seen();
        let mut command = later(shop.removal(&[&shop.id()], &["--dry-run", CLOSED, "--json"]));
        command.env("FLEET_STAND_INS", hub.programs.path());
        refusal(command);
    }

    /// The owner says what a build writes, and removing checks that again.
    #[test]
    fn a_file_that_the_build_does_not_write_keeps_it_after_the_yes_too() {
        let shop = Shop::seen();
        write(&shop.main.join(".git/info/exclude"), "/out/\n");
        write(&shop.side.join("out/app.js"), "made\n");
        let config = shop.world.path("private/.config/fleet/worktrees.toml");
        let rule = format!(
            "schema = 1\n[[outputs]]\nproject = '{}'\nfolder = 'out'\n\
             from = ['package.json']\nfiles = ['*.js']\n",
            text(&shop.main)
        );
        assert_eq!(refusal(shop.dry_run()).0, ErrorCode::NotPermitted);
        write(&config, &rule);
        for (act, why) in [
            (
                &(|| write(&shop.side.join("out/mine.md"), "")) as &dyn Fn(),
                "out/",
            ),
            (&|| fs::remove_file(&config).unwrap(), "out/"),
            (
                &|| write(&config, "schema = 1\nwhat = 1\n"),
                "worktrees.toml",
            ),
        ] {
            let done = after_the_question(&shop, act);
            let (state, error) = ended(&report(&done));
            assert_eq!(state, StepState::Blocked, "{error}");
            assert!(error.contains(why), "{why}: {error}");
            assert!(shop.side.join("out/app.js").exists());
            let _ = fs::remove_file(shop.side.join("out/mine.md"));
            write(&config, &rule);
        }
        let rest = shop.rest();
        assert_eq!(report(&shop.removed()).outcome, Outcome::Done);
        shop.is_gone(&rest);
    }

    /// They need no yes, but a program can ask for one. Then it is only for what was shown.
    #[test]
    fn a_yes_to_save_or_restore_is_for_the_files_that_were_there_then() {
        let shop = Shop::seen();
        shop.look("worktrees");
        let ask = |args: &[&str], more: &[&str]| {
            let args = [&["worktrees"], args, more, &["--json"]].concat();
            later(shop.world.command(&args)).output().unwrap()
        };
        let is_old = |out: &Output| {
            let fleet::failure::Failure { error, .. } = decode(&out.stdout).unwrap();
            assert_eq!(error.code, ErrorCode::NotApproved);
        };
        let run = |out: &Output| {
            let report: OperationReport = decode(&out.stdout).unwrap();
            assert_eq!(report.outcome, Outcome::Done, "{report:?}");
            report.operation.run
        };
        // Git calls all of `notes` one change.
        let notes = shop.side.join("notes/deep/one");
        write(&notes, "one\n");
        let id = shop.id();
        let save = ["save", id.as_str()];
        let (question, yes) = reviewed(&ask(&save, &["--review"]));
        assert!(question.contains("Fleet can put this back"), "{question}");
        // As many files and bytes as before.
        write(&notes, "two\n");
        is_old(&ask(&save, &["--yes", &yes]));
        assert_eq!(fs::read_to_string(&notes).unwrap(), "two\n");
        let (_, yes) = reviewed(&ask(&save, &["--review"]));
        let backup = run(&ask(&save, &["--yes", &yes]));
        assert!(!notes.exists());
        is_no_question(&ask(&save, &["--review"]));

        let restore = ["restore", backup.as_str()];
        let (question, yes) = reviewed(&ask(&restore, &["--review"]));
        assert!(question.contains(text(&shop.side)), "{question}");
        assert!(!notes.exists());
        // A program can still have it open and write in it.
        let saved = shop.main.join(".git/fleet-saved").join(backup.as_str());
        write(&saved.join("files/notes/deep/one"), "six\n");
        is_old(&ask(&restore, &["--yes", &yes]));
        let (_, yes) = reviewed(&ask(&restore, &["--review"]));
        // The yes to one thing is not one to another.
        let wrong = yes.chars().rev().collect::<String>();
        is_old(&ask(&restore, &["--yes", &wrong]));
        assert!(!notes.exists());
        write(&notes, "mine\n");
        is_no_question(&ask(&restore, &["--review"]));
        assert_ne!(ask(&restore, &["--yes", &yes]).status.code(), Some(0));
        assert_eq!(fs::read_to_string(&notes).unwrap(), "mine\n");
        fs::remove_dir_all(shop.side.join("notes")).unwrap();
        run(&ask(&restore, &["--yes", &yes]));
        assert_eq!(fs::read_to_string(&notes).unwrap(), "six\n");
    }

    /// The backup is in the Git folder that all worktrees share.
    #[test]
    fn a_backup_stays_and_fits_again_after_its_worktree_was_removed() {
        let shop = Shop::seen();
        shop.look("worktrees");
        let run = |args: &[&str]| {
            let out = later(shop.world.command(args)).output().unwrap();
            assert!(out.status.success(), "{args:?}: {out:?}");
            decode::<OperationReport>(&out.stdout).unwrap()
        };
        write(&shop.side.join("work"), "more work\n");
        write(&shop.side.join("notes/a"), "notes\n");
        fs::remove_file(shop.side.join("package.json")).unwrap();
        let mine = |path: &str| fs::read(shop.side.join(path)).ok();
        let paths = ["work", "notes/a", "package.json", "deep/er/one"];
        let before = paths.map(mine);
        // It stays as long as it has this.
        assert_ne!(
            later(shop.dry_run()).output().unwrap().status.code(),
            Some(0)
        );
        assert!(shop.side.exists());
        let id = shop.id();
        let saved = run(&["worktrees", "save", id.as_str(), "--json"]);
        let backup = saved.course.unwrap().run;
        let folder = shop.main.join(".git/fleet-saved").join(backup.as_str());
        assert!(folder.join("files/notes/a").exists());
        assert_ne!(paths.map(mine), before);
        let changed = Some(SinceState::Changed);
        assert_eq!(shop.mark(&shop.world, &[]), changed);

        let rest = shop.rest();
        let (state, why) = ended(&report(&shop.removed()));
        assert_eq!(state, StepState::Done, "{why}");
        shop.is_gone(&rest);
        git(
            &shop.main,
            &["worktree", "add", "--quiet", text(&shop.side), "side"],
        );
        let restored = run(&["worktrees", "restore", backup.as_str(), "--json"]);
        assert_eq!(restored.outcome, Outcome::Done);
        assert_eq!(paths.map(mine), before);
        // It is there again, and nobody measured it since.
        assert_eq!(shop.mark(&shop.world, &[]), changed);
    }

    #[test]
    fn it_removes_what_was_named_and_nothing_around_it() {
        let shop = Shop::seen();
        // Programs that the repository names. Not one of them may start.
        let hooks = shop.world.path("hooks");
        for hook in ["post-checkout", "reference-transaction", "monitor"] {
            let ran = format!("#!/bin/sh\ntouch {}\n", text(&shop.world.path("ran")));
            write(&hooks.join(hook), &ran);
            chmod(&hooks.join(hook), 0o755);
        }
        git(&shop.main, &["config", "core.hooksPath", text(&hooks)]);
        let monitor = hooks.join("monitor");
        git(&shop.main, &["config", "core.fsmonitor", text(&monitor)]);
        for event in ["post-index-change", "reference-transaction"] {
            let key = |last: &str| format!("hook.a={event}.{last}");
            let touch = format!("touch '{}'; :", text(&shop.world.path("ran")));
            git(&shop.main, &["config", &key("command"), &touch]);
            git(&shop.main, &["config", &key("event"), event]);
        }
        let head = git(&shop.main, &["rev-parse", "side"]);
        let (all, rest) = (shop.all(), shop.rest());

        let out = shop.dry_run().output().unwrap();
        let plan: Proposal = decode(&out.stdout).unwrap();
        let plan = plan.operation.unwrap().body;
        assert_eq!(plan.recovery, Recovery::Irreversible);
        let [Task::RemoveWorktree(task)] = &plan.steps[..] else {
            panic!("{plan:?}")
        };
        assert_eq!((&task.path[..], &task.head), (text(&shop.side), &head));
        assert_eq!(task.branch.as_deref(), Some("side"));
        assert_eq!((task.files, task.folders), (12, 7));
        let shown = later(shop.removal(&[&shop.id()], &["--dry-run"]));
        let shown = stdout(&{ shown }.output().unwrap());
        for part in [
            "CANNOT BE UNDONE",
            text(&shop.side),
            &shop.id().to_string(),
            "\"shop\"",
            "\"side\". It stays",
            &head,
            "in 12 files and 7 folders",
            "at least",
            "extra attributes",
            "What Git keeps for this worktree alone",
            "another user",
            "Nothing was changed.",
        ] {
            assert!(shown.contains(part), "{part}: {shown}");
        }
        same(&shop.all(), &all, "dry run");

        // Anything but the whole word changes nothing, and a program cannot say it.
        for answer in ["\n", "y\n", "YES!\n", "no\n"] {
            let done = answered(shop.command(), answer);
            assert_ne!(done.exit, Some(0), "{answer:?}");
        }
        let out = shop.command().output().unwrap();
        let expected = ErrorCode::ApprovalRequired.exit_code();
        assert_eq!(out.status.code(), Some(expected.into()));
        same(&shop.all(), &all, "no yes");

        let done = shop.removed();
        assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
        shop.is_gone(&rest);
        assert_eq!(git(&shop.main, &["rev-parse", "side"]), head);
        for setting in ["core.hooksPath", "core.fsmonitor"] {
            git(&shop.main, &["config", "--unset", setting]);
        }
        for event in ["post-index-change", "reference-transaction"] {
            let section = format!("hook.a={event}");
            git(&shop.main, &["config", "--remove-section", &section]);
        }
        let rest = shop.rest();
        let checked = ask(&shop.main, &["fsck", "--full", "--strict"]);
        assert!(checked.status.success(), "{checked:?}");
        assert_eq!(git(&shop.main, &["stash", "list"]).lines().count(), 1);

        // It is not in the list any more, and a new one can come there.
        assert_eq!(refusal(shop.command()).0, ErrorCode::MissingFile);
        let again = ["worktree", "add", "--quiet", text(&shop.side), "side"];
        git(&shop.main, &again);
        assert_eq!(
            fs::read_to_string(shop.side.join("work")).unwrap(),
            "work\n"
        );
        assert_eq!(report(&shop.removed()).outcome, Outcome::Done);
        shop.is_gone(&rest);
    }

    #[test]
    fn two_go_in_one_operation_and_what_has_to_stay_does_not_hold_them_up() {
        let shop = Shop::seen();
        let third = shop.world.path("third");
        shop.add("third", &third);
        // Some package managers keep a file once, and give it a name in each project.
        let shared = "node_modules/x/index.js";
        fs::create_dir_all(third.join("node_modules/x")).unwrap();
        fs::hard_link(shop.side.join(shared), third.join(shared)).unwrap();
        fs::hard_link(shop.side.join(shared), shop.world.path("store")).unwrap();
        shop.look("worktrees");
        let ids = [text(&shop.side), text(&third), text(&shop.main)].map(CheckoutId::of);
        let other = CheckoutId::of(text(&shop.world.path("other")));
        let ids = [&ids[0], &ids[1], &ids[2], &other];
        let out = later(shop.removal(&ids, &["--json"])).output().unwrap();
        let plan: Proposal = decode(&out.stdout).unwrap();
        assert_eq!(plan.refused.len(), 2, "{plan:?}");
        assert!(plan.refused[1].error.to_string().contains("untracked"));
        let done = answered(later(shop.removal(&ids[..2], &["--json"])), "yes\n");
        assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
        assert!(!shop.side.exists() && !third.exists());
        assert!(shop.world.path("other/new").exists());
        assert_eq!(fs::read(shop.world.path("store")).unwrap(), b"made\n");
    }

    #[test]
    fn two_that_share_a_file_with_nobody_else_go_one_after_the_other() {
        let shop = Shop::seen();
        let third = shop.world.path("third");
        shop.add("third", &third);
        let shared = "node_modules/x/index.js";
        fs::create_dir_all(third.join("node_modules/x")).unwrap();
        fs::hard_link(shop.side.join(shared), third.join(shared)).unwrap();
        shop.look("worktrees");
        let ids = [&shop.side, &third].map(|path| CheckoutId::of(text(path)));
        let both = [&ids[0], &ids[1]];
        let done = answered(later(shop.removal(&both, &["--json"])), "yes\n");
        let told = report(&done);
        assert_eq!(told.outcome, Outcome::Partly, "{}", done.text());
        assert!(done.text().contains("changed since"), "{}", done.text());
        assert!(!shop.side.exists());
        assert_eq!(fs::read(third.join(shared)).unwrap(), b"made\n");
        assert_eq!(git(&third, &["status", "--porcelain"]), "");
        let done = answered(later(shop.removal(&both[1..], &["--json"])), "yes\n");
        assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
        assert!(!third.exists());
    }

    /// Stops when it is dropped.
    struct Program(Child);

    impl Drop for Program {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    type Guard = Option<Box<dyn Any>>;
    /// What somebody does, with its name and a part of the reason that it gives. That can
    /// differ between the systems, with `|` in between.
    type Act = (&'static str, &'static str, fn(&Shop) -> Guard);

    fn swap(shop: &Shop, make: impl FnOnce(&Path)) -> Guard {
        let aside = shop.world.path("aside");
        fs::rename(&shop.side, &aside).unwrap();
        make(&aside);
        None
    }

    fn put(shop: &Shop, name: &str) -> Guard {
        write(&shop.side.join(name), "alice made this just now");
        None
    }

    fn does(shop: &Shop, args: &[&str]) -> Guard {
        git(&shop.side, args);
        None
    }

    const BEFORE: [Act; 23] = [
        ("commit", "merged", |shop| {
            put(shop, "work");
            commit(&shop.side);
            None
        }),
        ("empty commit", "commit", |shop| {
            let empty = ["commit", "--quiet", "--allow-empty", "--message", "x"];
            does(shop, &empty)
        }),
        ("branch", "branch", |shop| {
            does(shop, &["checkout", "--quiet", "-b", "new"])
        }),
        ("detached", "branch", |shop| {
            does(shop, &["checkout", "--quiet", "--detach"])
        }),
        ("moved head", "commit", |shop| {
            does(shop, &["reset", "--quiet", "--hard", "HEAD~1"])
        }),
        ("there and back", "Git did something", |shop| {
            does(shop, &["reset", "--quiet", "--hard", "HEAD~1"]);
            does(shop, &["reset", "--quiet", "--hard", "HEAD@{1}"])
        }),
        ("own reference", "Git did something", |shop| {
            does(shop, &["update-ref", "refs/worktree/keep", "HEAD"])
        }),
        ("changed", "uncommitted", |shop| put(shop, "work")),
        ("untracked", "untracked", |shop| put(shop, "new")),
        ("local file", ".env", |shop| put(shop, ".env")),
        ("local file below", "dist/server/.env", |shop| {
            put(shop, "dist/server/.env")
        }),
        ("made file", "something in it changed", |shop| {
            put(shop, "node_modules/x/more.js")
        }),
        ("edited made file", "something in it changed", |shop| {
            put(shop, "dist/app.js")
        }),
        ("program", "in use", |shop| {
            let mut sleep = Command::new("/bin/sleep");
            let sleep = sleep.arg("600").current_dir(&shop.side);
            let sleep = sleep.stdin(Stdio::null()).stdout(Stdio::null());
            Some(Box::new(Program(sleep.spawn().unwrap())))
        }),
        ("task", "task", |shop| {
            let mut app = App::new(&shop.world);
            app.task("a", Some(&shop.side), "null", "null");
            app.does("insert into orchestration_v2_projection_runs values ('a', 'running');");
            Some(Box::new(app))
        }),
        ("lock", "locked", |shop| {
            does(shop, &["worktree", "lock", "."])
        }),
        ("copy", "another folder|something else is there", |shop| {
            swap(shop, |aside| {
                let mut copy = Command::new("/bin/cp");
                let copy = copy.arg("-Rp").args([aside, &shop.side]).status();
                assert!(copy.unwrap().success());
            })
        }),
        ("link", "link|something else is there", |shop| {
            swap(shop, |aside| symlink(aside, &shop.side).unwrap())
        }),
        ("moved", "moved to another place|deleted or moved", |shop| {
            swap(shop, |_| {})
        }),
        // On ext4 it can have the number of the old one, and then it has no `.git`.
        ("other", "something else is there|does not exist", |shop| {
            fs::remove_dir_all(&shop.side).unwrap();
            put(shop, "work")
        }),
        // On ext4 it can have the number of the old one.
        (
            "new worktree",
            "something else is there|another worktree",
            |shop| {
                does(shop, &["worktree", "remove", "--force", "."]);
                git(
                    &shop.main,
                    &["worktree", "add", "--quiet", text(&shop.side), "side"],
                );
                None
            },
        ),
        ("gone", "Git still knows it", |shop| {
            fs::remove_dir_all(&shop.side).unwrap();
            None
        }),
        ("disk", "disk", |shop| {
            let place = shop.side.join("node_modules/y");
            Some(Box::new(Image::new(&shop.world, &place)))
        }),
    ];

    /// Does this between the question and the answer.
    fn after_the_question(shop: &Shop, act: impl FnOnce()) -> Done {
        let terminal = Terminal::start(shop.command());
        assert!(terminal.wait());
        act();
        terminal.answer("yes\n");
        terminal.end()
    }

    /// Does this at the point with this name, the time with this number that it comes
    /// there. `None` if it does not come there as often.
    fn at_point(shop: &Shop, name: &str, at: usize, act: impl FnOnce()) -> Option<Done> {
        let pause = [("FLEET_PAUSE_AT", "1-".to_owned())];
        let terminal = quickly(shop.command(), &pause);
        let (mut act, mut reached) = (Some(act), 0);
        while let Some(now) = terminal.pause() {
            reached += usize::from(now == name);
            if reached == at
                && let Some(act) = act.take()
            {
                act();
            }
            terminal.answer("\n");
        }
        let done = terminal.end();
        if act.is_some() {
            // Such as a refusal, because the computer was too busy to tell what runs.
            println!("{name} {at} was not reached: {}", done.text());
        }
        act.is_none().then_some(done)
    }

    /// Does each of these, and nothing of the worktree may go.
    fn all_stays(is_judged: bool) {
        // These two leave nothing in it, so only the verdict sees them.
        let is_seen = |name| !is_judged || !["program", "task"].contains(&name);
        let work: Vec<_> = (0..BEFORE.len())
            .filter(|&act| is_seen(BEFORE[act].0))
            .collect();
        each(&work, |&act| {
            let ((name, why, act), shop) = (BEFORE[act], Shop::seen());
            let (mut all, mut guard) = (None, None);
            let act = || {
                guard = act(&shop);
                all = Some(shop.all());
            };
            let done = match is_judged {
                true => at_point(&shop, "a worktree is judged", 1, act).unwrap(),
                false => after_the_question(&shop, act),
            };
            let (state, error) = ended(&report(&done));
            println!("{name}: {state:?} {error}");
            assert_eq!(state, StepState::Blocked, "{name}: {error}");
            assert_ne!(done.exit, Some(0));
            same(&shop.all(), &all.unwrap(), name);
            let is_told = why.split('|').any(|why| error.contains(why));
            assert!(is_judged || is_told, "{name}: {error}");
            drop(guard);
        });
    }

    #[test]
    fn whatever_happens_before_the_yes_keeps_all_of_it() {
        all_stays(false);
    }

    /// The verdict was that it can go, because it had read that place already.
    #[test]
    fn whatever_happens_while_fleet_judges_keeps_all_of_it() {
        all_stays(true);
    }

    const NEW: &[u8] = b"alice made this just now";

    /// Everything that somebody made during the deletion.
    fn news(shop: &Shop) -> usize {
        shop.all().values().filter(|one| one.2 == NEW).count()
    }

    fn edit(shop: &Shop, name: &str) -> Guard {
        match shop.side.join(name).exists() {
            true => put(shop, name),
            false => None,
        }
    }

    /// Like [`does`], in what Git keeps for it, also if its folder is gone.
    fn does_there(shop: &Shop, args: &[&str]) -> Guard {
        git(&shop.own(), args);
        None
    }

    type During = (&'static str, fn(&Shop) -> Guard);

    const DURING: [During; 11] = [
        ("new", |shop| put(shop, "new")),
        ("new below", |shop| {
            // Its folder can be gone already.
            let _ = fs::write(shop.side.join("dist/new"), NEW);
            None
        }),
        ("edited", |shop| edit(shop, "work")),
        ("edited made file", |shop| edit(shop, "node_modules/y/a")),
        ("replaced", |shop| {
            let _ = fs::rename(shop.side.join("a"), shop.world.path("aside"));
            put(shop, "a")
        }),
        ("commit", |shop| {
            let empty = ["commit", "--quiet", "--allow-empty", "--message", "x"];
            does(shop, &empty)
        }),
        ("commit without a branch", |shop| {
            does(shop, &["checkout", "--quiet", "--detach"]);
            let empty = ["commit", "--quiet", "--allow-empty", "--message", "x"];
            does(shop, &empty)
        }),
        ("commit in a reference of its own", |shop| {
            let made = git(&shop.own(), &["commit-tree", "HEAD^{tree}", "-m", "x"]);
            does_there(shop, &["update-ref", "refs/worktree/keep", &made])
        }),
        ("lock", |shop| does(shop, &["worktree", "lock", "."])),
        ("moved", |shop| swap(shop, |_| {})),
        ("replaced folder", |shop| {
            swap(shop, |_| drop(put(shop, "work")))
        }),
    ];

    /// How the points are called where it can be stopped, from the first one that this
    /// is about.
    fn points(from: &str) -> Vec<(usize, String)> {
        static ALL: std::sync::OnceLock<Vec<(usize, String)>> = std::sync::OnceLock::new();
        let all = ALL.get_or_init(|| {
            let shop = Shop::seen();
            let terminal = quickly(shop.command(), &[("FLEET_PAUSE_AT", "1-".to_owned())]);
            let mut names = Vec::new();
            while let Some(name) = terminal.pause() {
                names.push(name);
                terminal.answer("\n");
            }
            assert_eq!(report(&terminal.end()).outcome, Outcome::Done);
            names
                .into_iter()
                .zip(1..)
                .map(|(name, at)| (at, name))
                .collect()
        });
        all.iter()
            .skip_while(|(_, name)| name != from)
            .cloned()
            .collect()
    }

    /// How often it comes at that point before the folder is gone.
    fn in_the_folder() -> usize {
        let all = points("a worktree is judged");
        let in_it = all.iter().take_while(|(_, name)| name != FORGETTING);
        in_it.filter(|(_, name)| name == DELETING).count()
    }

    /// Each point from when the folder is gone, as [`at_point`] wants it.
    fn after_the_folder() -> Vec<(String, usize)> {
        let (all, before) = (points(FORGETTING), in_the_folder());
        let at = |(index, (_, name)): (usize, (usize, String))| match name == DELETING {
            // The first one is that the folder is gone.
            true => (name, before + index),
            false => (name, 1),
        };
        let last = all
            .iter()
            .position(|(_, name)| name == "after Git forgot a worktree");
        let all = all.into_iter().take(last.unwrap() + 1);
        all.enumerate().map(at).collect()
    }

    /// Does what Fleet says, and after that everything of the commit has to be there
    /// that nobody changed.
    fn bring_back(at: &Path) {
        // It ends with an error if it left a file alone that is not as in the commit.
        ask(at, &["checkout-index", "-a", "-q"]);
        let gone = git(at, &["ls-files", "--deleted"]);
        assert_eq!(gone, "");
    }

    #[test]
    fn what_somebody_does_during_the_deletion_is_never_lost() {
        let count = in_the_folder();
        let numbers = [1, count / 3, 2 * count / 3, count];
        let work: Vec<_> = (0..DURING.len())
            .flat_map(|act| numbers.map(|at| (act, at)))
            .collect();
        each(&work, |&(act, at)| {
            let ((name, act), shop) = (DURING[act], Shop::seen());
            let name = format!("{name} {at}");
            let rest = shop.world.path("outside");
            let (outside, own) = (kept(&rest, &[]), shop.own());
            let (mut made, mut head) = (0, String::new());
            // All that Git keeps for it alone.
            let kept_there = || git(&own, &["for-each-ref", "refs/worktree"]);
            let mut references = String::new();
            let done = at_point(&shop, DELETING, at, || {
                act(&shop);
                made = news(&shop);
                head = git(&own, &["rev-parse", "HEAD"]);
                references = kept_there();
            });
            let (state, error) = ended(&report(&done.unwrap()));
            println!("{name}: {state:?} {error}");
            same(&kept(&rest, &[]), &outside, &name);
            assert_eq!(news(&shop), made, "{name}");
            if state == StepState::Done {
                // It came too late to change anything.
                assert!(name.starts_with("edited") || name.starts_with("new below"));
                assert!(made == 0 && !shop.side.exists() && !own.exists(), "{name}");
                return;
            }
            assert_eq!(state, StepState::Failed, "{name}: {error}");
            assert!(error.contains("so Fleet stopped") || error.contains("So Fleet stopped"));
            // Git still knows it, also a commit that only this worktree has.
            assert_eq!(git(&own, &["rev-parse", "HEAD"]), head, "{name}");
            assert_eq!(kept_there(), references, "{name}");
            let aside = shop.world.path("aside");
            let is_moved = aside.is_dir();
            assert_eq!(
                error.contains("Somebody moved it"),
                is_moved,
                "{name}: {error}"
            );
            let place = if is_moved { &aside } else { &shop.side };
            if error.contains("checkout-index") {
                bring_back(place);
                assert_eq!(news(&shop), made, "{name}");
            } else if place.exists() {
                assert!(error.contains("'.git' is gone"), "{error}");
                assert!(!place.join(".git").exists());
            } else {
                assert!(error.contains("Git still knows it"), "{name}: {error}");
            }
        });
    }

    /// Of a step that failed, and of which somebody did the rest. Later, Linux cannot tell
    /// whether the folder was deleted.
    const DONE_LATER: StepState = match cfg!(target_os = "macos") {
        true => StepState::Done,
        false => StepState::Failed,
    };

    fn reconciled(shop: &Shop) -> OperationReport {
        let plans = shop.world.store().list("operations/plans").unwrap();
        let run = plans[0].strip_suffix(".json").unwrap();
        let args = ["reconcile", run, "--json"];
        let out = later(shop.world.command(&args)).output().unwrap();
        decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"))
    }

    /// The others are as before, or Fleet says how to put that right.
    fn others_are_told(shop: &Shop) {
        let list = git(&shop.main, &["worktree", "list", "--porcelain"]);
        assert!(list.contains(text(&shop.world.path("other"))), "{list}");
        let is_half = !shop.own().join("gitdir").exists();
        assert_eq!(list.contains(text(&shop.side)), !is_half, "{list}");
        let told = later(shop.world.command(&["worktrees", "--refresh", "--json"]));
        let told = stdout(&{ told }.output().unwrap());
        assert_eq!(told.contains("worktree prune -n"), is_half, "{told}");
        let would = ask(&shop.main, &["worktree", "prune", "-n"]);
        let would = String::from_utf8(would.stderr).unwrap();
        assert_eq!(would.lines().count(), 1, "{would}");
    }

    #[test]
    fn after_a_crash_at_any_point_fleet_says_what_is_true_and_helps() {
        let mut points = points("before a step of an operation");
        // Some of all the files are enough.
        let gone = points
            .iter()
            .position(|(_, name)| name == FORGETTING)
            .unwrap();
        let gone = points[gone].0;
        points.retain(|(at, name)| name != DELETING || at % 3 == 0 || *at > gone);
        let halfway = std::sync::atomic::AtomicUsize::new(0);
        each(&points, |(at, name)| {
            let shop = Shop::seen();
            shop.look("worktrees");
            let (rest, side) = (shop.rest(), kept(&shop.side, &[]));
            let kill = [("FLEET_CRASH_AT", at.to_string())];
            let done = quickly(shop.command(), &kill).end();
            assert!(done.signal.is_some(), "{at} {name}: {}", done.text());
            same(&shop.rest(), &rest, name);
            // It never says more than what was written down before the crash.
            let mark = shop.mark(&shop.world, &[]);
            let is_whole = shop.side.exists() && kept(&shop.side, &[]) == side;
            assert!(mark.is_some() || is_whole, "{at} {name}");
            if mark == Some(SinceState::Gone) {
                assert!(!shop.side.exists() && !shop.own().exists(), "{name}");
            }

            let (state, error) = ended(&reconciled(&shop));
            println!("{at} {name}: {state:?} {error}");
            let expected = match state {
                StepState::Done => Some(SinceState::Gone),
                StepState::Waiting => None,
                _ => Some(SinceState::Unknown),
            };
            assert_eq!(shop.mark(&shop.world, &[]), expected, "{at} {name}");
            same(&shop.rest(), &rest, name);
            match state {
                StepState::Done => shop.is_gone(&rest),
                StepState::Waiting => assert!(is_whole, "{at} {name}"),
                StepState::Failed => {
                    assert!(
                        error.contains("Fleet was stopped while it did this"),
                        "{error}"
                    );
                    halfway.fetch_add(usize::from(!is_whole), std::sync::atomic::Ordering::Relaxed);
                }
                // Linux cannot tell whether it was moved.
                StepState::Unknown if cfg!(target_os = "linux") => {
                    assert!(error.contains("deleted or moved"), "{error}");
                    shop.is_gone(&rest);
                }
                other => panic!("{at} {name}: {other:?} {error}"),
            }
            if error.contains("checkout-index") {
                bring_back(&shop.side);
                assert_eq!(git(&shop.side, &["status", "--porcelain"]), "");
            } else if error.contains("Git still knows it") {
                assert!(!shop.side.exists());
                assert!(!error.contains("worktree remove"), "{error}");
                others_are_told(&shop);
                git(&shop.main, &["worktree", "prune"]);
            } else if state == StepState::Failed {
                panic!("{at} {name}: {error}");
            }
            if shop.side.exists() {
                assert_eq!(report(&shop.removed()).outcome, Outcome::Done);
            }
            shop.is_gone(&rest);
        });
        assert!(halfway.into_inner() > 4);
    }

    /// The last thing that goes is the folder, and by then it is empty.
    #[test]
    fn what_fleet_says_about_a_folder_without_its_git_file_is_true() {
        let shop = Shop::seen();
        let rest = shop.rest();
        let count = in_the_folder();
        let new = || drop(put(&shop, "new"));
        let done = at_point(&shop, DELETING, count, new).unwrap();
        let (_, error) = ended(&report(&done));
        assert!(error.contains("'.git' is gone"), "{error}");
        assert_eq!(fs::read(shop.side.join("new")).unwrap(), NEW);
        fs::remove_dir_all(&shop.side).unwrap();
        git(&shop.main, &["worktree", "prune"]);
        shop.is_gone(&rest);
    }

    /// Somebody can put it back from a backup, at the worst moment.
    #[test]
    fn a_folder_that_comes_back_at_the_same_path_stays_and_is_told() {
        each(&after_the_folder(), |(name, at)| {
            let shop = Shop::seen();
            let own = shop.own();
            let mut back = Kept::new();
            let done = at_point(&shop, name, *at, || {
                put(&shop, ".env");
                let git_file = format!("gitdir: {}\n", text(&own));
                write(&shop.side.join(".git"), &git_file);
                back = kept(&shop.side, &[]);
            });
            let (state, error) = ended(&report(&done.unwrap()));
            println!("{name} {at}: {state:?} {error}");
            assert_eq!(state, StepState::Failed, "{name} {at}: {error}");
            assert!(error.contains("something is at that path again"), "{error}");
            assert!(!error.contains("git worktree"), "{error}");
            assert_eq!(error.contains("Git forgot it"), !own.exists(), "{error}");
            same(&kept(&shop.side, &[]), &back, name);
        });
    }

    #[test]
    fn what_git_does_at_the_same_time_is_not_lost() {
        type Does = (&'static str, fn(&Shop));
        let all: [Does; 4] = [
            ("prune", |shop| {
                git(&shop.main, &["worktree", "prune"]);
            }),
            ("add", |shop| shop.add("third", &shop.world.path("third"))),
            ("gc", |shop| drop(git(&shop.main, &["gc", "--quiet"]))),
            ("repair", |shop| {
                let other = shop.world.path("other");
                git(&shop.main, &["worktree", "repair", text(&other)]);
            }),
        ];
        let mut points = after_the_folder();
        // Every other one of so many files is enough.
        let count = points.len();
        points = points.into_iter().step_by(2).collect();
        assert!(count > 8);
        let work: Vec<_> = (0..all.len())
            .flat_map(|act| (0..points.len()).map(move |at| (act, at)))
            .collect();
        each(&work, |&(act, at)| {
            let ((what, act), shop) = (all[act], Shop::seen());
            let (point, number) = &points[at];
            let head = git(&shop.main, &["rev-parse", "side"]);
            let done = at_point(&shop, point, *number, || act(&shop)).unwrap();
            let (state, error) = ended(&report(&done));
            println!("{what} {point} {number}: {state:?} {error}");
            if state != StepState::Done {
                // Git can have changed what it keeps there.
                assert_eq!((what, state), ("gc", StepState::Failed), "{error}");
                assert!(error.contains("'git worktree prune'"), "{error}");
                git(&shop.main, &["worktree", "prune"]);
            }
            assert!(!shop.side.exists() && !shop.own().exists());
            assert_eq!(git(&shop.main, &["rev-parse", "side"]), head);
            let checked = ask(&shop.main, &["fsck", "--full"]);
            assert!(checked.status.success(), "{checked:?}");
            let others = git(&shop.main, &["worktree", "list"]).lines().count();
            assert_eq!(others, if what == "add" { 3 } else { 2 });
            assert_eq!(
                fs::read(shop.world.path("other/new")).unwrap(),
                b"not merged\n"
            );
            if what == "add" {
                assert_eq!(git(&shop.world.path("third"), &["status", "--short"]), "");
            }
        });
    }

    /// Git does not see that these are two folders.
    #[test]
    fn another_worktree_of_which_only_the_capitals_differ_stays() {
        let shop = Shop::new();
        let disk = shop.world.path("private/disk");
        fs::create_dir(&disk).unwrap();
        let _image = match cfg!(target_os = "macos") {
            true => Image::of_kind(&shop.world, &disk, "Case-sensitive APFS"),
            false => Image::new(&shop.world, &disk),
        };
        let [first, second] = ["pay", "Pay"].map(|name| disk.join(name));
        shop.add("pay", &first);
        shop.add("other-pay", &disk.join("made"));
        fs::rename(disk.join("made"), &second).unwrap();
        git(&shop.main, &["worktree", "repair", text(&second)]);
        write(&second.join(".env"), "password");
        shop.look("projects");
        shop.look("worktrees");
        let before = kept(&second, &[]);
        let id = CheckoutId::of(text(&first));
        let done = answered(later(shop.removal(&[&id], &["--json"])), "yes\n");
        assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
        assert!(!first.exists());
        same(&kept(&second, &[]), &before, "the other one");
        assert_eq!(
            git(&second, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "other-pay"
        );
    }

    /// Git makes one character of a letter and its accent if somebody names the path, and
    /// then it does not find a worktree of which its own notes have two.
    #[test]
    fn a_path_with_an_accent_can_go() {
        let world = World::new();
        let main = world.path("private/Projects/shop");
        let side = world.path("cafe\u{301}/side");
        fs::create_dir_all(&side).unwrap();
        let shop = Shop::at(world, main, side);
        let there = format!("{}/.git\n", text(&shop.side));
        write(&shop.own().join("gitdir"), &there);
        shop.look("projects");
        let rest = shop.rest();
        let done = shop.removed();
        assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
        shop.is_gone(&rest);
    }

    #[test]
    fn it_is_only_done_if_git_knows_nothing_at_that_path() {
        // Such as after a copy of the worktree and `git worktree repair` in it.
        let shop = Shop::seen();
        let copy = shop.own().with_file_name("copy");
        let done = at_point(&shop, "after Git forgot a worktree", 1, || {
            fs::create_dir(&copy).unwrap();
            let there = format!("{}/.git\n", text(&shop.side));
            write(&copy.join("gitdir"), &there);
            write(&copy.join("commondir"), "../..\n");
            let head = git(&shop.main, &["rev-parse", "side"]);
            write(&copy.join("HEAD"), &format!("{head}\n"));
        });
        let (state, error) = ended(&report(&done.unwrap()));
        assert_eq!(state, StepState::Failed, "{error}");
        assert!(error.contains("Git still knows it"), "{error}");
        git(&shop.main, &["worktree", "prune"]);
        assert_eq!(ended(&reconciled(&shop)).0, DONE_LATER);
    }

    #[test]
    fn the_advice_for_a_locked_worktree_works() {
        let shop = Shop::seen();
        let last = in_the_folder();
        let lock = || write(&shop.own().join("locked"), "");
        let done = at_point(&shop, DELETING, last, lock);
        let (state, error) = ended(&report(&done.unwrap()));
        assert_eq!(state, StepState::Failed, "{error}");
        assert!(error.contains("'git worktree unlock'"), "{error}");
        assert!(!shop.side.exists() && shop.own().exists());
        git(&shop.main, &["worktree", "unlock", text(&shop.side)]);
        git(&shop.main, &["worktree", "prune"]);
        assert!(!shop.own().exists());
        assert_eq!(ended(&reconciled(&shop)).0, DONE_LATER);
    }

    #[test]
    fn what_the_whole_repository_needs_never_goes_with_it() {
        let shop = Shop::seen();
        let objects = shop.main.join(".git/objects");
        fs::rename(&objects, shop.own().join("objects")).unwrap();
        symlink(shop.own().join("objects"), &objects).unwrap();
        let all = shop.all();
        let (code, error) = refusal(shop.command());
        assert_eq!(code, ErrorCode::UnsafePath, "{error}");
        assert!(error.contains("the whole repository needs"), "{error}");
        same(&shop.all(), &all, "objects");
    }

    #[test]
    fn a_folder_that_was_gone_before_is_not_for_this() {
        let shop = Shop::seen();
        fs::remove_dir_all(&shop.side).unwrap();
        let all = shop.all();
        let (code, error) = refusal(shop.command());
        assert_eq!(code, ErrorCode::MissingFile, "{error}");
        assert!(error.contains("'git worktree prune -n'"), "{error}");
        same(&shop.all(), &all, "gone");
    }

    /// A shell that sees only what is in this folder, and works in `at` there. It can also
    /// have a view of its own of what is mounted.
    #[cfg(target_os = "linux")]
    fn jailed(jail: &Path, at: &str, has_own_view: bool) -> impl Drop {
        use std::io::{BufRead as _, BufReader};

        struct Jailed(Child);

        impl Drop for Jailed {
            fn drop(&mut self) {
                // It reads until there is no more.
                drop(self.0.stdin.take());
                assert!(self.0.wait().unwrap().success());
            }
        }

        let libraries = Command::new("/usr/bin/ldd").arg("/usr/bin/dash").output();
        let libraries = String::from_utf8(libraries.unwrap().stdout).unwrap();
        let libraries = libraries.split_whitespace();
        for file in libraries
            .filter(|part| part.starts_with('/'))
            .chain(["/usr/bin/dash"])
        {
            let to = jail.join(&file[1..]);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            // An earlier one can still run it.
            if !to.exists() {
                fs::copy(file, to).unwrap();
            }
        }
        let own = fs::metadata(jail).unwrap();
        let user = format!("--userspec={}:{}", own.uid(), own.gid());
        let script = "cd \"$1\" && echo in && read -r end; exit 0";
        let view = ["/usr/bin/unshare", "--mount"];
        let mut command = Command::new("/usr/bin/sudo");
        command.arg("-n").args(view.iter().filter(|_| has_own_view));
        // The older and the newer Ubuntu have this in another folder.
        command.args(["chroot", &user, text(jail)]);
        command.args(["/usr/bin/dash", "-c", script, "-", at]);
        let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut program = command.spawn().unwrap();
        let mut told = String::new();
        let mut out = BufReader::new(program.stdout.take().unwrap());
        out.read_line(&mut told).unwrap();
        assert_eq!(told, "in\n");
        Jailed(program)
    }

    #[cfg(target_os = "linux")]
    fn is_unknown(command: Command) {
        let (code, error) = refusal(command);
        assert_eq!(code, ErrorCode::NotPermitted, "{error}");
        assert!(error.contains("activity unknown"), "{error}");
    }

    /// Then a program can be in the worktree that Fleet does not know of.
    #[cfg(target_os = "linux")]
    #[test]
    fn without_a_list_of_all_programs_it_stays() {
        let shop = Shop::seen();
        let own = fs::metadata(&shop.side).unwrap();
        let hidden = "mount -t proc -o hidepid=2 proc /proc";
        for (kind, before) in [
            (&["--mount", "--pid", "--fork", "--mount-proc"][..], "true"),
            (&["--mount"], hidden),
        ] {
            let fleet = shop.command();
            let script = format!("{before} && exec setpriv \"$@\"");
            let mut command = Command::new("/usr/bin/sudo");
            command.args(["-n", "/usr/bin/unshare"]).args(kind);
            command.args(["/bin/sh", "-c", &script, "-"]);
            command.arg(format!("--reuid={}", own.uid()));
            command.arg(format!("--regid={}", own.gid()));
            command.args(["--clear-groups", "/usr/bin/env", "-i"]);
            for (name, value) in fleet.get_envs() {
                let mut variable = name.to_owned();
                variable.push("=");
                variable.push(value.unwrap_or_default());
                command.arg(variable);
            }
            command.arg(fleet.get_program()).args(fleet.get_args());
            is_unknown(command);
        }
        assert_eq!(report(&shop.removed()).outcome, Outcome::Done);
    }

    /// A program can be in it by a path that the worktree does not have.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_program_that_sees_the_folder_at_another_place_is_in_it_too() {
        let shop = Shop::seen();
        let place = shop.world.path("place");
        fs::create_dir(&place).unwrap();
        let is_busy = |how: &str| {
            let (code, error) = refusal(shop.command());
            assert_eq!(code, ErrorCode::Busy, "{how}: {error}");
            assert!(error.contains("in use"), "{how}: {error}");
        };
        let sleep = |command: &mut Command| {
            let command = command.stdin(Stdio::null()).stdout(Stdio::null());
            Program(command.spawn().unwrap())
        };

        let bind = Image::bind(shop.side.parent().unwrap(), &place);
        let within = place.join(shop.side.file_name().unwrap());
        let program = sleep(
            Command::new("/usr/bin/sleep")
                .arg("600")
                .current_dir(within),
        );
        is_busy("bind");
        drop(program);

        // A thread that went there alone.
        let ((there, is_there), (end, has_ended)) = (channel::<()>(), channel::<()>());
        let side = shop.side.clone();
        let thread = std::thread::spawn(move || {
            // SAFETY: it gives only this thread a folder of its own, and shares no memory less.
            #[allow(unsafe_code)]
            unsafe { rustix::thread::unshare_unsafe(rustix::thread::UnshareFlags::FS) }.unwrap();
            std::env::set_current_dir(side).unwrap();
            there.send(()).unwrap();
            let _ = has_ended.recv();
        });
        is_there.recv().unwrap();
        is_busy("thread");
        drop(end);
        thread.join().unwrap();

        // One that cannot leave a folder, with an earlier one that hides nothing of this.
        let jail = shop.world.path("jail");
        let work = jail.join("work");
        fs::create_dir_all(&work).unwrap();
        let earlier = jailed(&jail, "/", false);
        let program = sleep(
            Command::new("/usr/bin/sleep")
                .arg("600")
                .current_dir(place.join(shop.side.file_name().unwrap())),
        );
        is_busy("bind, after a program in a jail");
        drop(program);
        drop(bind);
        let bind = Image::bind(shop.side.parent().unwrap(), &work);
        let within = Path::new("/work").join(shop.side.file_name().unwrap());
        let program = jailed(&jail, text(&within), false);
        is_busy("jail");
        drop((program, earlier));

        // In a view of its own, Fleet cannot translate where that is.
        let program = jailed(&jail, text(&within), true);
        is_unknown(shop.command());
        drop(program);
        // Nor if that place is gone for everybody else.
        let program = jailed(&jail, text(&within), false);
        bind.hide();
        is_unknown(shop.command());
        drop(program);

        // Only this program has something mounted there.
        let script = "mount --bind \"$1\" \"$2\" && cd \"$2\" && echo $$ > \"$3\" && \
                      exec setpriv --reuid \"$4\" --regid \"$5\" --clear-groups sleep 600";
        let own = fs::metadata(&shop.side).unwrap();
        let ids = [own.uid(), own.gid()].map(|id| id.to_string());
        let told = shop.world.path("private/told");
        let mut command = Command::new("/usr/bin/sudo");
        command.args([
            "-n",
            "/usr/bin/unshare",
            "--mount",
            "/bin/sh",
            "-c",
            script,
            "-",
        ]);
        command.args([&shop.side, &place, &told]).args(&ids);
        let program = sleep(&mut command);
        let mut number = String::new();
        while !number.ends_with('\n') {
            std::thread::sleep(std::time::Duration::from_millis(20));
            number = fs::read_to_string(&told).unwrap_or_default();
        }
        let is_sleep = || fs::read_to_string(format!("/proc/{}/comm", number.trim()));
        while is_sleep().unwrap() != "sleep\n" {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(fs::read_dir(&place).unwrap().count(), 0);
        is_busy("another view");
        let mut stop = Command::new("/bin/kill");
        assert!(stop.arg(number.trim()).status().unwrap().success());
        drop(program);
        fs::remove_file(told).unwrap();

        // The parts of a browser see nothing of a disk with worktrees. They keep none.
        let rest = shop.rest();
        let sandbox = shop.world.path("sandbox");
        fs::create_dir(&sandbox).unwrap();
        let empty = Image::of_kind(&shop.world, &sandbox, "tmpfs");
        let program = jailed(&sandbox, "/", true);
        assert_eq!(report(&shop.removed()).outcome, Outcome::Done);
        drop(program);
        drop(empty);
        fs::remove_dir(&sandbox).unwrap();
        shop.is_gone(&rest);
    }

    #[test]
    fn a_project_on_another_disk_behind_a_link_works_the_same() {
        let world = World::new();
        let disk = world.path("private/disk");
        fs::create_dir(&disk).unwrap();
        let image = Image::new(&world, &disk);
        fs::create_dir(disk.join("code")).unwrap();
        symlink(disk.join("code"), world.path("private/Projects")).unwrap();
        let main = world.path("private/Projects/shop");
        let shop = Shop::at(world, main, disk.join("side"));
        shop.look("projects");
        let rest = shop.rest();

        // It is killed in the middle, and then its disk goes.
        let points = points("a worktree is judged");
        let kill = [("FLEET_CRASH_AT", points[8].0.to_string())];
        let done = quickly(shop.command(), &kill).end();
        assert!(done.signal.is_some());
        drop(image);
        let (state, error) = ended(&reconciled(&shop));
        assert_eq!(state, StepState::Unknown, "{error}");
        assert!(error.contains("not connected now"), "{error}");
        let _image = Image::attach(&shop.world, &disk);
        let (state, error) = ended(&reconciled(&shop));
        assert_eq!(state, StepState::Failed, "{error}");
        assert!(error.contains("git checkout-index"), "{error}");
        let now = error.split("What was wrong before").next().unwrap();
        assert!(!now.contains("not connected"), "{error}");
        bring_back(&shop.side);
        let done = shop.removed();
        assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
        shop.is_gone(&rest);
    }

    #[test]
    fn another_computer_removes_its_own_worktree_if_its_owner_allows_that() {
        let mut two = Two::new();
        two.pair();
        two.serve(&[("FLEET_DAYS_LATER", "3".to_owned())]);
        let world = std::mem::replace(&mut two.laptop, World::new());
        let (main, side) = (world.path("private/Projects/shop"), world.path("side"));
        let shop = Shop::at(world, main, side);
        shop.look("projects");
        shop.look("worktrees");
        let (all, rest) = (shop.all(), shop.rest());
        let id = shop.id().to_string();
        let mark = || shop.mark(&two.desk, &["--target", "laptop"]);
        let args = ["worktrees", "remove", &id, "--target", "laptop", "--json"];
        let ask = || later(two.desk.command(&args));

        let out = ask().output().unwrap();
        let expected = ErrorCode::ApprovalRequired.exit_code();
        assert_eq!(out.status.code(), Some(expected.into()), "{out:?}");
        // An older pairing does not allow it.
        let file = shop.world.root().join("pairing.json");
        let pairing = fs::read_to_string(&file).unwrap();
        let older = pairing.replace(r#","remove-worktrees""#, "");
        assert_ne!(pairing, older);
        fs::write(&file, older).unwrap();
        let done = answered(ask(), "yes\n");
        assert_eq!(done.error(), ErrorCode::NotPermitted);
        same(&shop.all(), &all, "not allowed");
        fs::write(&file, pairing).unwrap();
        assert_eq!(mark(), None);

        let done = answered(ask(), "yes\n");
        assert_eq!(report(&done).outcome, Outcome::Done, "{}", done.text());
        shop.is_gone(&rest);
        assert_eq!(mark(), Some(SinceState::Gone));
    }

    /// A file that is some days old, so that Git has no reason to read it again.
    fn old(shop: &Shop, name: &str, text: &str) {
        let path = shop.side.join(name);
        write(&path, text);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(9 * 86_400);
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(old).unwrap();
    }

    /// A program that reads what is in a file and gives something else to Git.
    fn filter(shop: &Shop, name: &str, script: &str) {
        let program = shop.world.path("filter");
        write(&program, &format!("#!/bin/sh\n{script}\n"));
        chmod(&program, 0o755);
        let key = format!("filter.{name}.clean");
        git(&shop.main, &["config", &key, text(&program)]);
    }

    /// What the worktree has is merged, and it has what was merged.
    fn merge(shop: &Shop, last: impl FnOnce(&Path)) {
        commit(&shop.side);
        let origin = shop.world.path("origin");
        git(&origin, &["pull", "--quiet", text(&shop.side), "side"]);
        last(&origin);
        git(&shop.main, &["fetch", "--quiet"]);
        git(
            &shop.side,
            &["merge", "--quiet", "--ff-only", "origin/main"],
        );
        assert_eq!(git(&shop.side, &["status", "--porcelain"]), "");
    }

    const LFS: &str = "cat > \"$0.in\"\nprintf 'version https://git-lfs.github.com/spec/v1\\noid \
                       sha256:%s\\nsize %s\\n' $(shasum -a 256 < \"$0.in\" | cut -c1-64) $(wc -c < \
                       \"$0.in\")";

    /// Makes something that Git says nothing about, and the file that Fleet then names.
    type Silent = (&'static str, Option<&'static str>, fn(&Shop));

    const SILENT: [Silent; 6] = [
        ("a filter that is gone", Some("conf"), |shop| {
            filter(shop, "strip", "sed 's/=.*/=/'");
            write(&shop.side.join(".gitattributes"), "conf filter=strip\n");
            old(shop, "conf", "password=secret\n");
            merge(shop, |origin| {
                fs::remove_file(origin.join(".gitattributes")).unwrap();
                commit(origin);
            });
        }),
        ("large file", None, |shop| {
            filter(shop, "lfs", LFS);
            write(&shop.side.join(".gitattributes"), "*.bin filter=lfs\n");
            old(shop, "in/large.bin", "large\n");
            old(shop, "in/a b.bin", "more\n");
            merge(shop, |_| {});
            let kept = git(&shop.side, &["cat-file", "blob", "HEAD:in/large.bin"]);
            assert!(kept.ends_with("size 6"), "{kept}");
        }),
        ("other large file", Some("in/large.bin"), |shop| {
            filter(shop, "lfs", LFS);
            write(&shop.side.join(".gitattributes"), "*.bin filter=lfs\n");
            old(shop, "in/large.bin", "large\n");
            merge(shop, |_| {});
            // Git gets to know the new file, and that nothing in it changed.
            let kept = git(&shop.side, &["cat-file", "blob", "HEAD:in/large.bin"]);
            filter(
                shop,
                "lfs",
                &format!("cat > /dev/null\ncat << 'E'\n{kept}\nE"),
            );
            old(shop, "in/large.bin", "LARGE\n");
            git(&shop.side, &["add", "in/large.bin"]);
        }),
        ("large file without its rule", Some("large.bin"), |shop| {
            filter(shop, "lfs", LFS);
            write(&shop.side.join(".gitattributes"), "*.bin filter=lfs\n");
            old(shop, "large.bin", "large\n");
            merge(shop, |origin| {
                fs::remove_file(origin.join(".gitattributes")).unwrap();
                commit(origin);
            });
        }),
        ("line endings", None, |shop| {
            git(&shop.main, &["config", "core.autocrlf", "true"]);
            // With this Git puts a part of an index in the repository.
            git(&shop.main, &["config", "core.splitIndex", "true"]);
            for name in ["a", "work"] {
                fs::remove_file(shop.side.join(name)).unwrap();
                git(&shop.side, &["checkout", "--quiet", "--", name]);
            }
            assert_eq!(fs::read(shop.side.join("a")).unwrap(), b"a\r\n");
        }),
        ("a part of the files", None, |shop| {
            let part = ["sparse-checkout", "set", "--no-cone", "/*", "!/deep"];
            git(&shop.side, &part);
            assert!(!shop.side.join("deep").exists());
        }),
    ];

    #[test]
    fn every_file_is_compared_with_what_the_commit_really_has() {
        let work: Vec<_> = (0..SILENT.len()).collect();
        each(&work, |&number| {
            let ((name, named, make), shop) = (SILENT[number], Shop::seen());
            make(&shop);
            assert_eq!(git(&shop.side, &["status", "--porcelain"]), "", "{name}");
            let all = shop.all();
            match named {
                Some(file) => {
                    let (code, error) = refusal(shop.command());
                    println!("{name}: {error}");
                    assert_eq!(code, ErrorCode::NotPermitted, "{name}");
                    assert!(error.contains("Git does not have what is in"), "{error}");
                    assert!(error.contains(&format!("{file:?}")), "{name}: {error}");
                }
                None => {
                    let out = shop.dry_run().output().unwrap();
                    let plan: Proposal = decode(&out.stdout).unwrap();
                    assert!(plan.operation.is_some(), "{name}: {plan:?}");
                }
            }
            // Git wrote only in a folder of Fleet, and that is gone. One index has at most
            // one of these.
            let own = fs::read_dir(shop.own()).unwrap().flatten();
            let parts = own.filter(|one| one.file_name().to_string_lossy().starts_with("shared"));
            assert_eq!(parts.count(), usize::from(name == "line endings"));
            same(&shop.all(), &all, name);
            assert!(!shop.world.root().join("scratch-0").exists());
        });
    }
}
