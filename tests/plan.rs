#[allow(dead_code)]
mod support;

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use fleet::config::{Checked, ChosenBy, Location, Report, load};
use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::explain::{Explanation, Now};
use fleet::measure::clock;
use fleet::model::*;
use fleet::plan::{Answer, Outcome, owner_path, read_identity, read_plan};
use fleet::store::{Journal, STORE_LOCK, Store};
use support::Scratch;

const SKILL: &str = "example/format-note";
const PLAN: [&str; 5] = [
    "plan",
    "--target",
    "desk",
    "--select",
    "skill:example/format-note",
];
const EXPLAIN: [&str; 3] = ["explain", "desk", "skill:example/format-note"];

/// A configuration, its sources, a skills folder and a state folder. The skill
/// `format-note` requires `other`.
struct World {
    scratch: Scratch,
}

impl World {
    /// Nothing is installed and there is no state folder.
    fn new() -> Self {
        let world = Self {
            scratch: Scratch(tempfile::tempdir().unwrap()),
        };
        fs::create_dir(world.path("skills")).unwrap();
        fs::create_dir(world.path("private")).unwrap();
        world.pin("1.0.0");
        world.configure(&[]);
        world
    }

    /// Without links, because the temporary folder of macOS is behind one.
    fn path(&self, below: &str) -> PathBuf {
        self.scratch.path().canonicalize().unwrap().join(below)
    }

    fn root(&self) -> PathBuf {
        self.path("private/fleet")
    }

    fn store(&self) -> Store {
        Store::open(&self.root()).unwrap()
    }

    fn skill(&self, name: &str) -> PathBuf {
        self.path("skills").join(name)
    }

    /// Writes the configuration with some parts replaced.
    fn configure(&self, changes: &[(&str, &str)]) {
        let mut text = format!(
            "schema = 1\nowner = \"alice\"\n\n[targets.desk]\nplatform = \"{}\"\n\
             transport = \"local\"\nprofiles = [\"work\"]\n\n[targets.desk.products.codex]\n\
             skills = \"{}\"\n\n[profiles.work]\nskills = [\"{SKILL}\"]\n",
            fleet::version::platform(),
            self.path("skills").display()
        );
        for (from, to) in changes {
            assert!(text.contains(from), "{from}");
            text = text.replace(from, to);
        }
        fs::write(self.path("fleet.toml"), text).unwrap();
    }

    /// Pins both packages with contents that differ for each version.
    fn pin(&self, version: &str) {
        self.pin_each(version, version);
    }

    fn pin_each(&self, version: &str, other: &str) {
        let mut lock = "schema = 1\n".to_owned();
        for (name, version, requires) in [
            ("format-note", version, "\"example/other\""),
            ("other", other, ""),
        ] {
            lock += &format!(
                "\n[[package]]\nname = \"example/{name}\"\nkind = \"skill\"\n\
                 version = \"{version}\"\nlicense = \"MIT\"\nsource = \"src/{name}\"\n\
                 requires = [{requires}]\n"
            );
            let folder = self.path("src").join(name);
            fs::create_dir_all(folder.join("scripts")).unwrap();
            for (path, executable) in [("scripts/run.sh", true), ("SKILL.md", false)] {
                let contents = format!("{name} {version} {path}\n");
                fs::write(folder.join(path), &contents).unwrap();
                lock += &format!(
                    "[[package.files]]\npath = \"{path}\"\nsha256 = \"{}\"\nsize = {}\n\
                     executable = {executable}\n",
                    Digest::of(contents.as_bytes()).hex(),
                    contents.len()
                );
            }
        }
        fs::write(self.path("fleet.lock"), lock).unwrap();
    }

    fn checked(&self) -> Checked {
        load(&Location {
            path: self.path("fleet.toml").to_str().unwrap().into(),
            chosen_by: ChosenBy::Option,
        })
    }

    fn package(&self, name: &str) -> Package {
        let desired = self.checked().desired.expect("no problems");
        desired.packages[&format!("example/{name}").parse().unwrap()].clone()
    }

    fn record(&self, name: &str) -> OwnerRecord {
        OwnerRecord {
            path: self.skill(name).to_str().unwrap().into(),
            owner: "alice".parse().unwrap(),
            target: identity().target(),
            run: RunId::from_random([9; 16]),
            package: self.package(name),
        }
    }

    fn write_record(&self, record: &OwnerRecord, name: &str) {
        let path = owner_path(self.skill(name).to_str().unwrap());
        let bytes = encode(record).unwrap();
        self.store().replace(&path, &bytes).unwrap();
    }

    fn release(&self, name: &str) -> PathBuf {
        let releases = self.root().join("releases");
        releases.join(self.package(name).tree.hex())
    }

    /// Leaves everything as an earlier run would: a release, a link and a
    /// record, for this installation.
    fn install(&self, name: &str) {
        let store = self.store();
        if read_identity(&store).unwrap().is_none() {
            let bytes = encode(&identity()).unwrap();
            store.create("identity.json", &bytes).unwrap();
        }
        self.build(name);
        self.write_record(&self.record(name), name);
        let _ = fs::remove_file(self.skill(name));
        symlink(self.release(name), self.skill(name)).unwrap();
    }

    fn build(&self, name: &str) {
        let (store, package) = (self.store(), self.package(name));
        store.import_package(&self.path(""), &package).unwrap();
        let run = RunId::from_random([9; 16]);
        let lock = store.lock(STORE_LOCK).unwrap();
        store
            .build_release(&lock, &run, &package.tree, &package.files)
            .unwrap();
        store.remove_staging(&lock, &run).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.path("private"))
            .env("FLEET_HOME", self.root())
            .env("FLEET_CONFIG", self.path("fleet.toml"))
            .current_dir("/");
        command
    }

    fn fleet(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Text and JSON, which have to agree about the exit code.
    fn both(&self, args: &[&str]) -> (String, Output) {
        let text = self.fleet(args);
        let json = self.fleet(&[args, &["--json"]].concat());
        assert_eq!(text.status.code(), json.status.code());
        (stdout(&text) + &stderr(&text), json)
    }

    fn outcome(&self) -> Outcome {
        let out = self.fleet(&[&PLAN[..], &["--json"]].concat());
        let answer: Answer = decode(&out.stdout).unwrap_or_else(|e| panic!("{e} {out:?}"));
        answer.outcome
    }

    fn planned(&self) -> Plan {
        match self.outcome() {
            Outcome::Planned(plan) => *plan,
            other => panic!("{other:?}"),
        }
    }

    fn explanation(&self) -> Explanation {
        let out = self.fleet(&[&EXPLAIN[..], &["--json"]].concat());
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        decode(&out.stdout).unwrap()
    }

    fn plan(&self, run: &RunId) -> Result<Option<Plan>, ErrorCode> {
        let store = self.store();
        let identity = read_identity(&store).unwrap().unwrap();
        read_plan(&store, run, &identity, clock()).map_err(|e| e.code)
    }

    fn plans(&self) -> Vec<Plan> {
        let store = self.store();
        let names = store.list("plans").unwrap();
        let ids = names.iter().map(|name| name.trim_end_matches(".json"));
        ids.map(|id| self.plan(&id.parse().unwrap()).unwrap().unwrap())
            .collect()
    }

    /// The error code of a command that failed.
    fn error(&self, args: &[&str]) -> (ErrorCode, Option<i32>) {
        let (_, out) = self.both(args);
        let error: Error = decode(&out.stdout).unwrap();
        (error.code, out.status.code())
    }

    /// Everything that no command may ever change.
    fn untouched(&self) -> Vec<String> {
        let mut all = snapshot(&self.path("skills"));
        for own in ["src", "fleet.toml", "fleet.lock"] {
            all.extend(snapshot(&self.path(own)));
        }
        all
    }

    fn state(&self) -> Vec<String> {
        match self.root().exists() {
            true => snapshot(&self.root()),
            false => Vec::new(),
        }
    }
}

