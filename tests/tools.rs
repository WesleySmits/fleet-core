//! `fleet tools`: what Homebrew has of the tools in the configuration, and what else is
//! there. A script stands for `brew`, in a folder of the test. The real one is never
//! started: the program itself is only asked here with a home folder without a list of
//! versions, and then it does not ask Homebrew anything.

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

use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use fleet::config::Report;
use fleet::contract::decode;
use fleet::error::{Error, ErrorCode};
use fleet::look::{Here, Question};
use fleet::measure::clock;
use fleet::model::{DevTool, SourceState};
use fleet::tools::{Brew, Manager, State, ToolState, Tools, read};
use route::{Two, perform};
use serde_json::{Value, json};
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
            "#!/bin/sh\ncd '{}' || exit 9\necho \"$*\" >>calls\nenv >environment\n\
             [ -e change ] && . ./change\nshift 3\n\
             for name; do [ -e \"formulae/$name\" ] || {{\n\
             echo \"Error: No available formula with the name \\\"$name\\\".\" >&2; exit 1; }}; done\n\
             printf '{{\"casks\":[],\"formulae\":['\ncomma=\n\
             for name; do printf \"$comma\"; cat \"formulae/$name\"; comma=,; done\nprintf ']}}'\n",
            folder.display()
        );
        stand.program("brew/bin/brew");
        fs::write(stand.brew("bin/brew"), script).unwrap();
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
        let brew = Brew {
            prefixes: vec![self.world.path("brew-that-is-not-there"), self.brew("")],
        };
        let home = self.world.path("private");
        let here = Here {
            root: &self.world.root(),
            home: Some(&home),
            clock,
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
        let calls = fs::read_to_string(self.brew("calls")).unwrap_or_default();
        calls.lines().map(str::to_owned).collect()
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
    let environment = fs::read_to_string(stand.brew("environment")).unwrap();
    for name in [
        "NO_AUTO_UPDATE",
        "NO_ANALYTICS",
        "NO_INSTALL_CLEANUP",
        "NO_INSTALL_UPGRADE",
    ] {
        let line = format!("HOMEBREW_{name}=1");
        assert!(
            environment.lines().any(|l| l == line),
            "{line}: {environment}"
        );
    }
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
        decode::<Error>(&json.stdout).unwrap().code,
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
