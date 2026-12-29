//! `fleet tools`: what Homebrew has of the tools in the configuration, and what else is
//! there. And `fleet tools update`: what changes with one, and what may not. A script
//! stands for `brew`, in a folder of the test. The real one is never started: the program
//! itself is only asked here with a home folder without a list of versions, and then it
//! does not ask Homebrew anything.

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

use std::fs::{self, File, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use fleet::config::Report;
use fleet::contract::decode;
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::hands::System;
use fleet::look::{Here, Question};
use fleet::measure::clock;
use fleet::model::{
    Approval, DevTool, Millis, Operation, OperationReport, Outcome, Proposal, Recovery,
    SourceState, StepRecord, StepState, Task, Wish,
};
use fleet::operate::{carry_out, propose, settle};
use fleet::store::Store;
use fleet::tools::{Brew, Manager, State, ToolState, Tools, read};
use route::{Two, perform};
use serde_json::{Value, json};
use support::{Scratch, empty_store};
use world::*;

#[test]
fn other_process() {
    perform();
}

/// A home folder and a Homebrew. Its formulae are files, and one name without a file
/// costs the answer about all, as with the real one.
struct Stand {
    world: World,
}

impl Stand {
    fn new() -> Self {
        let stand = Self {
            world: World::new(),
        };
        let folder = stand.brew("");
        fs::create_dir_all(stand.brew("formulae")).unwrap();
        let script = format!(
            "#!/bin/sh\ncd '{}' || exit 9\necho \"$*\" >>calls\n\
             echo \"$1\" $(env | grep ^HOMEBREW_ | sort) >>environments\n\
             [ -e change ] && . ./change\n\
             case $1 in services) cat services; exit ;;\n\
             linkage) [ -e \"linkage-$3\" ] && . \"./linkage-$3\"; exit 0 ;;\n\
             install) if [ \"$4\" != --dry-run ]; then . \"./do-$3\"; fi\n\
             cat \"plan-$3\"; exit ;;\n\
             info) ;; *) exit 9 ;; esac\n\
             [ \"$4\" = --installed ] && set -- 1 2 3 $(cd formulae && grep -L '\"installed\":\\[\\]' *)\n\
             shift 3\n\
             for name; do [ -e \"formulae/$name\" ] || {{\n\
             echo \"Error: No available formula with the name \\\"$name\\\".\" >&2; exit 1; }}; done\n\
             printf '{{\"casks\":[],\"formulae\":['\ncomma=\n\
             for name; do printf \"$comma\"; cat \"formulae/$name\"; comma=,; done\nprintf ']}}'\n",
            folder.display()
        );
        stand.program("brew/bin/brew");
        fs::write(stand.brew("bin/brew"), script).unwrap();
        fs::write(stand.brew("services"), "[]").unwrap();
        fs::create_dir_all(stand.list().parent().unwrap()).unwrap();
        fs::write(stand.list(), "{}").unwrap();
        stand
    }

    fn brew(&self, below: &str) -> PathBuf {
        self.world.path("brew").join(below)
    }

    /// The list of versions that Homebrew got last.
    fn list(&self) -> PathBuf {
        let below = "private/Library/Caches/Homebrew/api/internal/packages.example.jws.json";
        self.world.path(below)
    }

    /// Something that can be started.
    fn program(&self, path: &str) -> PathBuf {
        let path = self.world.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "#!/bin/sh\nexit 9\n").unwrap();
        chmod(&path, 0o755);
        path
    }

    fn link(&self, path: &str, to: &str) {
        let path = self.world.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(self.world.path(to), path).unwrap();
    }

    /// What Homebrew knows about a formula, with some fields changed.
    fn formula(&self, name: &str, stable: &str, installed: &[&str], changes: Value) {
        let kegs: Vec<_> = installed.iter().map(|v| json!({"version": v})).collect();
        let mut about = json!({
            "name": name, "tap": "homebrew/core", "aliases": [], "oldnames": [],
            "versions": {"stable": stable, "head": "HEAD"}, "revision": 0, "installed": kegs,
            "linked_keg": installed.last(), "outdated": !installed.contains(&stable) && !installed.is_empty(),
            "pinned": false, "desc": "Something that Fleet does not need",
        });
        for (field, value) in changes.as_object().unwrap() {
            about[field] = value.clone();
        }
        fs::write(self.brew("formulae").join(name), about.to_string()).unwrap();
        for version in installed {
            let keg = format!("brew/Cellar/{name}/{version}/bin/{name}");
            self.program(&keg);
            let link = self.brew("bin").join(name);
            let _ = fs::remove_file(&link);
            symlink(self.world.path(&keg), link).unwrap();
            self.keg(name, version, &[]);
        }
    }

    /// The version that is in use, and the formulae that it says it needs.
    fn keg(&self, name: &str, version: &str, uses: &[&str]) {
        let folder = self.brew("Cellar").join(name).join(version);
        fs::create_dir_all(&folder).unwrap();
        let uses: Vec<_> = uses.iter().map(|n| json!({"full_name": n})).collect();
        let receipt = json!({"runtime_dependencies": uses}).to_string();
        fs::write(folder.join("INSTALL_RECEIPT.json"), receipt).unwrap();
        fs::create_dir_all(self.brew("opt")).unwrap();
        let link = self.brew("opt").join(name);
        let _ = fs::remove_file(&link);
        symlink(folder, link).unwrap();
    }

    fn homebrew(&self) -> Brew {
        Brew {
            prefixes: vec![self.world.path("brew-that-is-not-there"), self.brew("")],
            ..Brew::default()
        }
    }

    fn ask(&self, tools: &[DevTool]) -> Result<Tools, Error> {
        self.ask_while(tools, &mut || Ok(()))
    }

    fn ask_while(
        &self,
        tools: &[DevTool],
        go_on: &mut dyn FnMut() -> Result<(), Error>,
    ) -> Result<Tools, Error> {
        let brew = self.homebrew();
        let home = self.world.path("private");
        let here = Here {
            root: &self.world.root(),
            home: Some(&home),
            clock,
            places: None,
        };
        read(&brew, tools, &here, &mut |_| go_on())
    }

    fn read(&self, tools: &[DevTool]) -> Tools {
        self.ask(tools).unwrap()
    }

    fn one(&self, tool: DevTool) -> ToolState {
        let all = self.read(&[tool]);
        all.tools.data().unwrap()[0].clone()
    }

    fn calls(&self) -> Vec<String> {
        self.lines("calls")
    }

    fn lines(&self, file: &str) -> Vec<String> {
        let lines = fs::read_to_string(self.brew(file)).unwrap_or_default();
        lines.lines().map(str::to_owned).collect()
    }
}

/// `name`, or `name formula command`.
fn tool(text: &str) -> DevTool {
    let words: Vec<_> = text.split(' ').collect();
    let word = |n: usize| words.get(n).unwrap_or(&words[0]);
    DevTool {
        name: words[0].parse().unwrap(),
        formula: word(1).parse().unwrap(),
        command: word(2).parse().unwrap(),
    }
}

fn states(all: &Tools) -> Vec<State> {
    all.tools.data().unwrap().iter().map(|t| t.state).collect()
}