fn identity() -> Identity {
    Identity {
        target: "desk".parse().unwrap(),
        owner: "alice".parse().unwrap(),
        instance: InstanceId::from_random([7; 16]),
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

/// Every path with its contents or link, type, permissions and modification
/// time.
fn snapshot(path: &Path) -> Vec<String> {
    let stat = fs::symlink_metadata(path).unwrap();
    let (mut below, mut contents) = (Vec::new(), Vec::new());
    if stat.is_symlink() {
        contents = fs::read_link(path)
            .unwrap()
            .into_os_string()
            .into_encoded_bytes();
    } else if stat.is_file() {
        // An inaccessible file is part of some tests.
        contents = fs::read(path).unwrap_or_default();
    } else if stat.is_dir() {
        for entry in fs::read_dir(path).into_iter().flatten() {
            below.extend(snapshot(&entry.unwrap().path()));
        }
    }
    let (mode, time, nanos) = (stat.mode(), stat.mtime(), stat.mtime_nsec());
    below.push(format!("{path:?} {mode:o} {time}.{nanos} {contents:?}"));
    below.sort();
    below
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Changes a read-only folder, as another program of the user could.
fn force(folder: &Path, change: impl FnOnce()) {
    chmod(folder, 0o755);
    change();
    chmod(folder, 0o555);
}

/// What a plan has to say.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Expect {
    Planned,
    Unchanged,
    Refused(ErrorCode),
}

/// Runs both commands as text and as JSON. Checks the answer, that nothing
/// outside the state folder changes, and that nothing is stored but a plan.
fn check(case: &str, world: &World, expect: Expect) {
    let (before, state) = (world.untouched(), world.state());

    let (explained, out) = world.both(&EXPLAIN);
    assert_eq!(out.status.code(), Some(0), "{case}: {explained}");
    let explanation: Explanation = decode(&out.stdout).unwrap();
    assert_eq!(world.state(), state, "{case}: explain wrote something");

    let (text, out) = world.both(&PLAN);
    let answer: Answer = decode(&out.stdout).unwrap_or_else(|e| panic!("{case}: {e} {text}"));
    let (found, exit) = match &answer.outcome {
        Outcome::Planned(_) => (Expect::Planned, 0),
        Outcome::Unchanged(_) => (Expect::Unchanged, 0),
        Outcome::Refused(refusals) => {
            assert!(text.contains(&refusals[0].reason.to_string()), "{text}");
            (Expect::Refused(refusals[0].reason.code), 5)
        }
    };
    assert_eq!(found, expect, "{case}: {text}");
    assert_eq!(out.status.code(), Some(exit), "{case}");
    match found {
        Expect::Planned => assert_eq!(world.plans().len(), 2, "{case}"),
        _ => assert_eq!(world.state(), state, "{case}: plan stored something"),
    }
    // Both commands give the same reason.
    if let Expect::Refused(code) = expect {
        let product = &explanation.products[0];
        let why = match (&product.now, &product.blocked) {
            (Now::Refused(why), _) | (_, Some(why)) => why,
            _ => panic!("{case}: {explained}"),
        };
        assert_eq!(why.code, code, "{case}");
        assert!(explained.contains(&why.to_string()), "{case}: {explained}");
    }
    assert_eq!(world.untouched(), before, "{case}: something changed");
}

type ChangeIdentity = fn(&mut Identity);
type Case = (&'static str, Expect, fn(&World));

fn check_all(cases: &[Case], prepare: impl Fn(&World) + Sync) {
    let check_one = |(case, expect, change): &Case| {
        let world = World::new();
        prepare(&world);
        change(&world);
        check(case, &world, *expect);
    };
    // Most time goes to waiting for the disk.
    std::thread::scope(|threads| {
        for part in cases.chunks(cases.len().div_ceil(4)) {
            threads.spawn(|| part.iter().for_each(check_one));
        }
    });
}

#[test]
fn whatever_is_not_provably_ours_is_refused_and_left_alone() {
    use ErrorCode::*;
    use Expect::*;
    let cases: [Case; 26] = [
        ("ours and right", Unchanged, |_| {}),
        ("ours and older", Planned, |w| w.pin("2.0.0")),
        ("absent", Planned, |w| {
            fs::remove_file(w.skill("format-note")).unwrap()
        }),
        ("a file", Refused(NotManaged), |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            fs::write(w.skill("format-note"), "mine").unwrap();
        }),
        ("a folder", Refused(NotManaged), |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            fs::create_dir(w.skill("format-note")).unwrap();
        }),
        ("a socket", Refused(NotManaged), |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            // A path to a socket can only be short.
            std::env::set_current_dir(w.path("skills")).unwrap();
            std::os::unix::net::UnixListener::bind("format-note").unwrap();
        }),
        ("a foreign link", Refused(NotManaged), |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            symlink(w.path("src/format-note"), w.skill("format-note")).unwrap();
        }),
        (
            "a foreign link that leads nowhere",
            Refused(NotManaged),
            |w| {
                fs::remove_file(w.skill("format-note")).unwrap();
                symlink("nowhere", w.skill("format-note")).unwrap();
            },
        ),
        ("another spelling of our link", Refused(NotManaged), |w| {
            fs::remove_file(w.skill("format-note")).unwrap();
            let release = w.release("format-note");
            let spelled = format!("{}/", release.display());
            symlink(spelled, w.skill("format-note")).unwrap();
        }),
        ("no record", Refused(NotManaged), |w| {
            let path = owner_path(w.skill("format-note").to_str().unwrap());
            fs::remove_file(w.root().join(path)).unwrap();
        }),
        ("a damaged record", Refused(UnexpectedSchema), |w| {
            let path = owner_path(w.skill("format-note").to_str().unwrap());
            w.store().replace(&path, b"{}").unwrap();
        }),
        ("another owner", Refused(ForeignOwner), |w| {
            let owner = "bob".parse().unwrap();
            let record = w.record("format-note");
            w.write_record(&OwnerRecord { owner, ..record }, "format-note");
        }),
        ("another installation", Refused(ForeignOwner), |w| {
            let mut record = w.record("format-note");
            record.target.instance = InstanceId::from_random([8; 16]);
            w.write_record(&record, "format-note");
        }),
        ("a record of another path", Refused(NotManaged), |w| {
            let mut record = w.record("format-note");
            record.path += "x";
            w.write_record(&record, "format-note");
        }),
        ("a record of another tree", Refused(NotManaged), |w| {
            let mut record = w.record("format-note");
            record.package = w.package("other");
            w.write_record(&record, "format-note");
        }),
        ("a record of another skill", Refused(NotManaged), |w| {
            let mut record = w.record("format-note");
            record.package.name = "example/other".parse().unwrap();
            w.write_record(&record, "format-note");
        }),
        ("a changed file", Refused(ModifiedRelease), |w| {
            let file = w.release("format-note").join("SKILL.md");
            chmod(&file, 0o644);
            fs::write(&file, "mine").unwrap();
            chmod(&file, 0o444);
        }),
        ("a missing file", Refused(ModifiedRelease), |w| {
            let folder = w.release("format-note");
            force(&folder, || {
                fs::remove_file(folder.join("SKILL.md")).unwrap()
            });
        }),
        ("an extra file", Refused(ModifiedRelease), |w| {
            let folder = w.release("format-note");
            force(&folder, || fs::write(folder.join("extra"), "").unwrap());
        }),
        ("a release that is gone", Refused(MissingRelease), |w| {
            let folder = w.release("format-note");
            // Not every macOS renames a folder that is read-only.
            chmod(&folder, 0o755);
            fs::rename(folder, w.root().join("releases/gone")).unwrap();
        }),
        // The version that would replace ours is there, but edited.
        ("a changed new release", Refused(ModifiedRelease), |w| {
            w.pin("2.0.0");
            w.build("format-note");
            let folder = w.release("format-note");
            force(&folder, || fs::write(folder.join("extra"), "").unwrap());
        }),
        // How a killed build leaves it. The next build finishes it.
        ("an unfinished new release", Planned, |w| {
            w.pin("2.0.0");
            w.build("format-note");
            chmod(&w.release("format-note"), 0o700);
        }),
        // The next build would refuse all of these.
        (
            "an unfinished and changed one",
            Refused(ModifiedRelease),
            |w| {
                w.pin("2.0.0");
                w.build("format-note");
                let folder = w.release("format-note");
                chmod(&folder, 0o700);
                fs::write(folder.join("extra"), "").unwrap();
            },
        ),
        (
            "an unfinished folder in it",
            Refused(ModifiedRelease),
            |w| {
                w.pin("2.0.0");
                w.build("format-note");
                chmod(&w.release("format-note").join("scripts"), 0o700);
            },
        ),
        ("a writable new release", Refused(ModifiedRelease), |w| {
            w.pin("2.0.0");
            w.build("format-note");
            chmod(&w.release("format-note"), 0o755);
        }),
        ("a link as the new release", Refused(UnsafeStorage), |w| {
            w.pin("2.0.0");
            symlink(w.path("src"), w.release("format-note")).unwrap();
        }),
    ];
    check_all(&cases, |world| {
        world.install("other");
        world.install("format-note");
    });
}

