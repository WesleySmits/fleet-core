//! A complete installation in a temporary folder, and the real program.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fleet::config::{Checked, ChosenBy, Location, load};
use fleet::contract::{decode, encode};
use fleet::error::ErrorCode;
use fleet::explain::Explanation;
use fleet::failure::{Began, Failure};
use fleet::look::Here;
use fleet::measure::clock;
use fleet::model::*;
use fleet::plan::{Answer, Outcome, owner_path, read_identity, read_plan};
use fleet::store::{STORE_LOCK, Store};

use crate::support::Scratch;

pub const SKILL: &str = "example/format-note";
pub const PLAN: [&str; 5] = [
    "plan",
    "--target",
    "desk",
    "--select",
    "skill:example/format-note",
];
pub const EXPLAIN: [&str; 3] = ["explain", "desk", "skill:example/format-note"];

/// A configuration, its sources, a skills folder and a state folder. The skill
/// `format-note` requires `other`.
pub struct World {
    pub scratch: Scratch,
}

impl World {
    /// Nothing is installed and there is no state folder.
    pub fn new() -> Self {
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
    pub fn path(&self, below: &str) -> PathBuf {
        self.scratch.path().canonicalize().unwrap().join(below)
    }

    pub fn root(&self) -> PathBuf {
        self.path("private/fleet")
    }

    pub fn store(&self) -> Store {
        Store::open(&self.root()).unwrap()
    }

    pub fn skill(&self, name: &str) -> PathBuf {
        self.path("skills").join(name)
    }

    /// Writes the configuration with some parts replaced.
    pub fn configure(&self, changes: &[(&str, &str)]) {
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
    pub fn pin(&self, version: &str) {
        self.pin_each(version, version);
    }

    pub fn pin_each(&self, version: &str, other: &str) {
        self.pin_with(version, other, "\"example/other\"");
    }

    /// Here `format-note` requires nothing.
    pub fn pin_alone(&self, version: &str) {
        self.pin_with(version, version, "");
    }

    fn pin_with(&self, version: &str, other: &str, required: &str) {
        let mut lock = "schema = 1\n".to_owned();
        for (name, version, requires) in [("format-note", version, required), ("other", other, "")]
        {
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
                chmod(&folder.join(path), if executable { 0o755 } else { 0o644 });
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

    pub fn checked(&self) -> Checked {
        load(&Location {
            path: self.path("fleet.toml").to_str().unwrap().into(),
            chosen_by: ChosenBy::Option,
        })
    }

    pub fn package(&self, name: &str) -> Package {
        let desired = self.checked().desired.expect("no problems");
        desired.packages[&format!("example/{name}").parse().unwrap()].clone()
    }

    pub fn record(&self, name: &str) -> OwnerRecord {
        OwnerRecord {
            path: self.skill(name).to_str().unwrap().into(),
            owner: "alice".parse().unwrap(),
            target: identity().target(),
            run: RunId::from_random([9; 16]),
            package: self.package(name),
        }
    }

    pub fn write_record(&self, record: &OwnerRecord, name: &str) {
        let path = owner_path(self.skill(name).to_str().unwrap());
        let bytes = encode(record).unwrap();
        self.store().replace(&path, &bytes).unwrap();
    }

    pub fn release(&self, name: &str) -> PathBuf {
        let releases = self.root().join("releases");
        releases.join(self.package(name).tree.hex())
    }

    /// Leaves everything as an earlier run would: a release, a link and a
    /// record, for this installation.
    pub fn install(&self, name: &str) {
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

    pub fn build(&self, name: &str) {
        let (store, package) = (self.store(), self.package(name));
        store.import_package(&self.path(""), &package).unwrap();
        let run = RunId::from_random([9; 16]);
        let lock = store.lock(STORE_LOCK).unwrap();
        store
            .build_release(&lock, &run, &package.tree, &package.files)
            .unwrap();
        store.remove_staging(&lock, &run).unwrap();
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.path("private"))
            .env("FLEET_HOME", self.root())
            .env("FLEET_CONFIG", self.path("fleet.toml"))
            .current_dir("/");
        #[cfg(feature = "crash-test")]
        {
            if fleet::crash::skips_flushes() {
                command.env("FLEET_NO_FLUSH", "1");
            }
            if fleet::crash::fast_measure() {
                command.env("FLEET_FAST_MEASURE", "1");
            }
            if fleet::crash::days_later() > 0 {
                command.env("FLEET_DAYS_LATER", fleet::crash::days_later().to_string());
            }
        }
        command
    }

    pub fn fleet(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// What a reader gets, with a home folder in which nothing of a program is.
    pub fn here<T>(&self, now: fn() -> Millis, work: impl FnOnce(&Here<'_>) -> T) -> T {
        work(&Here {
            root: &self.root(),
            home: Some(&self.path("private")),
            clock: now,
            places: None,
        })
    }

    /// Text and JSON, which have to agree about the exit code.
    pub fn both(&self, args: &[&str]) -> (String, Output) {
        let text = self.fleet(args);
        let json = self.fleet(&[args, &["--json"]].concat());
        assert_eq!(text.status.code(), json.status.code());
        (stdout(&text) + &stderr(&text), json)
    }

    pub fn outcome(&self) -> Outcome {
        let out = self.fleet(&[&PLAN[..], &["--json"]].concat());
        let answer: Answer = decode(&out.stdout).unwrap_or_else(|e| panic!("{e} {out:?}"));
        answer.outcome
    }

    pub fn planned(&self) -> Plan {
        match self.outcome() {
            Outcome::Planned(plan) => *plan,
            other => panic!("{other:?}"),
        }
    }

    pub fn explanation(&self) -> Explanation {
        let out = self.fleet(&[&EXPLAIN[..], &["--json"]].concat());
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        decode(&out.stdout).unwrap()
    }

    pub fn plan(&self, run: &RunId) -> Result<Option<Plan>, ErrorCode> {
        let store = self.store();
        let identity = read_identity(&store).unwrap().unwrap();
        read_plan(&store, run, &identity, clock()).map_err(|e| e.code)
    }

    pub fn plans(&self) -> Vec<Plan> {
        let store = self.store();
        let names = store.list("plans").unwrap();
        let ids = names.iter().map(|name| name.trim_end_matches(".json"));
        ids.map(|id| self.plan(&id.parse().unwrap()).unwrap().unwrap())
            .collect()
    }

    /// The error code of a command that failed.
    pub fn error(&self, args: &[&str]) -> (ErrorCode, Option<i32>) {
        let (_, out) = self.both(args);
        let failure: Failure = decode(&out.stdout).unwrap();
        is_honest(&failure);
        (failure.error.code, out.status.code())
    }

    /// Everything that no command may ever change.
    pub fn untouched(&self) -> Vec<String> {
        let mut all = snapshot(&self.path("skills"));
        for own in ["src", "fleet.toml", "fleet.lock"] {
            all.extend(snapshot(&self.path(own)));
        }
        all
    }

    pub fn state(&self) -> Vec<String> {
        match self.root().exists() {
            true => snapshot(&self.root()),
            false => Vec::new(),
        }
    }
}

pub fn identity() -> Identity {
    Identity {
        target: "desk".parse().unwrap(),
        owner: "alice".parse().unwrap(),
        instance: InstanceId::from_random([7; 16]),
    }
}

pub fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

pub fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

/// Every path with its contents or link, type, permissions and modification
/// time.
pub fn snapshot(path: &Path) -> Vec<String> {
    let stat = fs::symlink_metadata(path).unwrap();
    let mut below = Vec::new();
    let summary = if stat.is_symlink() {
        let link = fs::read_link(path).unwrap().into_os_string();
        format!("L:{:?}", link.into_encoded_bytes())
    } else if stat.is_file() {
        // Stream-hash file contents so large sparse files do not allocate
        // hundreds of megabytes of Debug-formatted byte lists.
        match fs::File::open(path) {
            Ok(mut file) => {
                use std::hash::Hasher as _;
                let mut hash = std::collections::hash_map::DefaultHasher::new();
                let mut buf = [0u8; 64 * 1024];
                let mut len = 0u64;
                while let Ok(count @ 1..) = std::io::Read::read(&mut file, &mut buf) {
                    hash.write(&buf[..count]);
                    len += count as u64;
                }
                format!("F:{len}:{:016x}", hash.finish())
            }
            // An inaccessible file is part of some tests.
            Err(_) => "F:unreadable".to_owned(),
        }
    } else {
        if stat.is_dir() {
            for entry in fs::read_dir(path).into_iter().flatten() {
                below.extend(snapshot(&entry.unwrap().path()));
            }
        }
        "D".to_owned()
    };
    let (mode, time, nanos) = (stat.mode(), stat.mtime(), stat.mtime_nsec());
    below.push(format!("{path:?} {mode:o} {time}.{nanos} {summary}"));
    below.sort();
    below
}

pub fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Changes a read-only folder, as another program of the user could.
pub fn force(folder: &Path, change: impl FnOnce()) {
    chmod(folder, 0o755);
    change();
    chmod(folder, 0o555);
}

/// Durable files and links under `root`, ignoring `.tmp-` and `.share-` scratch
/// files whose atomic publishing is already covered by `tests/store.rs`.
pub fn durable_state(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut items = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(folder) = stack.pop() {
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if text.starts_with(".tmp-") || text.starts_with(".share-") {
                continue;
            }
            let path = entry.path();
            let Ok(stat) = fs::symlink_metadata(&path) else {
                continue;
            };
            let rel = path.strip_prefix(root).unwrap().to_owned();
            if stat.is_symlink() {
                let target = fs::read_link(&path)
                    .unwrap()
                    .into_os_string()
                    .into_encoded_bytes();
                items.push((rel, target));
            } else if stat.is_dir() {
                items.push((rel, Vec::new()));
                stack.push(path);
            } else {
                items.push((rel, fs::read(&path).unwrap_or_default()));
            }
        }
    }
    items.sort();
    items
}

/// Runs `command` once with `FLEET_PAUSE_AT=1-` and returns every point with a
/// distinct durable state under `root`, or every point when `FLEET_TEST_ALL` is set.
pub fn pause_points(mut command: Command, root: &Path) -> Vec<usize> {
    use std::collections::BTreeSet;
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;

    let mut child = command
        .env("FLEET_PAUSE_AT", "1-")
        .env("FLEET_NO_FLUSH", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stderr = BufReader::new(child.stderr.take().unwrap());
    let is_all = std::env::var_os("FLEET_TEST_ALL").is_some();
    let (mut seen, mut chosen, mut at) = (BTreeSet::new(), Vec::new(), 0usize);
    for line in stderr.lines() {
        if line.unwrap().starts_with("paused at: ") {
            at += 1;
            if is_all || seen.insert(durable_state(root)) {
                chosen.push(at);
            }
            stdin.write_all(b"\n").unwrap();
            stdin.flush().unwrap();
        }
    }
    assert!(child.wait().unwrap().code().is_some());
    chosen
}

/// Whatever a command did, it says so, and an outcome that nobody knows is never safe.
pub fn is_honest(failure: &Failure) {
    let action = failure.action.as_ref().expect("it says whether it began");
    if failure.error.code == ErrorCode::OutcomeUnknown {
        assert_eq!(action.began, Began::Unknown, "{failure:?}");
        assert!(!action.can_repeat, "{failure:?}");
    }
    // What it says to people is the same.
    let text = failure.error.to_string();
    let is_told = [
        "run the same command again",
        "Run 'fleet share' again to go on",
    ];
    if action.began == Began::No || is_told.iter().any(|told| text.contains(told)) {
        assert!(action.can_repeat, "{failure:?}");
    }
}