/// All that Homebrew is told each time, and nothing else.
const QUIET: &str = "HOMEBREW_FORBID_PACKAGES_FROM_PATHS=1 HOMEBREW_NO_ANALYTICS=1 \
    HOMEBREW_NO_ASK=1 HOMEBREW_NO_AUTOREMOVE=1 HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ENV_HINTS=1 \
    HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1 HOMEBREW_NO_INSTALL_CLEANUP=1";

#[test]
fn it_says_what_is_right_outdated_and_missing_with_one_question() {
    let stand = Stand::new();
    stand.formula("gh", "2.0.0", &["2.0.0"], json!({}));
    let old = json!({"pinned": true, "revision": 2, "linked_keg": null});
    stand.formula("jq", "1.8", &["1.6", "1.7"], old);
    stand.formula("fd", "10.1", &[], json!({}));
    let all = stand.read(&[tool("jq"), tool("gh"), tool("fd")]);
    assert_eq!(
        states(&all),
        [State::Outdated, State::Right, State::Missing]
    );
    let sources = [all.homebrew.state(), all.tools.state()];
    assert_eq!(sources, [SourceState::Complete; 2]);
    let tools = all.tools.data().unwrap();
    let jq = tools[0].installed.as_ref().unwrap();
    assert_eq!(
        (&jq.version[..], jq.is_outdated, jq.is_pinned),
        ("1.7", true, true)
    );
    assert_eq!(tools[0].newest.as_deref(), Some("1.8_2"));
    let gh = tools[1].found.as_ref().unwrap();
    assert_eq!(gh.path, stand.brew("bin/gh").display().to_string());
    assert_eq!(
        gh.real_path,
        stand.brew("Cellar/gh/2.0.0/bin/gh").display().to_string()
    );
    assert_eq!((&tools[2].installed, &tools[2].found), (&None, &None));
    assert_eq!(tools[2].newest.as_deref(), Some("10.1"));

    assert_eq!(stand.calls(), ["info --json=v2 --formula fd gh jq"]);
    assert_eq!(stand.lines("environments"), [format!("info {QUIET}")]);
}

#[test]
fn a_command_is_found_as_a_shell_would_do_it() {
    let stand = Stand::new();
    stand.formula("python@3.13", "3.13.2", &["3.13.2"], json!({}));
    let python = tool("python python@3.13 example-python");
    let keg = "brew/Cellar/python@3.13/3.13.2/bin/example-python";
    // It is there, but nothing in one of the folders leads to it.
    stand.program(keg);
    let state = stand.one(python.clone());
    assert_eq!((state.state, state.found), (State::Right, None));
    // Not what cannot be started, and not a link to nothing.
    let plain = stand.program("private/.local/bin/example-python");
    chmod(&plain, 0o644);
    stand.link("private/.cargo/bin/example-python", "gone");
    fs::create_dir_all(stand.world.path("private/.bun/bin/example-python")).unwrap();
    assert_eq!(stand.one(python.clone()).found, None);

    fs::remove_file(plain).unwrap();
    stand.link("private/.local/bin/example-python", keg);
    stand.link("brew/bin/example-python", "private/elsewhere");
    stand.program("private/elsewhere");
    let state = stand.one(python);
    assert_eq!(state.state, State::Right);
    let found = state.found.unwrap();
    let path = stand.world.path("private/.local/bin/example-python");
    assert_eq!(found.path, path.display().to_string());
    assert_eq!(found.real_path, stand.world.path(keg).display().to_string());
}

#[test]
fn another_program_with_the_same_command_shows_who_manages_it() {
    let stand = Stand::new();
    stand.formula("x", "2", &["1"], json!({}));
    fs::remove_file(stand.brew("bin/x")).unwrap();
    let formula = Manager::Homebrew {
        formula: "node@24".into(),
    };
    let app = Manager::App {
        name: "Example Code".into(),
    };
    for (path, manager) in [
        ("private/.local/share/nodejs/24/bin/node", Manager::Unknown),
        ("brew/Cellar/node@24/24.1/bin/node", formula),
        (
            "brew/Cellar/node@24/24.1/lib/node_modules/corepack/dist/pnpm.js",
            Manager::Corepack,
        ),
        ("private/.local/pipx/venvs/uv/bin/uv", Manager::Pipx),
        ("private/.cargo/bin/rustup", Manager::Rustup),
        (
            "private/.local/share/mise/installs/go/1/bin/go",
            Manager::Mise,
        ),
        (
            "private/.volta/tools/image/node/24/bin/node",
            Manager::Volta,
        ),
        ("private/.nvm/versions/node/v24/bin/node", Manager::Nvm),
        (
            "private/Applications/Example Code.app/Contents/bin/code",
            app,
        ),
        // Not the Cellar of this Homebrew.
        ("private/Cellar/x/1/bin/x", Manager::Unknown),
    ] {
        let real = stand.program(path);
        stand.link("brew/bin/x", path);
        let state = stand.one(tool("x"));
        assert_eq!(state.state, State::Elsewhere, "{path}");
        let found = state.found.unwrap();
        assert_eq!(found.manager, manager, "{path}");
        assert_eq!(found.real_path, real.display().to_string());
        // Both are true: Homebrew has it, and people get another one.
        let installed = state.installed.unwrap();
        assert_eq!((&installed.version[..], installed.is_outdated), ("1", true));
        fs::remove_file(stand.brew("bin/x")).unwrap();
    }
    let sh = stand.one(tool("shell x sh")).found.unwrap();
    assert_eq!(sh.manager, Manager::System);
}

#[test]
fn a_formula_that_homebrew_does_not_know_costs_nothing_but_itself() {
    let stand = Stand::new();
    for name in ["a", "b", "c", "d", "e"] {
        stand.formula(name, "1", &["1"], json!({}));
    }
    stand.formula("tapped", "1", &["1"], json!({"tap": "example/tap"}));
    // Homebrew answers with the real name, and that is not what was asked.
    stand.formula(
        "nvim",
        "1",
        &["1"],
        json!({"name": "neovim", "aliases": ["nvim"]}),
    );
    let names = ["a", "typo", "b", "c", "wrong", "tapped", "nvim", "d", "e"];
    let all = stand.read(&names.map(tool));
    let right = |name: &str| name.len() == 1;
    for one in all.tools.data().unwrap() {
        let expected = match right(one.name.as_str()) {
            true => State::Right,
            false => State::Unknown,
        };
        assert_eq!(one.state, expected, "{one:?}");
    }
    assert_eq!(all.homebrew.state(), SourceState::Complete);
    assert_eq!(all.tools.state(), SourceState::Partial);
    let problems = all.tools.problems().iter().map(|p| p.error.to_string());
    let problems = problems.collect::<Vec<_>>();
    assert_eq!(problems.len(), 4, "{problems:?}");
    for about in ["typo", "wrong", "tapped is not", "formula = \"neovim\""] {
        assert!(
            problems.iter().any(|p| p.contains(about)),
            "{about}: {problems:?}"
        );
    }
    assert!(!all.has_failed());
}

#[test]
fn without_homebrew_there_is_still_a_command_and_no_failure() {
    let stand = Stand::new();
    fs::remove_file(stand.brew("bin/brew")).unwrap();
    stand.program("private/.local/bin/uv");
    let all = stand.read(&[tool("uv"), tool("no-such-tool")]);
    assert_eq!(all.homebrew.state(), SourceState::Absent);
    assert_eq!(
        all.homebrew.problems()[0].error.code,
        ErrorCode::NotInstalled
    );
    assert_eq!(states(&all), [State::Elsewhere, State::Missing]);
    assert!(!all.has_failed());
}