#[test]
fn a_skills_folder_that_cannot_be_used_is_refused() {
    use ErrorCode::*;
    use Expect::*;
    let cases: [Case; 9] = [
        ("empty", Planned, |_| {}),
        ("missing", Refused(MissingFile), |w| {
            w.configure(&[("/skills\"", "/none\"")])
        }),
        ("a file", Refused(InvalidValue), |w| {
            w.configure(&[("/skills\"", "/fleet.lock\"")])
        }),
        ("a link", Refused(UnsafePath), |w| {
            symlink(w.path("skills"), w.path("link")).unwrap();
            w.configure(&[("/skills\"", "/link\"")]);
        }),
        ("not readable", Refused(Unreadable), |w| {
            chmod(&w.path("skills"), 0o000)
        }),
        ("not writable", Refused(NotPermitted), |w| {
            chmod(&w.path("skills"), 0o555)
        }),
        ("of another user", Refused(NotPermitted), |w| {
            // Everybody may write in it, so only its owner is wrong.
            let other = Path::new("/var/tmp").canonicalize().unwrap();
            w.configure(&[(w.path("skills").to_str().unwrap(), other.to_str().unwrap())])
        }),
        ("in the state folder", Refused(UnsafePath), |w| {
            drop(w.store());
            fs::create_dir(w.root().join("skills")).unwrap();
            w.configure(&[("/skills\"", "/private/fleet/skills\"")]);
        }),
        // The state folder does not exist yet, but this is where it would be.
        ("above the state folder", Refused(UnsafePath), |w| {
            w.configure(&[("/skills\"", "/private\"")])
        }),
    ];
    check_all(&cases, |_| {});
}

/// On macOS every folder of the user has a second path without any link.
#[cfg(target_os = "macos")]
#[test]
fn another_path_to_the_state_folder_does_not_help() {
    for below in ["private/fleet/skills", "private"] {
        let world = World::new();
        drop(world.store());
        fs::create_dir_all(world.path(below)).unwrap();
        // The folder is also below the place where its disk is mounted.
        let mut df = Command::new("/bin/df");
        let found = stdout(&df.arg("-P").arg(world.path(below)).output().unwrap());
        let mounted = found.split_whitespace().last().unwrap();
        let other = format!("{mounted}{}", world.path(below).display());
        assert!(mounted != "/" && Path::new(&other).is_dir(), "{other}");
        world.configure(&[(world.path("skills").to_str().unwrap(), &other)]);
        check(below, &world, Expect::Refused(ErrorCode::UnsafePath));
    }
}

#[test]
fn every_reason_is_listed_and_one_stops_the_whole_plan() {
    let world = World::new();
    fs::write(world.skill("other"), "mine").unwrap();
    symlink("else\u{1b}[2J", world.skill("format-note")).unwrap();
    let Outcome::Refused(refusals) = world.outcome() else {
        panic!("not refused");
    };
    let paths: Vec<_> = refusals.iter().map(|r| r.path.as_str()).collect();
    let expected = ["other", "format-note"].map(|name| world.skill(name));
    assert_eq!(
        paths,
        expected.each_ref().map(|path| path.to_str().unwrap())
    );

    let (text, _) = world.both(&PLAN);
    let expected = format!(
        "Configuration: {:?}\n\
         example/format-note cannot be installed for codex on desk:\n  \
         {:?}\n    not-managed: a file that Fleet did not make is in the way\n  \
         {:?}\n    not-managed: a link that Fleet did not make leads to \"else\\u{{1b}}[2J\"\n\
         Nothing was changed and no plan was stored.\n",
        world.path("fleet.toml"),
        world.skill("other"),
        world.skill("format-note")
    );
    assert_eq!(text, expected);
    assert!(!world.root().exists());
}

#[test]
fn the_plan_says_exactly_what_would_change() {
    let world = World::new();
    world.install("other");
    world.install("format-note");
    let old = world.package("format-note");
    world.pin("2.0.0");
    let new = world.package("format-note");
    fs::remove_file(world.skill("other")).unwrap();

    let plan = world.planned();
    let body = &plan.body;
    // The required package comes first.
    let [other, note] = &body.changes[..] else {
        panic!("{:?}", body.changes);
    };
    let added = (Some("other"), None, Some(world.package("other").tree));
    let replaced = (Some("format-note"), Some(&old.tree), Some(&new.tree));
    let parts = |c: &LinkChange| (c.before.clone(), c.after.clone());
    assert_eq!(Some(other.name.as_str()), added.0);
    assert_eq!(parts(other), (added.1, added.2));
    assert_eq!(Some(note.name.as_str()), replaced.0);
    assert_eq!(parts(note), (replaced.1.cloned(), replaced.2.cloned()));

    let stat = fs::metadata(world.path("skills")).unwrap();
    assert_eq!(body.folder.path, world.path("skills").to_str().unwrap());
    assert_eq!(
        (body.folder.device, body.folder.inode),
        (stat.dev(), stat.ino())
    );
    assert_eq!(Path::new(&body.releases), world.root().join("releases"));
    assert_eq!(body.target, identity().target());
    assert_eq!(body.owner.as_str(), "alice");
    let desired = world.checked().desired.unwrap();
    assert_eq!((&body.config, &body.lock), (&desired.config, &desired.lock));
    assert_eq!(Path::new(&plan.sources), world.path(""));
    let end = plan.created_at_ms + 15 * 60_000;
    assert_eq!(plan.valid_until(end - 1), Ok(end));
    let expired = plan.valid_until(end).unwrap_err();
    assert_eq!(
        (expired.code, expired.code.exit_code()),
        (ErrorCode::ExpiredPlan, 4)
    );
    assert_eq!(body.relies_on, []);

    // The plan alone is enough to check and build both sides.
    assert_eq!(body.packages.len(), 3);
    let before = body.package(&note.name, &old.tree).unwrap();
    world
        .store()
        .verify_release(&before.tree, &before.files)
        .unwrap();
    for change in &body.changes {
        let package = body.package(&change.name, change.after.as_ref().unwrap());
        let package = package.unwrap();
        let sources = Path::new(&plan.sources);
        let store = world.store();
        store.import_package(sources, package).unwrap();
        let lock = store.lock(STORE_LOCK).unwrap();
        store
            .build_release(&lock, &plan.run, &package.tree, &package.files)
            .unwrap();
    }

    let text = stdout(&world.fleet(&PLAN));
    let short = |tree: &Digest| tree.hex()[..12].to_owned();
    let (other, old, new) = (
        short(&world.package("other").tree),
        short(&old.tree),
        short(&new.tree),
    );
    let run = text
        .split("\nRun: ")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    let expected = format!(
        r#"Configuration: {:?}
Plan to install example/format-note for codex on desk

Skills folder: {:?}
  other
    now:  nothing
    then: example/other, tree {other}, version "2.0.0"
  format-note
    now:  example/format-note, tree {old}, version "1.0.0"
    then: example/format-note, tree {new}, version "2.0.0"

Folder with the sources: {:?}
New packages:
  example/other, tree {other}, version "2.0.0"
    license: "MIT"
    source: src/other
    requires: nothing
    files: 2, bytes: 48
    executable: scripts/run.sh
  example/format-note, tree {new}, version "2.0.0"
    license: "MIT"
    source: src/format-note
    requires: example/other
    files: 2, bytes: 60
    executable: scripts/run.sh

Owner: alice
Approval: alice has to approve this in a terminal. This version of Fleet cannot do that yet, so nothing was changed.
Expires: 15 minutes after it was made
Undo: every link can be put back to what it is now. Fleet keeps the old packages.
Digest: {}
Run: {run}
Only shown with --json: every file, all full digests, the folder with the releases, and the identity of the skills folder and of this installation.
"#,
        world.path("fleet.toml"),
        world.path("skills"),
        world.path("fleet.toml").parent().unwrap(),
        plan.digest,
    );
    assert_eq!(text, expected);
    let stored = world.plan(&run.parse().unwrap()).unwrap();
    assert_eq!(stored.unwrap().body, plan.body);
}

#[test]
fn a_text_from_a_file_cannot_pass_for_a_fact() {
    let world = World::new();
    let fake = "MIT, files: 1, bytes: 12  \\\"";
    let version = "1.0.0 (0123456789ab)";
    let old = fs::read_to_string(world.path("fleet.lock")).unwrap();
    let quoted = r#"MIT, files: 1, bytes: 12  \\\""#;
    let new = old.replace("\"MIT\"", &format!("\"{quoted}\""));
    fs::write(
        world.path("fleet.lock"),
        new.replace("\"1.0.0\"", &format!("\"{version}\"")),
    )
    .unwrap();
    assert_eq!(world.package("format-note").license, fake);
    for name in ["other", "format-note"] {
        world.install(name);
        let mut record = world.record(name);
        record.package.version = "\u{202e}1\n2\"".into();
        world.write_record(&record, name);
    }

    // The same files under another version are no reason to change anything.
    let shown = stdout(&world.fleet(&PLAN));
    let tree = |name| world.package(name).tree.hex()[..12].to_owned();
    let was = |name| {
        format!(
            "  {name} has the right files, but they were installed as\n    \
             example/{name}, tree {}, version \"\\u{{202e}}1\\n2\\\"\"\n    license: \"{quoted}\"\n",
            tree(name)
        )
    };
    let expected = format!(
        "Configuration: {:?}\n\
         Nothing to change: example/format-note and everything it requires is there for codex on \
         desk.\n{}{}No plan was stored.\n",
        world.path("fleet.toml"),
        was("other"),
        was("format-note")
    );
    assert_eq!(shown, expected);
    let shown = stdout(&world.fleet(&EXPLAIN));
    let expected = format!(
        "Pinned: example/format-note, tree {}, version {version:?}\n",
        tree("format-note")
    );
    assert!(shown.contains(&expected), "{shown}");
    assert!(
        shown.contains("version \"\\u{202e}1\\n2\\\"\"\n"),
        "{shown}"
    );

    fs::remove_file(world.skill("other")).unwrap();
    let shown = stdout(&world.fleet(&PLAN));
    let expected = format!(
        "  example/other, tree {}, version {version:?}\n    license: \"{quoted}\"\n    source: ",
        tree("other")
    );
    assert!(shown.contains(&expected), "{shown}");
}

#[test]
fn each_way_that_the_same_files_were_installed_is_told() {
    let changes: [fn(&mut Package); 3] = [
        |p| p.name = "alice/format-note".parse().unwrap(),
        |p| p.version = "0.9".into(),
        |p| p.license = "ISC".into(),
    ];
    for change in changes {
        let world = World::new();
        world.install("other");
        world.install("format-note");
        assert_eq!(world.outcome(), Outcome::Unchanged(Vec::new()));
        assert_eq!(
            stdout(&world.fleet(&PLAN))
                .lines()
                .skip(1)
                .collect::<Vec<_>>(),
            [
                "Nothing to change: example/format-note and everything it requires is there for codex on desk.",
                "No plan was stored."
            ]
        );
        let mut record = world.record("format-note");
        change(&mut record.package);
        world.write_record(&record, "format-note");
        assert_eq!(
            world.outcome(),
            Outcome::Unchanged(vec![record.package.clone()])
        );
        // Both names are shown when it is replaced.
        world.pin("2.0.0");
        let shown = stdout(&world.fleet(&PLAN));
        let now = format!("now:  {}, tree ", record.package.name);
        assert!(
            shown.contains(&now) && shown.contains("then: example/format-note, tree "),
            "{shown}"
        );
    }
}

#[test]
fn many_executable_files_are_counted() {
    let world = World::new();
    let mut lock = fs::read_to_string(world.path("fleet.lock")).unwrap();
    for n in 1..=6 {
        // They belong to `other`, the last package in the file.
        fs::write(world.path(&format!("src/other/x{n}")), "").unwrap();
        lock += &format!(
            "[[package.files]]\npath = \"x{n}\"\nsha256 = \"{}\"\nsize = 0\nexecutable = true\n",
            Digest::of(b"").hex()
        );
        fs::write(world.path("fleet.lock"), &lock).unwrap();
        let shown = stdout(&world.fleet(&PLAN));
        let expected = match n {
            4 => "executable: scripts/run.sh, x1, x2, x3, x4\n",
            6 => "executable: scripts/run.sh, x1, x2, x3, x4 and 2 more\n",
            _ => continue,
        };
        assert!(shown.contains(expected), "{shown}");
    }
}

/// A plan is stored only if its answer can be read back too.
#[test]
fn a_plan_that_is_too_large_is_refused_before_it_is_stored() {
    let world = World::new();
    world.install("other");
    world.install("format-note");
    let mut record = world.record("format-note");
    world.pin("2.0.0");
    let args = [&PLAN[..], &["--json"]].concat();
    let size = |world: &World| world.fleet(&args).stdout.len() - 1;
    let room = fleet::contract::MAX_MESSAGE_BYTES - size(&world);
    let state = world.state();
    let first = world.plans().len();

    record.package.license += &"x".repeat(room);
    world.write_record(&record, "format-note");
    assert_eq!(size(&world), fleet::contract::MAX_MESSAGE_BYTES);
    assert_eq!(world.plans().len(), first + 1);

    record.package.license += "x";
    world.write_record(&record, "format-note");
    let before = world.state();
    assert_ne!(state, before);
    assert_eq!(world.error(&PLAN), (ErrorCode::MessageTooLarge, Some(3)));
    assert_eq!(world.state(), before);
}

#[test]
fn only_what_is_not_right_yet_is_in_the_plan() {
    let world = World::new();
    world.install("other");
    world.install("format-note");
    world.pin_each("1.0.0", "2.0.0");
    let plan = world.planned();
    let names: Vec<_> = plan.body.changes.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["other"]);
    assert_eq!(plan.body.packages.len(), 2);
    let link = |name: &str| IntactLink {
        name: name.parse().unwrap(),
        tree: world.package(name).tree,
    };
    // The skill itself is right, and has to stay so.
    assert_eq!(plan.body.relies_on, [link("format-note")]);
    let text = stdout(&world.fleet(&PLAN));
    let right = format!(
        "Right already, and not changed:\n  format-note, tree {}\n",
        &link("format-note").tree.hex()[..12]
    );
    assert!(text.contains(&right), "{text}");

    world.pin_each("2.0.0", "1.0.0");
    let plan = world.planned();
    assert_eq!(plan.body.relies_on, [link("other")]);
    assert_eq!(plan.body.changes.len(), 1);

    // What is only required can be planned by itself.
    fs::remove_file(world.skill("other")).unwrap();
    let args = [
        "plan",
        "--target",
        "desk",
        "--select",
        "skill:example/other",
    ];
    let text = stdout(&world.fleet(&args));
    assert!(
        text.contains("Plan to install example/other for codex on desk"),
        "{text}"
    );
}

#[test]
fn the_same_input_gives_the_same_digest_and_another_run() {
    let world = World::new();
    let (first, second) = (world.planned(), world.planned());
    assert_eq!(first.body, second.body);
    assert_eq!(first.digest, second.digest);
    assert_ne!(first.run, second.run);
    let stored: Vec<_> = world.plans().iter().map(|p| p.run.clone()).collect();
    assert!(stored.contains(&first.run) && stored.contains(&second.run));

    // The state folder did not exist at first. Another way to name it is no
    // other folder either.
    symlink(world.path("private"), world.path("way")).unwrap();
    let args = [&PLAN[..], &["--json"]].concat();
    let mut command = world.command(&args);
    let out = command.env("FLEET_HOME", world.path("way/fleet")).output();
    let answer: Answer = decode(&out.unwrap().stdout).unwrap();
    let Outcome::Planned(third) = answer.outcome else {
        panic!("not planned");
    };
    assert_eq!(third.digest, first.digest);

    // A link above the skills folder is no other folder.
    symlink(world.path(""), world.path("way2")).unwrap();
    world.configure(&[("/skills\"", "/way2/skills\"")]);
    assert_eq!(world.planned().body.folder, first.body.folder);
}