#[test]
fn a_homebrew_that_gives_no_answer_is_not_one_without_tools() {
    let stand = Stand::new();
    stand.formula("gh", "1", &["1"], json!({}));
    stand.formula("fd", "1", &[], json!({}));
    stand.program("private/.local/bin/uv");
    let tools = ["gh", "fd", "uv"].map(tool);
    for change in ["echo it broke >&2; exit 1", "echo '{}'; exit", "exit 0"] {
        fs::write(stand.brew("change"), change).unwrap();
        let all = stand.read(&tools);
        assert_eq!(all.homebrew.state(), SourceState::Failed, "{change}");
        let expected = [State::Unknown, State::Unknown, State::Elsewhere];
        assert_eq!(states(&all), expected, "{change}");
        assert!(all.has_failed());
    }
}

/// Homebrew would get the list itself, and that is no looking.
#[test]
fn without_a_list_of_versions_homebrew_is_not_asked() {
    let stand = Stand::new();
    stand.formula("gh", "1", &["1"], json!({}));
    fs::remove_file(stand.list()).unwrap();
    let all = stand.read(&[tool("gh")]);
    assert_eq!(all.homebrew.state(), SourceState::Failed);
    let why = all.homebrew.problems()[0].error.to_string();
    assert!(why.contains("brew update"), "{why}");
    assert_eq!(stand.calls(), [""; 0]);
}

#[test]
fn it_says_how_old_the_newest_versions_are() {
    let stand = Stand::new();
    stand.formula("gh", "1", &["1"], json!({}));
    let day = Duration::from_secs(24 * 60 * 60);
    for (days, is_old) in [(6, false), (8, true)] {
        let list = File::options().write(true).open(stand.list()).unwrap();
        list.set_modified(SystemTime::now() - day * days).unwrap();
        let all = stand.read(&[tool("gh")]);
        let age = all.now_ms - all.homebrew.data().unwrap().updated_at_ms;
        assert_eq!(age / 1000 / 60 / 60 / 24, u64::from(days));
        assert_eq!(all.is_old(), is_old);
    }
}

#[test]
fn a_folder_that_cannot_be_read_could_have_the_command() {
    let stand = Stand::new();
    stand.formula("gh", "1", &["1"], json!({}));
    let folder = stand.program("private/.local/bin/x");
    let folder = folder.parent().unwrap();
    chmod(folder, 0o000);
    let all = stand.read(&[tool("gh")]);
    chmod(folder, 0o755);
    assert_eq!(states(&all), [State::Unknown]);
    assert_eq!(all.tools.problems()[0].error.code, ErrorCode::Unreadable);
}

#[test]
fn it_stops_when_nobody_waits_for_the_answer() {
    let stand = Stand::new();
    stand.formula("gh", "1", &["1"], json!({}));
    fs::write(stand.brew("change"), "sleep 15").unwrap();
    let gone = || Error::new(ErrorCode::NotReachable, "gone");
    let ended = stand.ask_while(&[tool("gh")], &mut || Err(gone()));
    assert_eq!(ended, Err(gone()));
}

/// The list comes from another computer, so what the configuration refuses is refused
/// here too.
#[test]
fn a_list_from_elsewhere_is_checked_again() {
    let question = |formula: &str| {
        let tool = json!({"name": "gh", "formula": formula, "command": "gh"});
        serde_json::from_value::<Question>(json!({"tools": {"tools": [tool]}}))
    };
    assert!(question("gh").is_ok());
    for wrong in ["--cask", "example/tap/gh", "/tmp/gh.rb", ""] {
        assert!(question(wrong).is_err(), "{wrong}");
    }
    let stand = Stand::new();
    let twice = stand.ask(&[tool("gh"), tool("gh")]);
    assert_eq!(twice.unwrap_err().code, ErrorCode::InvalidValue);
    assert_eq!(stand.calls(), [""; 0]);
}

const TOOLS: &str = "[tools.no-such-tool]\n[tools.shell]\nformula = \"dash\"\ncommand = \"sh\"\n";

#[test]
fn the_program_shows_the_tools_of_the_configuration_and_stores_nothing() {
    let world = World::new();
    let (text, json) = world.both(&["tools"]);
    assert_eq!(json.status.code(), Some(3));
    assert_eq!(
        decode::<Failure>(&json.stdout).unwrap().error.code,
        ErrorCode::MissingField
    );
    assert!(text.contains("names no tools"), "{text}");

    world.configure(&[("[profiles.work]", &format!("{TOOLS}[profiles.work]"))]);
    let before = snapshot(&world.path(""));
    let (text, json) = world.both(&["tools"]);
    let all: Tools = decode(&json.stdout).unwrap();
    // This home folder has no list of versions, so Homebrew cannot tell anything.
    assert_eq!(json.status.code(), Some(i32::from(all.has_failed())));
    assert_eq!(all.tools.data().unwrap()[1].state, State::Elsewhere);
    assert!(text.contains("sh comes from the system: \"/bin/sh\"") || text.contains("/usr/bin/sh"));
    assert!(text.contains("Homebrew: "), "{text}");
    assert_eq!(snapshot(&world.path("")), before);

    fs::remove_file(world.path("fleet.toml")).unwrap();
    let (_, json) = world.both(&["tools"]);
    assert_eq!(json.status.code(), Some(3));
    assert_eq!(decode::<Report>(&json.stdout).unwrap().problem_count, 1);
    assert_eq!(world.error(&["tools", "x"]).0, ErrorCode::Usage);
}

#[test]
fn another_computer_answers_about_the_list_of_the_controller() {
    let two = Two::new();
    two.pair();
    two.configure(&[("[profiles.work]", &format!("{TOOLS}[profiles.work]"))]);
    let there = two.fleet(&two.desk, &["tools", "--target", "laptop", "--json"]);
    let all: Tools = decode(&there.stdout).unwrap_or_else(|e| panic!("{e} {there:?}"));
    let tools = all.tools.data().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["no-such-tool", "shell"]);
    assert_eq!(tools[1].found.as_ref().unwrap().manager, Manager::System);
}

/// The names of the fields that a client can count on.
#[test]
fn clients_can_rely_on_this_document() {
    let promised = include_bytes!("client/tools.json");
    let all: Tools = decode(promised).unwrap();
    let [now, promised] = [&fleet::contract::encode(&all).unwrap()[..], promised]
        .map(|bytes| serde_json::from_slice::<Value>(bytes).unwrap());
    assert_eq!(now, promised);
}

/// What Homebrew says of a tool that is there.
const OUTDATED: &str = " is already installed but outdated (so it will be upgraded).";

/// Too long ago for Homebrew to be still at it.
const LONG: Millis = 3 * 60 * 60_000;

/// A Homebrew that can change, with a store for the plans. `gh` is outdated and needs
/// nothing. `jq` is outdated and needs a new `onig`, which `pad` uses too, and that is not
/// outdated.
struct Mac {
    stand: Stand,
    home: PathBuf,
    store: Store,
    _scratch: Scratch,
}