#[test]
fn a_plan_that_was_changed_in_storage_is_refused() {
    let world = World::new();
    let plan = world.planned();
    let path = world.root().join(format!("plans/{}.json", plan.run));
    let good = fs::read(&path).unwrap();
    let text = String::from_utf8(good.clone()).unwrap();
    assert_eq!(world.plan(&plan.run), Ok(Some(plan.clone())));

    let body = text.find("\"body\":").unwrap()..text.find(",\"created_at_ms\"").unwrap();
    let digest = text.find("\"digest\":").unwrap()..text.find(",\"expires_at_ms\"").unwrap();
    let run = text.find(",\"run\":").unwrap()..text.find(",\"sources\"").unwrap();
    assert!(body.len() > 1000);
    for at in body.chain(digest).chain(run) {
        for change in [1, 0x20] {
            let mut bad = good.clone();
            bad[at] ^= change;
            fs::write(&path, &bad).unwrap();
            assert_eq!(
                world.plan(&plan.run),
                Err(ErrorCode::DamagedPlan),
                "byte {at}"
            );
        }
    }
    // Nobody can give himself more time without also moving the start.
    let end = plan.valid_until(plan.created_at_ms).unwrap();
    let later = text.replace(&end.to_string(), &(end + 1).to_string());
    fs::write(&path, later).unwrap();
    assert_eq!(world.plan(&plan.run), Err(ErrorCode::DamagedPlan));
    // A newer Fleet made it, which is no damage.
    let newer = text.replace("\"version\":{\"major\":1", "\"version\":{\"major\":2");
    assert_ne!(newer, text);
    fs::write(&path, newer).unwrap();
    assert_eq!(world.plan(&plan.run), Err(ErrorCode::UnsupportedVersion));

    // A good plan under the ID of another run.
    let other = RunId::from_random([3; 16]);
    fs::write(world.root().join(format!("plans/{other}.json")), &good).unwrap();
    assert_eq!(world.plan(&other), Err(ErrorCode::DamagedPlan));
    assert_eq!(world.plan(&RunId::from_random([4; 16])), Ok(None));
}

#[test]
fn a_plan_is_only_for_the_installation_that_made_it_and_not_for_the_past() {
    let world = World::new();
    let plan = world.planned();
    let store = world.store();
    let ours = read_identity(&store).unwrap().unwrap();
    let read =
        |identity: &Identity, now| read_plan(&store, &plan.run, identity, now).map_err(|e| e.code);
    let made = plan.created_at_ms;
    assert_eq!(read(&ours, made), Ok(Some(plan.clone())));
    assert_eq!(read(&ours, made - 1), Err(ErrorCode::DamagedPlan));
    // It can still be looked at when it cannot be carried out any more.
    assert_eq!(read(&ours, made + PLAN_MS), Ok(Some(plan.clone())));

    let changes: [(ChangeIdentity, ErrorCode); 3] = [
        (
            |i| i.target = "lap".parse().unwrap(),
            ErrorCode::WrongTarget,
        ),
        (
            |i| i.owner = "bob".parse().unwrap(),
            ErrorCode::ForeignOwner,
        ),
        (
            |i| i.instance = InstanceId::from_random([1; 16]),
            ErrorCode::WrongTarget,
        ),
    ];
    for (change, code) in changes {
        let mut other = ours.clone();
        change(&mut other);
        assert_eq!(read(&other, made), Err(code));
    }
}

#[test]
fn this_computer_stays_the_target_of_its_first_plan() {
    let world = World::new();
    let plan = world.planned();
    let known = read_identity(&world.store()).unwrap().unwrap();
    assert_eq!(known.target(), plan.body.target);

    let state = world.state();
    let lap = [
        "plan",
        "--target",
        "lap",
        "--select",
        "skill:example/format-note",
    ];
    world.configure(&[("targets.desk", "targets.lap")]);
    assert_eq!(world.error(&lap), (ErrorCode::WrongTarget, Some(4)));
    world.configure(&[("alice", "bob")]);
    assert_eq!(world.error(&PLAN), (ErrorCode::ForeignOwner, Some(4)));
    // Not even the first plan can be for another kind of computer.
    let (ours, theirs) = match fleet::version::platform() {
        "macos-arm64" => ("macos-arm64", "linux-x86_64"),
        ours => (ours, "macos-arm64"),
    };
    world.configure(&[(ours, theirs)]);
    assert_eq!(world.error(&PLAN), (ErrorCode::WrongTarget, Some(4)));
    // It still says whether the skill is wanted there.
    let explanation = world.explanation();
    assert!(explanation.is_wanted());
    let Now::Refused(why) = &explanation.products[0].now else {
        panic!("{explanation:?}");
    };
    assert_eq!(why.code, ErrorCode::WrongTarget);
    assert_eq!(world.state(), state);

    let fresh = World::new();
    fresh.configure(&[(ours, theirs)]);
    assert_eq!(fresh.error(&PLAN), (ErrorCode::WrongTarget, Some(4)));
    assert!(!fresh.root().exists());
}

#[test]
fn first_plans_at_the_same_time_share_one_identity() {
    for _ in 0..5 {
        let world = World::new();
        let args = [&PLAN[..], &["--json"]].concat();
        let start = || world.command(&args).stdout(Stdio::piped()).spawn().unwrap();
        let started: Vec<_> = (0..6).map(|_| start()).collect();
        let known: Vec<Target> = started
            .into_iter()
            .map(|child| {
                let out = child.wait_with_output().unwrap();
                let answer: Answer = decode(&out.stdout).unwrap();
                match answer.outcome {
                    Outcome::Planned(plan) => plan.body.target,
                    other => panic!("{other:?}"),
                }
            })
            .collect();
        let identity = read_identity(&world.store()).unwrap().unwrap();
        assert!(known.iter().all(|target| *target == identity.target()));
        assert_eq!(world.plans().len(), 6);
    }
}

/// Two first plans for different targets: the second finds the identity of the
/// first only when it gets the lock.
#[test]
fn a_first_plan_does_not_take_over_an_identity_made_meanwhile() {
    for (change, code) in [
        (
            (|i| i.target = "lap".parse().unwrap()) as ChangeIdentity,
            ErrorCode::WrongTarget,
        ),
        (
            |i| i.owner = "bob".parse().unwrap(),
            ErrorCode::ForeignOwner,
        ),
    ] {
        let world = World::new();
        let store = world.store();
        let lock = store.lock(STORE_LOCK).unwrap();
        let args = [&PLAN[..], &["--json"]].concat();
        let child = world.command(&args).stdout(Stdio::piped()).spawn().unwrap();
        // Long enough to look around and wait for the lock.
        std::thread::sleep(std::time::Duration::from_millis(700));
        let mut other = identity();
        change(&mut other);
        store
            .create("identity.json", &encode(&other).unwrap())
            .unwrap();
        drop(lock);
        let out = child.wait_with_output().unwrap();
        assert_eq!(decode::<Error>(&out.stdout).unwrap().code, code);
        assert!(store.list("plans").unwrap().is_empty());
    }
}

#[test]
fn a_damaged_identity_stops_both_commands() {
    let world = World::new();
    world.store().create("identity.json", b"{}").unwrap();
    let state = world.state();
    for args in [&PLAN[..], &EXPLAIN[..]] {
        assert_eq!(world.error(args), (ErrorCode::UnexpectedSchema, Some(3)));
    }
    assert_eq!(world.state(), state);
}

#[test]
fn an_unfinished_run_comes_first() {
    let world = World::new();
    let plan = world.planned();
    let store = world.store();
    let lock = store.lock(STORE_LOCK).unwrap();
    let run = Run {
        id: plan.run.clone(),
        plan: plan.digest,
        owner: plan.body.owner,
        target: plan.body.target,
        actor: Actor {
            kind: ActorKind::Human,
            id: "alice".parse().unwrap(),
        },
        state: RunState::Authorized,
        changed_at_ms: 1,
    };
    drop(Journal::start(&store, &lock, run).unwrap());
    // Without the check for this run, `plan` would wait for the lock.
    drop(lock);
    let (text, _) = world.both(&PLAN);
    assert!(text.contains(plan.run.as_str()), "{text}");
    assert_eq!(world.error(&PLAN), (ErrorCode::UnsettledRun, Some(5)));
    let explained = |code| {
        let why = world.explanation().unsettled.unwrap();
        assert_eq!(why.code, code);
        let shown = stdout(&world.fleet(&EXPLAIN));
        assert!(
            shown.contains(&format!("No plan can be made now: {code}: {why}\n")),
            "{shown}"
        );
    };
    explained(ErrorCode::UnsettledRun);

    // Finishing a run with a damaged journal is not what helps.
    let record = format!("runs/{}/000001.json", plan.run);
    let good = store.read(&record).unwrap().unwrap();
    store.replace(&record, b"{}").unwrap();
    let (text, _) = world.both(&PLAN);
    assert!(
        text.contains("is damaged") && text.contains(plan.run.as_str()),
        "{text}"
    );
    assert!(!text.contains("reconcile"), "{text}");
    assert_eq!(world.error(&PLAN), (ErrorCode::DamagedJournal, Some(5)));
    explained(ErrorCode::DamagedJournal);
    store.replace(&record, &good).unwrap();
    assert_eq!(world.plans().len(), 1);

    let end = Event::State(StateChange::to(RunState::Abandoned));
    let lock = store.lock(STORE_LOCK).unwrap();
    let mut journal = Journal::resume(&store, &lock, &plan.run).unwrap();
    journal.append(end, 2).unwrap();
    drop(journal);
    drop(lock);
    world.planned();
    assert_eq!(world.explanation().unsettled, None);
}

#[test]
fn explain_tells_why_a_skill_is_there_or_not() {
    let world = World::new();
    let found = world.explanation();
    assert_eq!(found.profiles, ["work"]);
    assert_eq!(found.pinned, Some(world.package("format-note")));
    let product = &found.products[0];
    assert_eq!((&product.now, &product.record), (&Now::Absent, &None));
    assert_eq!(Path::new(&product.path), world.skill("format-note"));
    assert!(!world.root().exists());
    let text = |name: &str| stdout(&world.fleet(&["explain", "desk", name]));
    assert!(text("skill:example/format-note").contains("asked for by the profile \"work\"\n"));

    let other = text("skill:example/other");
    assert!(other.contains("is wanted") && other.contains("required by example/format-note\n"));
    let none = text("skill:example/none");
    assert!(none.contains("is not wanted") && none.contains("Pinned: nothing\n"));

    world.install("format-note");
    let found = world.explanation();
    assert_eq!(found.products[0].now, Now::Managed);
    assert_eq!(found.products[0].record, Some(world.record("format-note")));
    let shown = text("skill:example/format-note");
    for part in [
        "exactly the pinned files are there",
        "managed for alice by run 0909090909",
    ] {
        assert!(shown.contains(part), "{shown}");
    }
    world.pin("2.0.0");
    let shown = text("skill:example/format-note");
    assert!(
        shown.contains("other files than the pinned ones"),
        "{shown}"
    );

    // The new version was changed before it was installed.
    assert_eq!(world.explanation().products[0].blocked, None);
    world.build("format-note");
    chmod(&world.release("format-note"), 0o755);
    let blocked = world.explanation().products[0].blocked.clone().unwrap();
    assert_eq!(blocked.code, ErrorCode::ModifiedRelease);
    let shown = text("skill:example/format-note");
    let expected = format!("  a plan would be refused: modified-release: {blocked}\n");
    assert!(shown.contains(&expected), "{shown}");

    // Not wanted any more, but still there.
    world.configure(&[("[\"example/format-note\"]", "[]")]);
    let found = world.explanation();
    assert!(!found.is_wanted());
    assert_eq!(found.products[0].now, Now::Managed);
    assert_eq!(world.error(&PLAN), (ErrorCode::InvalidValue, Some(3)));

    fs::remove_file(world.skill("format-note")).unwrap();
    assert!(text("skill:example/format-note").contains("the link was removed"));
}

#[test]
fn a_plan_is_for_one_product_and_explain_for_all_of_them() {
    let world = World::new();
    // The configuration cannot name such a folder, but a link can lead to it.
    let folder = world.path("a\u{1b}b/skills");
    fs::create_dir_all(&folder).unwrap();
    symlink(world.path("a\u{1b}b"), world.path("second")).unwrap();
    let second = format!(
        "[targets.desk.products.second]\nskills = \"{}\"\n\n[profiles.\"a\\u001b\"]\n\
         skills = [\"{SKILL}\"]\n[profiles.work]",
        world.path("second/skills").display()
    );
    world.configure(&[
        ("[profiles.work]", &second),
        ("[\"work\"]", "[\"work\", \"a\\u001b\"]"),
    ]);
    assert_eq!(world.error(&PLAN), (ErrorCode::InvalidValue, Some(3)));
    let with = |product| [&PLAN[..], &["--product", product]].concat();
    assert_eq!(
        world.error(&with("third")),
        (ErrorCode::InvalidValue, Some(3))
    );
    assert!(!world.root().exists());
    let (shown, out) = world.both(&with("second"));
    assert!(shown.contains(&format!("Skills folder: {folder:?}\n")) && !shown.contains('\u{1b}'));
    let answer: Answer = decode(&out.stdout).unwrap();
    let Outcome::Planned(plan) = answer.outcome else {
        panic!("not planned");
    };
    assert_eq!(plan.body.folder.path, folder.to_str().unwrap());
    assert_eq!(plan.body.product.as_str(), "second");

    let found = world.explanation();
    let products: Vec<_> = found.products.iter().map(|p| p.product.as_str()).collect();
    assert_eq!(products, ["codex", "second"]);
    assert_eq!(found.profiles, ["a\u{1b}", "work"]);
    // It gives the real path, and why the link there is left alone.
    fs::write(folder.join("format-note"), "mine").unwrap();
    let shown = stdout(&world.fleet(&EXPLAIN));
    let expected = format!(
        "second: {:?}\n  left alone: not-managed: a file that Fleet did not make is in the way\n",
        folder.join("format-note")
    );
    assert!(shown.contains(&expected), "{shown}");
    assert!(shown.contains("the profile \"a\\u{1b}\"\n") && !shown.contains('\u{1b}'));
    let refused = world.both(&with("second")).0;
    let expected = format!("  {:?}\n    not-managed: ", folder.join("format-note"));
    assert!(
        refused.contains(&expected) && !refused.contains('\u{1b}'),
        "{refused}"
    );
    let (_, out) = world.both(&[&EXPLAIN[..], &["--product", "codex"]].concat());
    assert_eq!(
        decode::<Explanation>(&out.stdout).unwrap().products.len(),
        1
    );
}

#[test]
fn the_path_of_the_configuration_cannot_steer_the_terminal() {
    let world = World::new();
    let folder = world.path("a\u{1b}b");
    fs::create_dir(&folder).unwrap();
    for name in ["fleet.toml", "fleet.lock", "src"] {
        fs::rename(world.path(name), folder.join(name)).unwrap();
    }
    let config = folder.join("fleet.toml");
    for args in [&PLAN[..], &EXPLAIN[..]] {
        let (shown, _) = world.both(&[args, &["--config", config.to_str().unwrap()]].concat());
        let expected = format!("Configuration: {config:?}\n");
        assert!(shown.starts_with(&expected), "{shown}");
        assert!(!shown.contains('\u{1b}'), "{shown}");
    }
}

#[test]
fn a_configuration_with_a_problem_gives_its_report_instead() {
    let world = World::new();
    fs::remove_file(world.path("src/other/SKILL.md")).unwrap();
    let before = world.untouched();
    for args in [&PLAN[..], &EXPLAIN[..]] {
        let (text, out) = world.both(args);
        assert_eq!(out.status.code(), Some(3));
        let report: Report = decode(&out.stdout).unwrap();
        assert_eq!(report.problems[0].code, ErrorCode::MissingFile);
        assert!(text.contains("SKILL.md does not exist"), "{text}");
    }
    assert!(!world.root().exists());
    assert_eq!(world.untouched(), before);
}