impl Mac {
    fn new() -> Self {
        let stand = Stand::new();
        for (name, newest) in [("gh", "2"), ("jq", "2"), ("onig", "2"), ("pad", "1")] {
            stand.formula(name, newest, &["1"], json!({}));
        }
        stand.keg("jq", "1", &["onig"]);
        stand.keg("pad", "1", &["onig"]);
        let (scratch, _, store) = empty_store();
        let mac = Self {
            home: stand.world.path("private"),
            stand,
            store,
            _scratch: scratch,
        };
        mac.will("gh", &["gh 1 2"], "exit 0");
        mac.will("jq", &["onig 1 2", "zed - 5", "jq 1 2"], "exit 0");
        mac
    }

    fn set(&self, name: &str, text: &str) {
        fs::write(self.stand.brew(name), text).unwrap();
    }

    /// Homebrew says that it changes these for this formula, does that, and ends like this.
    fn will(&self, formula: &str, changes: &[&str], end: &str) {
        let (mut plan, mut work) = (String::new(), String::new());
        for change in changes {
            let [name, from, to] = change.split(' ').collect::<Vec<_>>()[..] else {
                panic!("{change}")
            };
            let what = match (name == formula, from) {
                (true, "-") => format!("install 1 formula:\n{name} {to} (1.2MB)"),
                (true, _) => {
                    plan += &format!("{name} {from}{OUTDATED}\n");
                    format!("upgrade 1 formula:\n{name} {from} -> {to} (3MB)")
                }
                (false, "-") => format!("install 1 dependency for {formula}:\n{name} {to}"),
                (false, _) => {
                    format!("upgrade 1 dependency for {formula}:\n{name} {from} -> {to} (12KB)")
                }
            };
            plan += &format!("==> Would {what}\n");
            work += &self.moves(name, to);
        }
        self.set(&format!("plan-{formula}"), &plan);
        self.set(&format!("do-{formula}"), &(work + end));
    }

    /// The words for a shell to put this version there.
    fn moves(&self, name: &str, to: &str) -> String {
        format!(
            "mkdir -p Cellar/{name}/{to}/bin; rm -f opt/{name} bin/{name}\n\
             ln -s ../Cellar/{name}/{to} opt/{name}\n\
             ln -s ../Cellar/{name}/{to}/bin/{name} bin/{name}\n\
             echo '{{\"runtime_dependencies\":[]}}' >opt/{name}/INSTALL_RECEIPT.json\n\
             echo '#!/bin/sh' >bin/{name}; chmod +x bin/{name}\n"
        )
    }

    fn hands(&self) -> System<'_> {
        let mut hands = System::new(Some(&self.home), self.store.path());
        hands.brew = self.stand.homebrew();
        hands
    }

    fn propose(&self, tools: &[&str]) -> Proposal {
        self.propose_for(&update(tools)).unwrap()
    }

    fn propose_for(&self, wish: &Wish) -> Result<Proposal, Error> {
        propose(&self.store, &self.hands(), wish, &clock, &mut |_| Ok(()))
    }

    fn planned(&self, tools: &[&str]) -> Operation {
        let proposal = self.propose(tools);
        proposal
            .operation
            .unwrap_or_else(|| panic!("{:?}", proposal.refused))
    }

    /// The names that are refused, with the reason.
    fn refused(&self, tools: &[&str]) -> Vec<(String, String)> {
        let refused = self.propose(tools).refused.into_iter();
        refused.map(|r| (r.what, r.error.to_string())).collect()
    }

    fn approved(&self, operation: &Operation) -> OperationReport {
        let approval = Approval::confirmed(operation, clock());
        carry_out(&self.store, &self.hands(), &approval, &clock, &mut |_| ()).unwrap()
    }

    fn settled(&self, operation: &Operation, passed: Millis) -> OperationReport {
        let later = || clock() + passed;
        settle(&self.store, &self.hands(), &operation.run, &later).unwrap()
    }

    /// What Homebrew was asked besides looking.
    fn changes(&self) -> Vec<String> {
        let looks = ["info ", "services ", "linkage "];
        let is_change = |call: &String| !looks.iter().any(|look| call.starts_with(look));
        let calls = self.stand.calls().into_iter().filter(is_change);
        calls.filter(|call| !call.ends_with(" --dry-run")).collect()
    }
}

/// These were named.
fn update(tools: &[&str]) -> Wish {
    Wish::UpdateTools {
        tools: tools.iter().map(|text| tool(text)).collect(),
        is_all: false,
    }
}

fn steps(report: &OperationReport) -> &[StepRecord] {
    &report.course.as_ref().unwrap().steps
}

/// The state of each step, and the code of its error.
fn ends(report: &OperationReport) -> Vec<(StepState, Option<ErrorCode>)> {
    let steps = steps(report).iter();
    steps
        .map(|s| (s.state, s.error.as_ref().map(|e| e.code)))
        .collect()
}

fn said(report: &OperationReport) -> Option<&str> {
    steps(report)[0].said.as_deref()
}

/// Each step as `formula: all that changes; what stays`, with `!` for what can break.
fn plan(operation: &Operation) -> Vec<String> {
    let step = |task: &Task| {
        let Task::UpdateTool(task) = task else {
            panic!("{task:?}")
        };
        let changes = task.changes.iter().map(|c| {
            let from = c.from.as_ref().map_or("-", |from| from.as_str());
            format!("{} {from} {}", c.formula, c.to)
        });
        let changes = changes.collect::<Vec<_>>().join(", ");
        let can_break = task.can_break.iter().map(|name| format!("{name}!"));
        let stay: Vec<_> = task.stay.iter().cloned().chain(can_break).collect();
        format!("{}: {changes}; {}", task.formula, stay.join(" "))
    };
    operation.body.steps.iter().map(step).collect()
}

#[test]
fn the_plan_has_all_that_changes_and_exactly_that_is_done() {
    let mac = Mac::new();
    mac.stand.formula("fd", "3", &[], json!({}));
    mac.will("fd", &["fd - 3"], "exit 0");
    let operation = mac.planned(&["jq", "fd"]);
    assert_eq!(
        plan(&operation),
        ["jq: onig 1 2, zed - 5, jq 1 2; pad", "fd: fd - 3; "]
    );
    assert_eq!(operation.body.recovery, Recovery::Irreversible);
    let approval = Approval::new(&operation, clock());
    let hands = mac.hands();
    let unsaid = carry_out(&mac.store, &hands, &approval, &clock, &mut |_| ());
    assert_eq!(unsaid.unwrap_err().code, ErrorCode::ApprovalRequired);
    assert!(mac.changes().is_empty());

    let done = mac.approved(&operation);
    assert_eq!(done.outcome, Outcome::Done);
    assert_eq!((said(&done), done.error()), (None, None));
    let asked = ["install --formula jq", "install --formula fd"];
    assert_eq!(mac.changes(), asked);
    // Asking again does nothing again.
    assert_eq!(mac.approved(&operation), done);
    assert_eq!(mac.changes(), asked);
}