#[test]
fn a_wrong_command_line_is_refused_before_anything_is_read() {
    let world = World::new();
    fs::remove_file(world.path("fleet.toml")).unwrap();
    let twice = |option, value| [&PLAN[..], &[option, value, option, value]].concat();
    for args in [
        vec!["plan"],
        vec!["plan", "--target", "desk"],
        vec!["plan", "--select", "skill:example/other"],
        vec!["plan", "--target", "desk", "--select", "example/other"],
        vec![
            "plan",
            "--target",
            "../desk",
            "--select",
            "skill:example/other",
        ],
        [&PLAN[..], &["--target", "desk"]].concat(),
        [&PLAN[..], &["--select", "skill:example/other"]].concat(),
        [&PLAN[..], &["--yes"]].concat(),
        [&PLAN[..], &["more"]].concat(),
        twice("--product", "codex"),
        twice("--config", "x"),
        vec!["explain"],
        vec!["explain", "desk"],
        vec!["explain", "desk", "other"],
        [&EXPLAIN[..], &["more"]].concat(),
        [&EXPLAIN[..], &["--target", "desk"]].concat(),
    ] {
        assert_eq!(world.error(&args), (ErrorCode::Usage, Some(2)), "{args:?}");
    }
    assert!(!world.root().exists());
}

/// Kills the first plan at every step, and makes every flush fail.
#[cfg(feature = "crash-test")]
#[test]
fn an_interrupted_plan_leaves_nothing_half() {
    use std::os::unix::process::ExitStatusExt;

    for (variable, at_least) in [("FLEET_CRASH_AT", 12), ("FLEET_FAIL_AT", 5)] {
        // Every fourth step in each thread, because most time goes to waiting.
        let stops_from = |first: usize| {
            for stop in (first..).step_by(4) {
                let world = World::new();
                let before = world.untouched();
                let args = [&PLAN[..], &["--json"]].concat();
                let mut command = world.command(&args);
                let out = command.env(variable, stop.to_string()).output().unwrap();
                let is_stopped = match variable {
                    "FLEET_CRASH_AT" => out.status.signal() == Some(9),
                    _ => stderr(&out).contains("a flush failed"),
                };
                assert!(is_stopped || out.status.success(), "{out:?}");
                assert_eq!(world.untouched(), before, "{stop}");

                // What is there is complete, and the next plan builds on it.
                let known = match Store::open_existing(&world.root()).unwrap() {
                    Some(store) => read_identity(&store).unwrap(),
                    None => None,
                };
                let stored = if known.is_some() {
                    world.plans()
                } else {
                    Vec::new()
                };
                assert!(stored.len() <= 1);
                let next = world.planned();
                let known =
                    known.unwrap_or_else(|| read_identity(&world.store()).unwrap().unwrap());
                assert_eq!(next.body.target, known.target(), "{stop}");
                assert!(stored.iter().all(|plan| plan.digest == next.digest));
                assert_eq!(world.plans().len(), stored.len() + 1);
                if !is_stopped {
                    return stop - 1;
                }
            }
            unreachable!()
        };
        let stops_from = &stops_from;
        let stops = std::thread::scope(|threads| {
            let threads = [1, 2, 3, 4].map(|first| threads.spawn(move || stops_from(first)));
            threads
                .map(|t| t.join().unwrap())
                .into_iter()
                .min()
                .unwrap()
        });
        assert!(stops >= at_least, "{variable}: only {stops}");
    }
}

// The decision alone, without files.

const FOLDER: &str = "/Users/example/.codex/skills";
const RELEASES: &str = "/Users/example/fleet/releases";

/// The version is always the same, because only the files count.
fn package(name: &str, contents: &str, requires: &[&str]) -> Package {
    let files = ["b.sh", "SKILL.md"].map(|path| PackageFile {
        path: path.parse().unwrap(),
        sha256: Digest::of(format!("{name} {contents} {path}").as_bytes()),
        size: 5,
        executable: path == "b.sh",
    });
    Package {
        name: name.parse().unwrap(),
        kind: ResourceKind::Skill,
        version: "1.0.0".into(),
        license: "MIT".into(),
        source: "src/x".parse().unwrap(),
        requires: requires.iter().map(|name| name.parse().unwrap()).collect(),
        tree: tree_digest(&files).unwrap(),
        files: files.into(),
    }
}

fn desired() -> Desired {
    let packages = [
        package(SKILL, "2", &["example/other"]),
        package("example/other", "2", &[]),
        package("example/unrelated", "2", &[]),
    ];
    Desired {
        config: Digest::of(b"config"),
        lock: Digest::of(b"lock"),
        owner: "alice".parse().unwrap(),
        targets: BTreeMap::new(),
        packages: packages.map(|p| (p.name.clone(), p)).into(),
    }
}

fn folder() -> Folder {
    Folder {
        path: FOLDER.into(),
        device: 1,
        inode: 2,
    }
}

fn judge(desired: &Desired, links: [(&str, ObservedLink); 2]) -> Decision {
    let observed = Observed {
        folder: Ok(folder()),
        releases: RELEASES.into(),
        links: links.map(|(name, l)| (name.parse().unwrap(), l)).into(),
    };
    let (product, skill) = ("codex".parse().unwrap(), SKILL.parse().unwrap());
    decide(desired, &identity(), &product, &skill, &observed).unwrap()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Add,
    Keep,
    Replace,
    Refuse,
}

/// Every combination of what can be at one name, with what has to happen.
fn combinations(name: &str) -> Vec<(ObservedLink, Verdict)> {
    let full = format!("example/{name}");
    let trees = ["1", "2"].map(|contents| package(&full, contents, &[]));
    let link = |tree: &Digest| Place::Link(release_path(RELEASES, tree));
    let places = [
        (Place::Absent, None),
        (Place::File, None),
        (Place::Folder, None),
        (Place::Other, None),
        (Place::Link("/elsewhere".into()), None),
        (Place::Link(RELEASES.into()), None),
        (Place::Link(format!("{RELEASES}/../x")), None),
        (link(&Digest::of(b"unknown")), None),
        (link(&trees[0].tree), Some("1")),
        (link(&trees[1].tree), Some("2")),
    ];
    let mine = |package: &Package| OwnerRecord {
        path: format!("{FOLDER}/{name}"),
        owner: "alice".parse().unwrap(),
        target: identity().target(),
        run: RunId::from_random([9; 16]),
        package: package.clone(),
    };
    let changed = |change: fn(&mut OwnerRecord)| {
        let mut record = mine(&trees[1]);
        change(&mut record);
        (Ok(Some(record)), None)
    };
    let bad = || Error::new(ErrorCode::ModifiedRelease, "changed");
    let records = [
        (Ok(None), Some("")),
        (Err(Error::new(ErrorCode::InvalidMessage, "damaged")), None),
        (Ok(Some(mine(&trees[0]))), Some("1")),
        (Ok(Some(mine(&trees[1]))), Some("2")),
        changed(|r| r.owner = "bob".parse().unwrap()),
        changed(|r| r.target.id = "lap".parse().unwrap()),
        changed(|r| r.target.instance = InstanceId::from_random([8; 16])),
        changed(|r| r.path += "/x"),
        changed(|r| r.package.name = "example/x".parse().unwrap()),
    ];
    let mut all = Vec::new();
    for (place, leads_to) in &places {
        for (record, names) in &records {
            for release in [Ok(()), Err(bad())] {
                for blocked in [None, Some(bad())] {
                    let proven = leads_to.is_some() && leads_to == names && release.is_ok();
                    let verdict = match (place, names, proven) {
                        (Place::Absent, Some(_), _) if blocked.is_none() => Verdict::Add,
                        (_, Some("2"), true) => Verdict::Keep,
                        (_, _, true) if blocked.is_none() => Verdict::Replace,
                        _ => Verdict::Refuse,
                    };
                    let recorded = |record| Recorded {
                        record,
                        release: release.clone(),
                    };
                    let link = ObservedLink {
                        place: place.clone(),
                        recorded: record.clone().map(|record| record.map(recorded)),
                        blocked,
                    };
                    all.push((link, verdict));
                }
            }
        }
    }
    all
}