/// The plan is only right if all get the same.
#[test]
fn homebrew_does_nothing_by_itself_when_it_is_asked_and_when_it_works() {
    let mac = Mac::new();
    mac.approved(&mac.planned(&["gh"]));
    let mut told = mac.stand.lines("environments");
    told.sort();
    told.dedup();
    let of = |verb: &str| format!("{verb} {QUIET}");
    // Without the first word it would write down that this is a developer of Homebrew.
    let linkage = format!("linkage HOMEBREW_DEV_CMD_RUN=1 {QUIET}");
    assert_eq!(told, [of("info"), of("install"), linkage, of("services")]);
}

#[test]
fn what_a_database_or_a_service_needs_never_changes_and_the_rest_goes_on() {
    let service = |name: &str, status: &str| json!([{"name": name, "status": status}]).to_string();
    let mac = Mac::new();
    // One that nobody uses is no reason.
    mac.set("services", &service("pad", "none"));
    assert_eq!(mac.refused(&["jq", "gh"]), []);
    let refuses = |mac: &Mac, why: &str| {
        let proposal = mac.propose(&["jq", "gh"]);
        assert_eq!(
            plan(proposal.operation.as_ref().unwrap()),
            ["gh: gh 1 2; "],
            "{why}"
        );
        let [refused] = &proposal.refused[..] else {
            panic!("{proposal:?}")
        };
        assert_eq!(
            (&refused.what[..], refused.error.code),
            ("jq", ErrorCode::NotPermitted)
        );
        let told = refused.error.to_string();
        assert!(told.contains(why), "{why}: {told}");
    };
    for status in [
        "started",
        "scheduled",
        "error",
        "stopped",
        "unknown",
        "other",
    ] {
        mac.set("services", &service("pad", status));
        refuses(
            &mac,
            "onig would change, and pad can need it, which is in use as a service",
        );
    }
    mac.set("services", &service("jq", "started"));
    refuses(&mac, "jq would change, and it is in use as a service");
    mac.set("services", "[]");
    // Homebrew does not say anything about this one.
    let file = mac.stand.brew("opt/pad/homebrew.example.pad.plist");
    fs::write(&file, "").unwrap();
    refuses(
        &mac,
        "pad can need it, which has a service of which Homebrew does not say",
    );
    fs::remove_file(file).unwrap();
    // It does not have to run.
    mac.stand.keg("postgresql@17", "17.1", &["onig"]);
    refuses(
        &mac,
        "onig would change, and postgresql@17 can need it, which is a database",
    );
    // If it does not say what it needs, that can be anything.
    fs::remove_file(mac.stand.brew("opt/postgresql@17/INSTALL_RECEIPT.json")).unwrap();
    let refused = mac.refused(&["jq", "gh"]);
    assert!(refused.len() == 2 && refused[1].1.contains("postgresql@17 can need it"));
    mac.stand.keg("postgresql@17", "17.1", &["other"]);
    assert_eq!(mac.refused(&["jq", "gh"]), []);
    for database in ["redis", "mysql@8.4", "valkey"] {
        let new = format!("{database} - 8");
        mac.will("jq", &[&new, "jq 1 2"], "exit 0");
        refuses(
            &mac,
            &format!("{database} would change, and it is a database"),
        );
    }
}

/// `ps` only tells the whole path on a Mac.
#[cfg(target_os = "macos")]
#[test]
fn a_service_that_somebody_started_by_hand_counts_too() {
    let mac = Mac::new();
    let stopped = json!([{"name": "pad", "status": "none"}]).to_string();
    mac.set("services", &stopped);
    let program = mac.stand.brew("Cellar/pad/1/bin/run");
    symlink("/bin/sleep", &program).unwrap();
    let linked = mac.stand.brew("bin/run");
    symlink(&program, &linked).unwrap();
    let hidden = mac.stand.brew("Cellar/pad/1/libexec/other");
    fs::create_dir_all(hidden.parent().unwrap()).unwrap();
    symlink("/bin/sleep", &hidden).unwrap();
    // As somebody types it who has the folder in `PATH`.
    let typed = PathBuf::from("run");
    for start in [
        program,
        mac.stand.brew("opt/pad/bin/run"),
        hidden,
        linked,
        typed,
    ] {
        let mut running = std::process::Command::new(&start);
        running.env("PATH", mac.stand.brew("bin"));
        let mut running = running.arg("60").spawn().unwrap();
        let refused = mac.refused(&["jq"]);
        running.kill().unwrap();
        running.wait().unwrap();
        assert!(
            refused[0].1.contains("pad can need it, which runs now"),
            "{start:?}: {refused:?}"
        );
        assert_eq!(mac.refused(&["jq"]), []);
    }
}

#[test]
fn a_plan_that_fleet_does_not_understand_is_refused() {
    let mac = Mac::new();
    let good = fs::read_to_string(mac.stand.brew("plan-jq")).unwrap();
    let noise = "==> Downloading https://example.com/jq\nAlready downloaded: /a/b\n\
                 ✔︎ Bottle Manifest jq (2)\n\njq  is already installed but outdated (so it will be upgraded).\n";
    mac.set("plan-jq", &(noise.to_owned() + &good));
    assert_eq!(
        plan(&mac.planned(&["jq"])),
        ["jq: onig 1 2, zed - 5, jq 1 2; pad"]
    );
    for (what, wrong) in [
        ("nothing", String::new()),
        (
            "more",
            good.clone() + "==> Would remove 1 formula:\npad 1\n",
        ),
        ("a cask", good.clone() + "==> Would install 1 cask:\npad\n"),
        (
            "dependents",
            good.clone() + "==> Would upgrade 1 dependent of upgraded formulae:\npad 1 -> 2\n",
        ),
        (
            "fewer than it says",
            good.replace("Would install 1 dep", "Would install 2 dep"),
        ),
        ("more than it says", good.clone() + "pad 1 -> 2\n"),
        (
            "the end is gone",
            good.trim_end().rsplit_once('\n').unwrap().0.into(),
        ),
        (
            "one twice",
            good.clone() + "==> Would install 1 dependency for jq:\nzed 6\n",
        ),
        ("a tap", good.replace("zed 5", "example/tap/zed 5")),
        ("no version", good.replace("zed 5", "zed")),
        ("a path as version", good.replace("zed 5", "zed ../5")),
        (
            "something behind it",
            good.replace("zed 5", "zed 5 (1MB) [keg]"),
        ),
        ("not itself", good.replace("jq 1 -> 2", "jql 1 -> 2")),
        ("no change", good.replace("jq 1 -> 2", "jq 2 -> 2")),
        (
            "for another",
            good.replace("upgrade 1 dependency for jq", "upgrade 1 dependency for gh"),
        ),
        (
            "no number",
            "==> Would install 0 dependencies for jq:\n".to_owned() + &good,
        ),
        ("about another", format!("pad 1{OUTDATED}\n{good}")),
        (
            "more of a bottle",
            "✔︎ Bottle Manifest jq (2) pad (2)\n".to_owned() + &good,
        ),
        (
            "more of a download",
            "==> Downloading a and more\n".to_owned() + &good,
        ),
        ("a line that hides", good.replace("zed 5", "zed\r5")),
        (
            "a sign that hides",
            good.replace("zed 5", "zed 5 \u{1b}[8m"),
        ),
    ] {
        assert_ne!(wrong, good, "{what}");
        mac.set("plan-jq", &wrong);
        // It costs no other tool anything.
        let proposal = mac.propose(&["jq", "gh"]);
        let refused: Vec<_> = proposal.refused.iter().map(|r| &r.what[..]).collect();
        assert_eq!(refused, ["jq"], "{what}");
        assert_eq!(
            plan(&proposal.operation.unwrap()),
            ["gh: gh 1 2; "],
            "{what}"
        );
    }
    mac.set("plan-jq", &good);
    // And one that Homebrew refuses itself.
    mac.set(
        "change",
        "[ \"$4\" = --dry-run ] && { echo 'it is too new' >&2; exit 1; }",
    );
    assert!(mac.refused(&["jq"])[0].1.contains("it is too new"));
}

#[test]
fn only_what_was_approved_is_done() {
    let blocked = |code| [(StepState::Blocked, Some(code))];
    for changes in [
        &["onig 1 3", "zed - 5", "jq 1 2"][..],
        &["onig 1 2", "zed - 5", "jq 1 3"],
        &["onig 1 2", "zed - 5", "more - 1", "jq 1 2"],
        &["onig 1 2", "jq 1 2"],
    ] {
        let mac = Mac::new();
        let operation = mac.planned(&["jq"]);
        mac.will("jq", changes, "exit 0");
        let report = mac.approved(&operation);
        assert_eq!(
            ends(&report),
            blocked(ErrorCode::OutdatedPlan),
            "{changes:?}"
        );
        assert!(mac.changes().is_empty());
    }
    let mac = Mac::new();
    let operation = mac.planned(&["jq"]);
    mac.set("services", r#"[{"name":"pad","status":"started"}]"#);
    assert_eq!(
        ends(&mac.approved(&operation)),
        blocked(ErrorCode::NotPermitted)
    );
    // Not knowing what runs is no yes.
    mac.set("services", "[]");
    let operation = mac.planned(&["jq"]);
    mac.set("services", "it broke");
    assert_eq!(
        ends(&mac.approved(&operation)),
        blocked(ErrorCode::Internal)
    );
    assert!(mac.changes().is_empty());
}

#[test]
fn a_step_leaves_out_what_the_one_before_it_did() {
    let mac = Mac::new();
    mac.will("gh", &["onig 1 2", "gh 1 2"], "exit 0");
    let operation = mac.planned(&["gh", "jq"]);
    assert_eq!(
        plan(&operation),
        [
            "gh: onig 1 2, gh 1 2; pad jq!",
            "jq: onig 1 2, zed - 5, jq 1 2; pad"
        ]
    );
    // After the first one Homebrew has less to say.
    let whole = fs::read_to_string(mac.stand.brew("plan-jq")).unwrap();
    mac.set("plan-less", whole.split_once("(12KB)\n").unwrap().1);
    mac.set(
        "change",
        "[ -e Cellar/onig/2 ] && [ -e plan-less ] && mv plan-less plan-jq",
    );
    let done = mac.approved(&operation);
    assert_eq!(ends(&done), [(StepState::Done, None); 2]);
    // Somebody did it in the meantime.
    let mac = Mac::new();
    let operation = mac.planned(&["gh"]);
    mac.stand.keg("gh", "2", &[]);
    assert_eq!(
        ends(&mac.approved(&operation)),
        [(StepState::Already, None)]
    );
    assert!(mac.changes().is_empty());
}

#[test]
fn what_is_on_the_disk_decides_what_became_of_it() {
    let internal = Some(ErrorCode::Internal);
    let whole = &["onig 1 2", "zed - 5", "jq 1 2"][..];
    let part = &["onig 1 2"][..];
    for (does, end, expected, words) in [
        (
            whole,
            "echo no link >&2; exit 1",
            (StepState::Done, None),
            "no link",
        ),
        (
            &[],
            "exit 0",
            (StepState::Failed, internal),
            "Planned and not changed: onig, zed, jq",
        ),
        (
            &[],
            "echo no network >&2; exit 1",
            (StepState::Failed, internal),
            "",
        ),
        (
            part,
            "echo no network >&2; exit 1",
            (StepState::Failed, internal),
            "There now: onig 2",
        ),
        (
            part,
            "kill -9 $$",
            (StepState::Unknown, Some(ErrorCode::Interrupted)),
            "There now: onig 2",
        ),
    ] {
        let mac = Mac::new();
        let text = fs::read_to_string(mac.stand.brew("plan-jq")).unwrap();
        let operation = mac.planned(&["jq"]);
        mac.will("jq", does, end);
        mac.set("plan-jq", &text);
        let report = mac.approved(&operation);
        assert_eq!(ends(&report), [expected], "{end}");
        let told = said(&report).unwrap_or_default();
        assert!(
            told.contains(words) && told.is_empty() == words.is_empty(),
            "{end}: {told}"
        );
        if expected.0 == StepState::Failed && end.contains("network") {
            assert!(report.error().unwrap().to_string().contains("no network"));
        }
    }
}

#[test]
fn what_changed_without_being_planned_is_told() {
    let mac = Mac::new();
    let operation = mac.planned(&["jq"]);
    let more = mac.moves("pad", "2") + "rm -r Cellar/gh opt/gh\nrm opt/zed; exit 0";
    mac.set(
        "do-jq",
        &fs::read_to_string(mac.stand.brew("do-jq"))
            .unwrap()
            .replace("exit 0", &more),
    );
    let report = mac.approved(&operation);
    assert_eq!(ends(&report), [(StepState::Done, None)]);
    assert_eq!(
        said(&report),
        Some(
            "Changed without being planned: gh is nothing now, pad is 2 now, zed is nothing now. \
              Planned and not changed: zed"
        )
    );
    assert_eq!(report.judged().can_be_partial, Some(vec![true]));
}

/// The tool arrived, but the list of all formulae cannot be read any more.
#[test]
fn an_update_after_which_nobody_can_look_says_so() {
    if rustix::process::geteuid().is_root() {
        return;
    }
    let mac = Mac::new();
    let operation = mac.planned(&["jq"]);
    let does = fs::read_to_string(mac.stand.brew("do-jq")).unwrap();
    mac.set("do-jq", &does.replace("exit 0", "chmod 111 Cellar; exit 0"));
    let report = mac.approved(&operation);
    fs::set_permissions(mac.stand.brew("Cellar"), Permissions::from_mode(0o755)).unwrap();
    assert_eq!(ends(&report), [(StepState::Done, None)]);
    let told = said(&report).unwrap();
    assert!(told.starts_with("Nobody saw what else changed"), "{told}");
    assert_eq!(report.judged().can_be_partial, Some(vec![true]));
}

#[test]
fn after_a_stop_looking_tells_what_became_of_it() {
    for (arrives, state) in [(true, StepState::Done), (false, StepState::Failed)] {
        let mac = Mac::new();
        let operation = mac.planned(&["gh"]);
        mac.set("do-gh", "kill -9 $$");
        assert_eq!(ends(&mac.approved(&operation))[0].0, StepState::Unknown);
        // Homebrew can still be at it.
        assert_eq!(ends(&mac.settled(&operation, 0))[0].0, StepState::Unknown);
        if arrives {
            mac.stand.keg("gh", "2", &[]);
            fs::remove_file(mac.stand.brew("bin/gh")).unwrap();
        }
        let report = mac.settled(&operation, LONG);
        assert_eq!(ends(&report)[0].0, state);
        // The version comes first and the command after it.
        let told = said(&report).unwrap_or_default();
        for words in [
            "brew link gh",
            "Nobody saw whether what uses it still works",
        ] {
            assert_eq!(told.contains(words), arrives, "{told}");
        }
        assert_eq!(mac.changes().len(), 1);
    }
}

#[test]
fn a_tool_that_something_else_manages_is_not_taken_over() {
    let mac = Mac::new();
    mac.stand.program("private/.local/bin/jq");
    mac.stand
        .formula("fd", "2", &["1"], json!({"pinned": true}));
    mac.stand.formula("ok", "1", &["1"], json!({}));
    let names = ["jq", "fd", "ok", "typo", "gh", "again gh gh"];
    let refused = mac.refused(&names);
    let whats: Vec<_> = refused.iter().map(|(what, _)| &what[..]).collect();
    assert_eq!(whats, ["jq", "fd", "typo"]);
    assert!(refused[0].1.contains(".local/bin/jq"), "{refused:?}");
    assert!(refused[1].1.contains("brew unpin fd"), "{refused:?}");
    assert_eq!(plan(&mac.planned(&names)), ["gh: gh 1 2; "]);
    // Without names nobody asked for that one.
    let all = Wish::UpdateTools {
        tools: names.map(tool).into(),
        is_all: true,
    };
    let refused = mac.propose_for(&all).unwrap().refused.into_iter();
    assert_eq!(refused.map(|r| r.what).collect::<Vec<_>>(), ["fd", "typo"]);
}

#[test]
fn planning_stops_when_nobody_waits_and_that_refuses_nothing() {
    let mac = Mac::new();
    mac.set("change", "[ \"$4\" = --dry-run ] && sleep 15");
    let gone = || Error::new(ErrorCode::NotReachable, "gone");
    let mut tell = |_| match mac.stand.calls().iter().any(|c| c.ends_with("--dry-run")) {
        true => Err(gone()),
        false => Ok(()),
    };
    let ended = propose(
        &mac.store,
        &mac.hands(),
        &update(&["gh"]),
        &clock,
        &mut tell,
    );
    assert_eq!(ended.unwrap_err(), gone());
}

#[test]
fn the_program_updates_only_tools_of_the_configuration() {
    let world = World::new();
    world.configure(&[("[profiles.work]", &format!("{TOOLS}[profiles.work]"))]);
    let unknown = world.error(&["tools", "update", "no-such-tool", "typo", "--dry-run"]);
    assert_eq!(unknown.0, ErrorCode::InvalidValue);
    for args in [&["tools", "--dry-run"][..], &["tools", "upgrade"]] {
        assert_eq!(world.error(args).0, ErrorCode::Usage, "{args:?}");
    }
    // This home folder has no list of versions, so nothing can be planned.
    let (code, _) = world.error(&["tools", "update", "--dry-run"]);
    let is_right = [ErrorCode::NotInstalled, ErrorCode::Unreadable].contains(&code);
    assert!(is_right, "{code}");
}

#[test]
fn a_pairing_without_these_changes_is_refused() {
    let two = Two::new();
    two.pair();
    two.configure(&[("[profiles.work]", &format!("{TOOLS}[profiles.work]"))]);
    let file = two.laptop.root().join("pairing.json");
    let text = fs::read_to_string(&file).unwrap();
    let args = ["tools", "update", "--target", "laptop", "--dry-run"];
    assert_ne!(two.desk.error(&args).0, ErrorCode::NotPermitted);
    let old = text.replace(r#","update-tools""#, "");
    assert_ne!(old, text);
    fs::write(&file, old).unwrap();
    assert_eq!(two.desk.error(&args).0, ErrorCode::NotPermitted);
}

#[test]
fn what_is_outdated_itself_can_stop_working_and_the_plan_says_so() {
    let mac = Mac::new();
    mac.stand.formula("old", "2", &["1"], json!({}));
    mac.stand.keg("old", "1", &["onig"]);
    // Homebrew does not tell about this one.
    mac.stand.keg("tapped", "1", &["onig"]);
    let operation = mac.planned(&["jq"]);
    assert_eq!(
        plan(&operation),
        ["jq: onig 1 2, zed - 5, jq 1 2; pad old! tapped!"]
    );
}

/// `linkage` ends with 1 for these.
const LACKS: &str = "echo 'System libraries:'; echo '  /usr/lib/a.dylib'; \
    echo 'Missing libraries:'; echo '  /x/libonig.5.dylib'; exit 1";

#[test]
fn what_does_not_work_any_more_after_it_is_told() {
    let after = |words: &str| format!("[ -e Cellar/onig/2 ] || exit 0; {words}");
    let broken = "BROKEN NOW, because a library is gone: pad. 'brew upgrade NAME' can help";
    let unseen = "Nobody could see whether these still work: pad";
    let refused = "echo 'Error: Refusing to load formula pad' >&2; exit 1";
    for (linkage, expected) in [
        (after(LACKS), Some(broken)),
        // This one did not find it before either, and that is not of this step.
        (LACKS.to_owned(), None),
        // But then it lacks more.
        (
            format!(
                "{}; {LACKS}",
                "[ -e Cellar/onig/2 ] && echo 'Broken dependencies:' && echo '  onig'"
            ),
            Some(broken),
        ),
        (refused.to_owned(), Some(unseen)),
        (after(refused), Some(unseen)),
        // Of a long error only the end is left.
        (after("exit 1"), Some(unseen)),
        (after("kill -9 $$"), Some(unseen)),
        (
            "echo 'System libraries:'; echo '  /usr/lib/a.dylib'".to_owned(),
            None,
        ),
    ] {
        let mac = Mac::new();
        mac.set("linkage-pad", &linkage);
        let report = mac.approved(&mac.planned(&["jq"]));
        assert_eq!(ends(&report), [(StepState::Done, None)]);
        assert_eq!(said(&report), expected, "{linkage}");
    }
    // The tool itself, also if Homebrew says that it went wrong.
    let mac = Mac::new();
    mac.set("linkage-jq", &after(LACKS));
    let text = fs::read_to_string(mac.stand.brew("do-jq")).unwrap();
    let text = text.replace("exit 0", "echo no link >&2; exit 1");
    let operation = mac.planned(&["jq"]);
    mac.set("do-jq", &text);
    let report = mac.approved(&operation);
    let told = said(&report).unwrap();
    assert!(
        told.contains("BROKEN NOW, because a library is gone: jq."),
        "{told}"
    );
    assert!(told.contains("no link"), "{told}");
}

#[test]
fn what_nobody_could_see_does_not_hide_the_rest() {
    let mac = Mac::new();
    for number in 1..=40 {
        let name = format!("a-neighbour-{number:02}");
        mac.stand.keg(&name, "1", &["onig"]);
        mac.set(&format!("linkage-{name}"), "exit 1");
    }
    let operation = mac.planned(&["jq"]);
    let text = fs::read_to_string(mac.stand.brew("do-jq")).unwrap();
    let more = "rm -r Cellar/gh opt/gh; exit 0";
    mac.set("do-jq", &text.replace("exit 0", more));
    assert_eq!(
        said(&mac.approved(&operation)),
        Some(
            "Changed without being planned: gh is nothing now. Nobody could see whether these \
             still work: a-neighbour-01, a-neighbour-02, a-neighbour-03 and 37 more"
        )
    );
}

#[test]
fn what_broke_before_a_stop_is_still_told_when_it_is_done_after_all() {
    let mac = Mac::new();
    let operation = mac.planned(&["jq"]);
    mac.set(
        "linkage-pad",
        &format!("[ -e Cellar/onig/2 ] || exit 0; {LACKS}"),
    );
    let onig = mac.moves("onig", "2");
    mac.set("do-jq", &format!("{onig}kill -9 $$"));
    assert_eq!(ends(&mac.approved(&operation))[0].0, StepState::Unknown);
    mac.stand.keg("jq", "2", &["onig"]);
    let report = mac.settled(&operation, LONG);
    assert_eq!(ends(&report), [(StepState::Done, None)]);
    let told = said(&report).unwrap();
    for words in [
        "Nobody saw whether",
        "BROKEN NOW, because a library is gone: pad.",
    ] {
        assert!(told.contains(words), "{told}");
    }
}

/// Homebrew reads it too, and it goes before what Fleet says.
#[test]
fn settings_of_homebrew_that_undo_those_of_fleet_are_refused() {
    let mac = Mac::new();
    for place in ["brew/etc/homebrew", "private/.homebrew"] {
        let file = mac.stand.world.path(place).join("brew.env");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            "# HOMEBREW_NO_ASK=\nHOMEBREW_NO_EMOJI=1\nHOMEBREW_NO_ASKING=1\n",
        )
        .unwrap();
        let operation = mac.planned(&["gh"]);
        for line in [
            "HOMEBREW_NO_INSTALL_CLEANUP=",
            "  HOMEBREW_NO_AUTO_UPDATE=0",
            "HOMEBREW_NO_INSTALL_UPGRADE=1",
            "HOMEBREW_FORCE_API_AUTO_UPDATE=1",
            "HOMEBREW_XDG_CONFIG_HOME=/x",
        ] {
            fs::write(&file, format!("HOMEBREW_NO_EMOJI=1\n{line}\n")).unwrap();
            let refused = mac.propose_for(&update(&["gh"])).unwrap_err();
            assert_eq!(refused.code, ErrorCode::NotPermitted, "{place} {line}");
            let name = line.trim().split('=').next().unwrap();
            assert!(refused.to_string().contains(name), "{refused}");
        }
        let blocked = mac.approved(&operation);
        let expected = (StepState::Blocked, Some(ErrorCode::NotPermitted));
        assert_eq!(ends(&blocked), [expected], "{place}");
        fs::remove_file(file).unwrap();
    }
    assert!(mac.changes().is_empty());
}

#[test]
fn a_tool_of_a_version_manager_is_not_missing() {
    for path in [
        ".volta/bin/fd",
        ".local/share/mise/shims/fd",
        ".asdf/shims/fd",
        ".pyenv/shims/fd",
        ".nvm/versions/node/v24.1.0/bin/fd",
    ] {
        let mac = Mac::new();
        mac.stand.formula("fd", "3", &[], json!({}));
        let there = mac.stand.program(&format!("private/{path}"));
        let found = mac.stand.one(tool("fd"));
        assert_eq!(found.state, State::Elsewhere, "{path}");
        assert_eq!(found.found.unwrap().path, there.display().to_string());
        assert!(mac.refused(&["fd"])[0].1.contains(path));
    }
}

#[test]
fn nothing_is_done_if_more_can_go_wrong_than_was_approved() {
    let outdated = Some(ErrorCode::OutdatedPlan);
    let refused = Some(ErrorCode::NotPermitted);
    let another = |mac: &Mac| {
        mac.stand.formula("another", "1", &["1"], json!({}));
        mac.stand.keg("another", "1", &["onig"]);
    };
    let older = |mac: &Mac| {
        let file = mac.stand.brew("formulae/pad");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(
            file,
            text.replace(r#""outdated":false"#, r#""outdated":true"#),
        )
        .unwrap();
    };
    let taken = |mac: &Mac| drop(mac.stand.program("private/.local/bin/jq"));
    for (change, code) in [
        (&another as &dyn Fn(&Mac), outdated),
        (&older, outdated),
        (&taken, refused),
    ] {
        let mac = Mac::new();
        let operation = mac.planned(&["jq"]);
        change(&mac);
        assert_eq!(
            ends(&mac.approved(&operation)),
            [(StepState::Blocked, code)]
        );
        assert!(mac.changes().is_empty());
    }
    // With less it is no worse.
    let mac = Mac::new();
    let operation = mac.planned(&["jq"]);
    mac.stand.keg("pad", "1", &[]);
    assert_eq!(ends(&mac.approved(&operation)), [(StepState::Done, None)]);
}

#[test]
fn a_version_without_its_command_is_told() {
    let mac = Mac::new();
    let operation = mac.planned(&["gh"]);
    mac.set("do-gh", &(mac.moves("gh", "2") + "rm bin/gh; exit 0"));
    let report = mac.approved(&operation);
    assert_eq!(ends(&report), [(StepState::Done, None)]);
    let expected = "The command gh does not lead to it. 'brew link gh' can help";
    assert_eq!(said(&report), Some(expected));
}

#[test]
fn half_a_change_is_told_when_homebrew_fails() {
    let mac = Mac::new();
    let operation = mac.planned(&["jq"]);
    mac.set(
        "do-jq",
        &(mac.moves("pad", "2") + "echo no network >&2; exit 1"),
    );
    let report = mac.approved(&operation);
    assert_eq!(
        ends(&report),
        [(StepState::Failed, Some(ErrorCode::Internal))]
    );
    let error = report.error().unwrap().to_string();
    for words in ["Changed without being planned: pad is 2 now", "no network"] {
        assert!(error.contains(words), "{error}");
    }
}

#[test]
fn an_older_version_next_to_it_can_need_it_too() {
    let mac = Mac::new();
    // Whichever is read first.
    mac.stand.keg("both", "1", &["onig"]);
    mac.stand.keg("both", "2", &[]);
    mac.stand.keg("either", "1", &[]);
    mac.stand.keg("either", "2", &["onig"]);
    assert!(plan(&mac.planned(&["jq"]))[0].ends_with("; pad both! either!"));
}

#[test]
fn an_old_name_in_a_receipt_is_the_formula_of_now() {
    let mac = Mac::new();
    mac.stand.keg("older", "1", &["oniguruma"]);
    symlink("../Cellar/onig/1", mac.stand.brew("opt/oniguruma")).unwrap();
    assert!(plan(&mac.planned(&["jq"]))[0].ends_with("; pad older!"));
}

#[test]
fn homebrew_that_does_not_end_is_stopped() {
    let mac = Mac::new();
    let operation = mac.planned(&["gh"]);
    mac.set("do-gh", "sleep 5");
    let mut hands = mac.hands();
    hands.brew.limit = Duration::from_secs(1);
    let approval = Approval::confirmed(&operation, clock());
    let report = carry_out(&mac.store, &hands, &approval, &clock, &mut |_| ()).unwrap();
    assert_eq!(ends(&report)[0].0, StepState::Unknown);
    let error = report.error().unwrap();
    assert_eq!(error.code, ErrorCode::TimedOut, "{error}");
}