#[test]
fn the_decision_follows_the_rules_for_every_combination() {
    let desired = desired();
    let (notes, others) = (combinations("format-note"), combinations("other"));
    assert_eq!(notes.len(), 10 * 9 * 2 * 2);
    // Each against a few of every kind, on both sides.
    let some = |all: &[(ObservedLink, Verdict)]| {
        let kinds = [
            Verdict::Add,
            Verdict::Keep,
            Verdict::Replace,
            Verdict::Refuse,
        ];
        let of = |kind| all.iter().filter(move |(_, v)| *v == kind).take(2).cloned();
        kinds.into_iter().flat_map(of).collect::<Vec<_>>()
    };
    let (few_notes, few_others) = (some(&notes), some(&others));
    assert_eq!((few_notes.len(), few_others.len()), (7, 7));
    let pairs = notes
        .iter()
        .flat_map(|n| few_others.iter().map(move |o| (n, o)));
    let pairs = pairs.chain(
        few_notes
            .iter()
            .flat_map(|n| others.iter().map(move |o| (n, o))),
    );

    let mut seen = Vec::new();
    for (note, other) in pairs {
        let links = [("format-note", note.0.clone()), ("other", other.0.clone())];
        let decision = judge(&desired, links);
        // The required package comes first.
        let expected = [("other", other.1), ("format-note", note.1)];
        let of = |wanted: &[Verdict]| {
            let names = expected.iter().filter(|(_, v)| wanted.contains(v));
            names.map(|(name, _)| *name).collect::<Vec<_>>()
        };
        let refused = of(&[Verdict::Refuse]);
        let changed = of(&[Verdict::Add, Verdict::Replace]);
        match &decision {
            Decision::Refused(refusals) => assert_eq!(refusals.len(), refused.len()),
            Decision::Unchanged(_) => assert!(refused.is_empty() && changed.is_empty()),
            Decision::Install(body) => {
                assert!(refused.is_empty(), "{note:?} {other:?}");
                let names: Vec<_> = body.changes.iter().map(|c| c.name.as_str()).collect();
                assert_eq!(names, changed);
                let kept = body.relies_on.iter().map(|link| link.name.as_str());
                assert_eq!(kept.collect::<Vec<_>>(), of(&[Verdict::Keep]));
                for change in &body.changes {
                    let is_new = of(&[Verdict::Add]).contains(&change.name.as_str());
                    assert_eq!(change.before.is_none(), is_new);
                    assert_ne!(change.before, change.after);
                    let trees = change.before.iter().chain(&change.after);
                    assert!(
                        trees
                            .clone()
                            .all(|t| body.package(&change.name, t).is_some())
                    );
                }
                let sides = body
                    .changes
                    .iter()
                    .flat_map(|c| c.before.iter().chain(&c.after));
                assert_eq!(body.packages.len(), sides.count());
            }
        }
        seen.push((note.1, other.1));
    }
    seen.sort_by_key(|pair| format!("{pair:?}"));
    seen.dedup();
    assert_eq!(seen.len(), 16);
}

#[test]
fn a_folder_that_cannot_be_used_decides_alone() {
    let refusal = Refusal {
        path: FOLDER.into(),
        reason: Error::new(ErrorCode::MissingFile, "missing"),
    };
    let observed = Observed {
        folder: Err(refusal.clone()),
        releases: RELEASES.into(),
        links: BTreeMap::new(),
    };
    let (product, skill) = ("codex".parse().unwrap(), SKILL.parse().unwrap());
    let decision = decide(&desired(), &identity(), &product, &skill, &observed);
    assert_eq!(decision, Ok(Decision::Refused(vec![refusal])));
}

fn body(desired: &Desired) -> PlanBody {
    let add = |name| {
        let all = combinations(name).into_iter();
        let mut found = all.filter(|(_, verdict)| *verdict == Verdict::Add);
        (name, found.next().unwrap().0)
    };
    match judge(desired, [add("format-note"), add("other")]) {
        Decision::Install(body) => *body,
        other => panic!("{other:?}"),
    }
}

/// Approval is given for these exact bytes. If this test fails, every plan that
/// was approved or stored before means something else.
#[test]
fn the_digest_is_that_of_this_document() {
    let mut body = body(&desired());
    body.changes.truncate(1);
    body.packages.truncate(1);
    body.relies_on = vec![IntactLink {
        name: "format-note".parse().unwrap(),
        tree: Digest::of(b"tree"),
    }];
    let document = include_str!("plan-body.json").trim_end();
    let digest = fleet::contract::digest(&body).unwrap();
    assert_eq!(digest, Digest::of(document.as_bytes()));
}

#[test]
fn a_package_is_found_by_its_name_and_its_tree() {
    let mut body = body(&desired());
    let mut twin = body.packages[0].clone();
    twin.name = "example/twin".parse().unwrap();
    let tree = twin.tree.clone();
    body.packages.push(twin.clone());
    let find = |name: &str, tree| body.package(&name.parse().unwrap(), tree);
    assert_eq!(find("twin", &tree), Some(&twin));
    assert_eq!(find("other", &tree), Some(&body.packages[0]));
    assert_eq!(find("format-note", &tree), None);
    assert_eq!(find("twin", &Digest::of(b"x")), None);
}

#[test]
fn only_what_is_on_the_target_requires_something_there() {
    let desired = desired();
    let target = |skill: &str| DesiredTarget {
        platform: Platform::MacosArm64,
        products: BTreeMap::new(),
        skills: [(skill.parse().unwrap(), Default::default())].into(),
    };
    let other = "example/other".parse().unwrap();
    assert_eq!(
        desired.required_by(&target(SKILL), &other),
        [SKILL.parse().unwrap()]
    );
    assert_eq!(
        desired.required_by(&target("example/unrelated"), &other),
        []
    );
}

#[test]
fn the_order_of_files_does_not_matter() {
    let first = desired();
    let mut second = first.clone();
    for package in second.packages.values_mut() {
        package.files.reverse();
    }
    assert_ne!(first, second);
    assert_eq!(body(&first), body(&second));
}

#[test]
fn everything_that_matters_changes_the_digest() {
    let changes: [fn(&mut PlanBody); 27] = [
        |b| {
            b.action = PlanAction::Rollback {
                reverses: RunId::from_random([1; 16]),
            }
        },
        |b| {
            b.action = PlanAction::Rollback {
                reverses: RunId::from_random([2; 16]),
            }
        },
        |b| b.owner = "bob".parse().unwrap(),
        |b| b.target.id = "lap".parse().unwrap(),
        |b| b.target.instance = InstanceId::from_random([1; 16]),
        |b| b.product = "other".parse().unwrap(),
        |b| b.skill = "example/other".parse().unwrap(),
        |b| b.config = Digest::of(b"x"),
        |b| b.lock = Digest::of(b"x"),
        |b| b.folder.path += "x",
        |b| b.folder.device += 1,
        |b| b.folder.inode += 1,
        |b| b.releases += "x",
        |b| b.changes[0].name = "x".parse().unwrap(),
        |b| b.changes[0].before = Some(Digest::of(b"x")),
        |b| b.changes[0].after = Some(Digest::of(b"x")),
        |b| b.changes[0].after = None,
        |b| b.changes.reverse(),
        |b| b.relies_on.clear(),
        |b| b.relies_on[0].name = "x".parse().unwrap(),
        |b| b.relies_on[0].tree = Digest::of(b"x"),
        |b| b.packages[0].files[0].sha256 = Digest::of(b"x"),
        |b| b.packages[0].files[0].executable ^= true,
        |b| b.packages[0].files[0].size += 1,
        |b| b.packages[0].version += "x",
        |b| b.packages[0].license += "x",
        |b| b.packages[0].source = "x".parse().unwrap(),
    ];
    let mut same = body(&desired());
    same.relies_on = vec![IntactLink {
        name: "third".parse().unwrap(),
        tree: Digest::of(b"tree"),
    }];
    let mut digests = vec![fleet::contract::digest(&same).unwrap()];
    for change in changes {
        let mut changed = same.clone();
        change(&mut changed);
        digests.push(fleet::contract::digest(&changed).unwrap());
    }
    let count = digests.len();
    digests.sort();
    digests.dedup();
    assert_eq!(digests.len(), count);
}
