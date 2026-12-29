//! `fleet add`: from a computer that `ssh` can reach to one with the skills on it, over the
//! real `ssh` and `sshd`.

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
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use fleet::add::{Added, Step};
use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode, quoted};
use fleet::failure::{Began, Failure};
use fleet::model::*;
use fleet::version::platform;
use route::*;
use talk::*;
use terminal::{Done, Terminal, code_in, names};
use world::*;

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

/// `desk` has a configuration for itself, and `laptop` has Fleet, Claude Code and Codex.
/// They never spoke.
struct Case {
    two: Two,
}

impl Case {
    fn new() -> Self {
        let two = Two::new();
        let text = format!(
            "# Mine.\nschema = 1\nowner = \"alice\"\n\n[targets.desk]\nplatform = \"{}\"\n\
             transport = \"local\"\nprofiles = [\"work\"]\n\n[targets.desk.products.codex]\n\
             skills = \"{}\"\n\n[profiles.work]\nskills = [\"{SKILL}\"]",
            platform(),
            two.desk.path("private/.agents/skills").display()
        );
        fs::write(two.desk.path("fleet.toml"), text).unwrap();
        for folder in [".codex", ".claude", ".local/bin"] {
            fs::create_dir_all(two.laptop.path("private").join(folder)).unwrap();
        }
        let case = Self { two };
        symlink(env!("CARGO_BIN_EXE_fleet"), case.program()).unwrap();
        case
    }

    /// Below the home folder of the laptop.
    fn home(&self, below: &str) -> PathBuf {
        self.two.laptop.path("private").join(below)
    }

    /// What the shell on the other computer runs first. `sshd` starts it, and it reads one
    /// of these, whichever shell it is.
    fn startup(&self, text: &str) {
        for name in [".zshenv", ".bashrc"] {
            fs::write(self.home(name), text).unwrap();
        }
    }

    fn program(&self) -> PathBuf {
        self.home(".local/bin/fleet")
    }

    /// From now on Fleet on the laptop first does this. `$1` is its command.
    fn first(&self, job: &str) {
        fs::remove_file(self.program()).unwrap();
        let text = format!(
            "#!/bin/sh\n# fleet.run-report\n{job}\nexec '{}' \"$@\"\n",
            env!("CARGO_BIN_EXE_fleet")
        );
        fs::write(self.program(), text).unwrap();
        chmod(&self.program(), 0o755);
    }

    fn config(&self) -> String {
        fs::read_to_string(self.two.desk.path("fleet.toml")).unwrap()
    }

    fn command_for(&self, host: &str, more: &[&str]) -> Command {
        let config = self.two.ssh("config");
        let args = ["add", host, "--ssh-config", config.to_str().unwrap()];
        self.two.desk.command(&[&args, more].concat())
    }

    fn add_to(&self, host: &str, more: &[&str]) -> Output {
        let out = self
            .command_for(host, &[more, &["--json"]].concat())
            .output()
            .unwrap();
        self.two.hide_stored();
        self.two.print(stdout(&out) + &stderr(&out));
        out
    }

    fn add(&self, more: &[&str]) -> Output {
        self.add_to("laptop", more)
    }

    /// Asks for the code first, as an agent does.
    fn add_with_yes(&self) -> (Output, Output) {
        let asked = self.add(&[]);
        let code = code_in(&asked);
        (asked, self.add(&["--yes", &code]))
    }

    fn typed(&self, meanwhile: impl FnOnce(), keys: &str) -> Done {
        let terminal = Terminal::start(self.command_for("laptop", &["--json"]));
        assert!(terminal.wait(), "{:?}", terminal.end());
        meanwhile();
        terminal.answer(keys);
        let done = terminal.end();
        self.two.hide_stored();
        self.two.print(done.text());
        done
    }

    /// Everything that `fleet add` may not touch before a yes.
    fn all(&self) -> Vec<String> {
        let mut all = snapshot(&self.two.laptop.path("private"));
        all.extend(self.two.settings());
        all.push(self.config());
        // The state folder there, with what looking does not change.
        all.extend(self.two.desk.state());
        all
    }

    /// Paired, configured, and the skills are there.
    fn check(&self) {
        let paired = self.two.paired().expect("a pairing here");
        let there = self.two.pairing().expect("a pairing there");
        assert_eq!(paired.enrolment.pairing, there.id);
        assert_eq!(paired.secret.as_ref(), there.secret.as_ref());
        assert_eq!(there.changes, Change::ALL);
        let desired = self.two.desired();
        let laptop = &desired.targets[&id()];
        paired
            .enrolment
            .check(&id(), &desired.owner, laptop)
            .unwrap();
        for folder in [".agents/skills", ".claude/skills"] {
            let found = names(&self.home(folder));
            assert_eq!(found, ["format-note", "other"], "{folder}");
        }
        assert!(!self.two.laptop.root().join("offer.json").exists());
    }
}

fn added(out: &Output) -> Added {
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"))
}

fn failed(out: &Output) -> Error {
    let failure: Failure = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    is_honest(&failure);
    let error = failure.error;
    let exit = i32::from(error.code.exit_code());
    assert_eq!(out.status.code(), Some(exit), "{out:?}");
    error
}

/// Gives the laptop another installation of Fleet.
fn installed(case: &Case, number: u8) {
    let identity = Identity {
        target: id(),
        owner: "alice".parse().unwrap(),
        instance: InstanceId::from_random([number; 16]),
    };
    let root = case.two.laptop.root();
    fs::create_dir_all(&root).unwrap();
    chmod(&root, 0o700);
    fs::write(root.join("identity.json"), encode(&identity).unwrap()).unwrap();
    chmod(&root.join("identity.json"), 0o600);
}

fn paths(pairs: &[(&str, PathBuf)]) -> std::collections::BTreeMap<ProductId, String> {
    let pair = |(name, path): &(&str, PathBuf)| {
        let path = path.to_str().unwrap().to_owned();
        (name.parse().unwrap(), path)
    };
    pairs.iter().map(pair).collect()
}

#[test]
fn one_yes_pairs_configures_and_places_the_skills() {
    let case = Case::new();
    let (config, settings) = (case.config(), case.two.settings());
    let done = case.typed(|| (), "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    assert_eq!(done.screen.matches("Type yes").count(), 1);
    // First which computer and what comes there, and only then the rights.
    let mut rest = &*done.screen;
    for part in [
        "The computer behind 'ssh laptop'",
        "This is placed there:",
        "  2 skills: example/format-note, example/other\r\n",
        case.home(".claude/skills").to_str().unwrap(),
        case.home(".agents/skills").to_str().unwrap(),
        "New in ",
        "  [targets.laptop]\r\n",
        "  profiles = [\"work\"]\r\n",
        "without a question there",
        case.home(".claude/CLAUDE.md").to_str().unwrap(),
        "stop Docker containers",
        "changes that no commit has",
        "such a backup back",
        "CANNOT BE UNDONE and asks you here each time",
        "remove local Time Machine snapshots",
        "remove such snapshots to make room",
        "delete build folders and caches",
        "remove Git worktrees",
        "let Homebrew install and update",
        "fleet pair revoke",
        "Type yes to add laptop.",
    ] {
        let at = rest.find(part);
        let at = at.unwrap_or_else(|| panic!("{part}: {}", done.screen));
        rest = &rest[at + part.len()..];
    }
    assert!(!done.screen.contains("{") && !done.screen.contains("replaces it"));
    let answer: Added = decode(&done.stdout).unwrap();
    assert_eq!(answer.target, id());
    assert_eq!(answer.steps, [Step::Paired, Step::Configured]);
    assert_eq!(
        answer.computer.home,
        case.home("").to_str().unwrap().trim_end_matches('/')
    );

    case.check();
    let text = case.config();
    let lines = text
        .strip_prefix(&config)
        .unwrap_or_else(|| panic!("{text}"));
    for line in lines.lines().filter(|line| !line.is_empty()) {
        assert!(done.screen.contains(&format!("  {line}\r\n")), "{line}");
    }
    let folders = [
        ("claude", case.home(".claude/skills")),
        ("codex", case.home(".agents/skills")),
    ];
    let desired = case.two.desired();
    assert_eq!(desired.targets[&id()].products, paths(&folders));
    let there = case.two.pairing().unwrap();
    assert_eq!(there.products, paths(&folders));
    // The configuration has none yet, and they may come without a new yes.
    let files = [
        ("claude", case.home(".claude/CLAUDE.md")),
        ("codex", case.home(".codex/AGENTS.md")),
    ];
    assert_eq!(there.instructions, paths(&files));
    assert_eq!(case.two.settings(), settings);

    // Again, there is nothing to ask and nothing to do.
    let pairings = || {
        let there = fs::read(case.two.laptop.root().join("pairing.json")).unwrap();
        let here = fs::read(case.two.desk.root().join("paired/laptop.json")).unwrap();
        // Not compared as a whole in an error, because the secret is in both.
        [there, here].map(|bytes| Digest::of(&bytes))
    };
    let before = pairings();
    let again = added(&case.add(&[]));
    assert!(again.steps.is_empty(), "{again:?}");
    assert_eq!(again.sync.id, None);
    assert_eq!((case.config(), pairings()), (text, before));
}

#[test]
fn an_agent_can_pass_on_the_yes_and_nothing_changes_before_that() {
    let case = Case::new();
    let before = case.all();
    let out = case.add(&[]);
    assert_eq!(failed(&out).code, ErrorCode::ApprovalRequired);
    assert!(stderr(&out).contains("This is placed there:"));
    assert_eq!(case.all(), before);
    let other = failed(&case.add(&["--yes", "00000000"]));
    assert_eq!(other.code, ErrorCode::NotApproved);
    let done = case.typed(|| (), "no\n");
    assert_eq!(done.error(), ErrorCode::NotApproved);
    assert_eq!(case.all(), before);

    added(&case.add(&["--yes", &code_in(&out)]));
    case.check();
}

/// The question does not say all of these.
#[test]
fn a_yes_is_for_that_installation_and_for_what_goes_there() {
    let case = Case::new();
    let code = || code_in(&case.add(&[]));
    let first = code();
    assert_eq!(code(), first);
    let (file, config) = (case.two.desk.path("fleet.toml"), case.config());
    let changes: [&dyn Fn(); 4] = [
        &|| installed(&case, 1),
        &|| installed(&case, 2),
        // The new target gets the same profiles.
        &|| {
            let more = config.replace("[\"work\"]", "[\"work\", \"more\"]");
            let more = format!("{more}\n\n[profiles.more]\nskills = [\"{SKILL}\"]\n");
            fs::write(&file, more).unwrap();
        },
        &|| fs::create_dir(case.home(".gemini")).unwrap(),
    ];
    let mut codes = vec![first];
    for change in changes {
        change();
        let new = code();
        assert!(!codes.contains(&new), "{codes:?}");
        codes.push(new);
    }
    let old = failed(&case.add(&["--yes", &codes[0]]));
    assert_eq!(old.code, ErrorCode::NotApproved);
    assert!(case.two.pairing().is_none());
}

/// What is not in the list does not go there, whoever said yes.
#[test]
fn a_skill_that_changes_after_the_list_needs_another_yes() {
    let case = Case::new();
    let (config, lock) = (case.config(), case.two.desk.path("fleet.lock"));
    // Another skill requires this one.
    let file = case.two.desk.path("src/other/SKILL.md");
    let pins = fs::read(&lock).unwrap();
    let is_untouched = || {
        assert!(case.two.pairing().is_none() && case.two.paired().is_none());
        assert_eq!(case.config(), config);
        assert_eq!(fs::read(&lock).unwrap(), pins);
        assert!(!case.home(".agents/skills").exists());
    };
    let code = code_in(&case.add(&[]));
    fs::write(&file, "Changed.\n").unwrap();
    let old = failed(&case.add(&["--yes", &code]));
    assert_eq!(old.code, ErrorCode::NotApproved);
    is_untouched();

    let done = case.typed(|| fs::write(&file, "Again.\n").unwrap(), "yes\n");
    assert_eq!(done.error(), ErrorCode::Busy);
    assert!(done.text().contains("Nothing was changed"), "{done:?}");
    is_untouched();

    // While it pairs. After that every sync would place it.
    case.first(&format!(
        "[ \"$1\" = worker ] && ! [ -e {0} ] && {{ : >{0}; echo Late. >{1}; }}",
        case.two.desk.path("once").display(),
        file.display()
    ));
    let error = failed(&case.add_with_yes().1);
    assert_eq!(error.code, ErrorCode::Busy, "{error}");
    assert!(error.to_string().contains("changed after the list"));
    assert_eq!(case.config(), config);
    assert_eq!(fs::read(&lock).unwrap(), pins);

    assert_eq!(added(&case.add_with_yes().1).steps, [Step::Configured]);
    case.check();
    let placed = case.home(".agents/skills/other/SKILL.md");
    assert_eq!(fs::read_to_string(placed).unwrap(), "Late.\n");
}

#[test]
fn the_list_says_what_each_tool_gets_and_only_that_is_pinned() {
    let case = Case::new();
    let desk = &case.two.desk;
    // Codex has a profile that no other tool has, and nobody has the last one.
    let config = case
        .config()
        .replace(
            "[targets.desk.products.codex]\n",
            "[targets.desk.products.codex]\nprofiles = [\"more\"]\n",
        )
        .replace(SKILL, "example/other");
    let config = format!(
        "{config}\n\n[profiles.more]\nskills = [\"{SKILL}\"]\n\n[profiles.spare]\n\
         skills = [\"example/spare\"]\n"
    );
    fs::write(desk.path("fleet.toml"), config).unwrap();
    let lock = fs::read_to_string(desk.path("fleet.lock")).unwrap();
    let (rest, other) = lock.rsplit_once("[[package]]").unwrap();
    let spare = other
        .replace("example/other", "example/spare")
        .replace("src/other", "src/spare");
    let old = format!("[[package]]{spare}");
    fs::write(
        desk.path("fleet.lock"),
        format!("{rest}[[package]]{other}\n{old}"),
    )
    .unwrap();
    run(
        "/bin/cp",
        &[
            "-Rp",
            desk.path("src/other").to_str().unwrap(),
            desk.path("src/spare").to_str().unwrap(),
        ],
    );
    for name in ["other", "spare"] {
        fs::write(desk.path("src").join(name).join("SKILL.md"), "New.\n").unwrap();
    }

    let (asked, out) = case.add_with_yes();
    let text = stderr(&asked);
    let list = |line: &str, tool: &str, folder: &str| {
        format!(
            "  {line}\n    for {tool} in {}\n",
            quoted(case.home(folder).to_str().unwrap())
        )
    };
    for part in [
        list("1 skill: example/other", "claude", ".claude/skills"),
        list(
            "2 skills: example/format-note, example/other",
            "codex",
            ".agents/skills",
        ),
    ] {
        assert!(text.contains(&part), "{part}: {text}");
    }
    assert!(!text.contains("spare"), "{text}");
    let answer = added(&out);
    let pinned: Vec<_> = answer
        .sync
        .pinned
        .iter()
        .map(|it| it.name.as_str())
        .collect();
    assert_eq!(pinned, ["example/other"]);
    let lock = fs::read_to_string(desk.path("fleet.lock")).unwrap();
    assert!(lock.ends_with(&old), "{lock}");
    assert_eq!(names(&case.home(".claude/skills")), ["other"]);
    assert_eq!(
        names(&case.home(".agents/skills")),
        ["format-note", "other"]
    );
}

/// Then nothing says which skills this computer has.
#[test]
fn without_a_target_for_this_computer_the_only_profile_is_used() {
    let without = |profiles: &str| {
        let case = Case::new();
        let text = format!("schema = 1\nowner = \"alice\"\n{profiles}");
        fs::write(case.two.desk.path("fleet.toml"), text).unwrap();
        case
    };
    let work = format!("\n[profiles.work]\nskills = [\"{SKILL}\"]\n");
    let case = without(&work);
    let (asked, out) = case.add_with_yes();
    assert!(stderr(&asked).contains("  profiles = [\"work\"]\n"));
    added(&out);
    case.check();

    // Only general instructions, so there is no skill to choose.
    let case = without("");
    let general = case.two.desk.path("general.md");
    fs::write(&general, "Be kind.\n").unwrap();
    let table = format!(
        "\n[targets.desk]\nplatform = \"{}\"\ntransport = \"local\"\nprofiles = []\n\n\
         [targets.desk.products.codex]\nskills = \"{}\"\n\n\
         [targets.desk.products.codex.instructions]\nfile = \"{}\"\nparts = [\"general.md\"]\n",
        platform(),
        case.two.desk.path("private/.agents/skills").display(),
        case.two.desk.path("private/.codex/AGENTS.md").display()
    );
    fs::write(case.two.desk.path("fleet.toml"), case.config() + &table).unwrap();
    // Also if the other computer does not have that tool.
    let there = [".codex", ".codex-off"].map(|name| case.home(name));
    fs::rename(&there[0], &there[1]).unwrap();
    let asked = case.add(&[]);
    assert_eq!(failed(&asked).code, ErrorCode::ApprovalRequired);
    assert!(!stderr(&asked).contains("general instructions, which"));
    fs::rename(&there[1], &there[0]).unwrap();
    let (asked, out) = case.add_with_yes();
    let list = stderr(&asked);
    assert!(
        list.contains("  no skill") && list.contains("  profiles = []\n"),
        "{list}"
    );
    added(&out);
    let placed = fs::read_to_string(case.home(".codex/AGENTS.md")).unwrap();
    assert_eq!(placed, "Be kind.\n");
    assert!(names(&case.home(".agents/skills")).is_empty());

    // It does not guess, and asks nothing.
    let refused = |case: &Case| {
        let before = case.all();
        let out = case.add(&[]);
        let error = failed(&out);
        assert_eq!(error.code, ErrorCode::InvalidValue, "{error}");
        assert_eq!(case.all(), before);
        (error.to_string(), stderr(&out))
    };
    let (_, told) = refused(&without(""));
    assert!(told.contains("[profiles.main]"), "{told}");
    let case = without(&format!(
        "{work}\n[profiles.home]\nskills = [\"example/other\"]\n"
    ));
    let (error, told) = refused(&case);
    assert!(error.contains("home, work"), "{error}");
    let lines = &told[told
        .find("[targets.laptop]")
        .unwrap_or_else(|| panic!("{told}"))..];
    let own = lines.replace("[\"home\", \"work\"]", "[\"work\"]");
    assert_ne!(own, lines);
    let config = format!("{}\n{own}", case.config());
    fs::write(case.two.desk.path("fleet.toml"), config).unwrap();
    assert_eq!(added(&case.add_with_yes().1).steps, [Step::Paired]);
    case.check();
}

/// A name can lead to another computer at any time.
#[test]
fn another_computer_behind_the_same_name_gets_nothing() {
    let case = Case::new();
    installed(&case, 6);
    let config = case.config();
    let there = std::cell::RefCell::new(Vec::new());
    let swap = || {
        installed(&case, 7);
        *there.borrow_mut() = snapshot(&case.two.laptop.path("private"));
    };
    let done = case.typed(swap, "yes\n");
    assert_eq!(done.error(), ErrorCode::WrongTarget, "{done:?}");
    assert!(done.text().contains("another computer"), "{done:?}");
    assert_eq!(
        snapshot(&case.two.laptop.path("private")),
        there.into_inner()
    );
    assert!(case.two.paired().is_none());
    assert_eq!(case.config(), config);
}

/// They wait, so none of them places something before `fleet add` does.
#[test]
fn syncs_at_the_same_time_all_go_well() {
    let case = Case::new();
    fs::create_dir_all(case.two.desk.path("private/.agents/skills")).unwrap();
    // The first one ever gives this computer its ID, and a yes is for that too.
    case.two.fleet(&case.two.desk, &["sync"]);
    let yes = code_in(&case.add(&[]));
    let is_done = AtomicBool::new(false);
    thread::scope(|threads| {
        for _ in 0..3 {
            threads.spawn(|| {
                while !is_done.load(Ordering::Relaxed) {
                    let out = case.two.desk.fleet(&["sync", "--json"]);
                    assert_eq!(out.status.code(), Some(0), "{out:?}");
                }
            });
        }
        let out = case.add(&["--yes", &yes]);
        is_done.store(true, Ordering::Relaxed);
        let answer = added(&out);
        assert_eq!(answer.sync.computers[0].skills.len(), 2, "{answer:?}");
        assert!(answer.sync.id.is_some());
    });
    case.check();
}

/// Not on a screen, and not in an error when the answer with it is damaged.
#[test]
fn nobody_sees_the_code_of_the_pairing() {
    let case = Case::new();
    let kept = case.home("kept");
    let keep = |end: &str| {
        let kept = kept.display();
        let fleet = env!("CARGO_BIN_EXE_fleet");
        format!("if [ \"$1\" = pair ]; then '{fleet}' \"$@\" >{kept}; {end}; exit; fi")
    };
    let hide = || {
        let invited: fleet::pair::Invited = decode(&fs::read(&kept).unwrap()).unwrap();
        case.two.hide(invited.code.shown());
        // In a document it has no dashes.
        let code = serde_json::to_string(&invited.code).unwrap();
        case.two.hide(code.trim_matches('"').into());
    };
    for damage in ["head -c 300", "sed s/pair-invited/pair-other/", "tr -d '}'"] {
        case.first(&keep(&format!("{damage} {}", kept.display())));
        // Only this one reads no file by itself.
        if damage.starts_with("tr") {
            case.first(&keep(&format!("{damage} <{}", kept.display())));
        }
        let (_, out) = case.add_with_yes();
        assert_eq!(failed(&out).code, ErrorCode::InvalidMessage, "{damage}");
        hide();
        assert!(case.two.pairing().is_none() && case.two.paired().is_none());
    }
    case.first(&keep(&format!("cat {}", kept.display())));
    added(&case.add_with_yes().1);
    hide();
    fs::remove_file(&kept).unwrap();
    case.check();
}

#[test]
fn another_controller_only_goes_after_a_yes_to_that() {
    let case = Case::new();
    let laptop = &case.two.laptop;
    let other = || {
        let offer = offered_as(laptop, "laptop", "alice");
        case.two.hide(offer.code.shown());
        accepted(laptop, &offer.code).unwrap()
    };
    // Somebody else pairs with it while the question is there.
    let theirs = std::cell::RefCell::new(None);
    let done = case.typed(|| *theirs.borrow_mut() = Some(other()), "yes\n");
    assert_eq!(done.error(), ErrorCode::Busy);
    let theirs = theirs.into_inner().unwrap().enrolment.pairing;
    assert_eq!(case.two.pairing().unwrap().id, theirs);
    assert!(case.two.paired().is_none() && !case.config().contains("laptop"));

    let (asked, out) = case.add_with_yes();
    let text = stderr(&asked);
    assert!(
        text.contains("It is paired with lab now. That ends"),
        "{text}"
    );
    added(&out);
    case.check();
    assert_ne!(case.two.pairing().unwrap().id, theirs);
}

#[test]
fn a_configuration_that_somebody_changes_meanwhile_stays_as_it_is() {
    let case = Case::new();
    let changed = case.config() + "\n# A thought.\n";
    let write = || fs::write(case.two.desk.path("fleet.toml"), &changed).unwrap();
    let done = case.typed(write, "yes\n");
    assert_eq!(done.error(), ErrorCode::Busy);
    let failure: Failure = decode(&done.stdout).unwrap();
    assert_eq!(failure, Failure::told(failure.error.clone()));
    assert!(case.two.pairing().is_none() && case.two.paired().is_none());
    assert_eq!(case.config(), changed);

    // After the look at it, and before the end.
    let more = changed.clone() + "# Another one.\n";
    let file = case.two.desk.path("fleet.toml");
    case.first(&format!(
        "[ \"$1\" = worker ] && ! [ -e {0}.once ] && {{ : >{0}.once; echo '# Another one.' >>{0}; }}",
        file.display()
    ));
    let (_, out) = case.add_with_yes();
    let error = failed(&out);
    let failure: Failure = decode(&out.stdout).unwrap();
    // The same code, and now it did something.
    let then = Failure::resumable(error.clone(), Began::Unknown);
    assert_eq!((error.code, failure), (ErrorCode::Busy, then));
    assert!(
        error
            .to_string()
            .contains("The pairing with laptop is right"),
        "{error}"
    );
    assert_eq!(case.config(), more);

    // What is left is only the configuration.
    let (_, out) = case.add_with_yes();
    assert_eq!(added(&out).steps, [Step::Configured]);
    assert!(case.config().starts_with(&more));
    case.check();
}

#[test]
fn what_cannot_be_added_as_text_is_printed() {
    let case = Case::new();
    let (file, config) = (case.two.desk.path("fleet.toml"), case.config());
    // Nobody can add to a table in this form.
    let text = format!(
        "schema = 1\nowner = \"alice\"\ntargets = {{ desk = {{ platform = \"{}\", transport = \
         \"local\", profiles = [\"work\"], products = {{ codex = {{ skills = \"{}\" }} }} }} }}\n\n\
         [profiles.work]\nskills = [\"{SKILL}\"]\n",
        platform(),
        case.two.desk.path("private/.agents/skills").display()
    );
    fs::write(&file, text).unwrap();
    let before = case.all();

    let out = case.add(&[]);
    let error = failed(&out);
    assert_eq!(error.code, ErrorCode::InvalidValue, "{error}");
    let told = stderr(&out);
    let lines = &told[told
        .find("[targets.laptop]")
        .unwrap_or_else(|| panic!("{told}"))..];
    assert_eq!(case.all(), before);

    // In a file where they fit, these lines are all that somebody has to add.
    let config = format!("{config}\n\n{lines}");
    fs::write(&file, &config).unwrap();
    let (_, out) = case.add_with_yes();
    assert_eq!(added(&out).steps, [Step::Paired]);
    assert_eq!(case.config(), config);
    case.check();
}

#[test]
fn what_is_new_later_asks_one_yes_for_only_that() {
    let case = Case::new();
    added(&case.add_with_yes().1);

    // A new tool there.
    fs::create_dir(case.home(".gemini")).unwrap();
    let config = case.config();
    let (asked, out) = case.add_with_yes();
    let text = stderr(&asked);
    assert!(text.contains("New is that this computer may"), "{text}");
    assert!(text.contains(".gemini/config/skills") && text.contains("GEMINI.md"));
    assert!(!text.contains("Docker"), "{text}");
    // All that is placed, and of the rights only the new ones.
    let (placed, rights) = text.split_once("New is that this computer may").unwrap();
    assert!(placed.contains("for claude in") && !rights.contains(".claude"));
    assert_eq!(added(&out).steps, [Step::Paired, Step::Configured]);
    assert!(case.config().starts_with(&config));
    case.check();
    assert_eq!(names(&case.home(".gemini/config/skills")).len(), 2);

    // As if both sides had a version that did not know this kind of change yet.
    let mut there = case.two.pairing().unwrap();
    there
        .changes
        .retain(|change| *change != Change::UpdateTools);
    let mut here = case.two.paired().unwrap();
    here.enrolment.changes.clone_from(&there.changes);
    let write = |path: PathBuf, bytes: Vec<u8>| fs::write(path, bytes).unwrap();
    write(
        case.two.laptop.root().join("pairing.json"),
        encode(&there).unwrap(),
    );
    write(
        case.two.desk.root().join("paired/laptop.json"),
        encode(&here).unwrap(),
    );
    let (asked, out) = case.add_with_yes();
    let text = stderr(&asked);
    assert!(text.contains("let Homebrew install"), "{text}");
    assert!(!text.contains("Docker") && !text.contains("place, change"));
    assert!(text.contains("2 skills: example/format-note, example/other"));
    assert!(!text.contains("New in "), "{text}");
    assert_eq!(added(&out).steps, [Step::Paired]);
    case.check();

    // The other side forgot it.
    case.two.fleet(&case.two.laptop, &["pair", "revoke"]);
    let (asked, out) = case.add_with_yes();
    let text = stderr(&asked);
    assert!(text.contains("2 skills: example/format-note, example/other"));
    assert!(!text.contains("New in "), "{text}");
    assert_eq!(added(&out).steps, [Step::Paired]);
    case.check();
}

/// Fleet keeps the folders that it replaces, and what is different stays where it is.
#[test]
fn what_is_there_already_and_the_same_is_taken_over() {
    let case = Case::new();
    let sources = case.two.desk.path("src");
    let (same, other) = (case.home(".agents/skills"), case.home(".claude/skills"));
    for folder in [&same, &other] {
        fs::create_dir_all(folder).unwrap();
        let copy = Command::new("/bin/cp")
            .arg("-Rp")
            .args(["format-note", "other"].map(|name| sources.join(name)))
            .arg(folder)
            .status();
        assert!(copy.unwrap().success());
    }
    let mine = other.join("format-note/SKILL.md");
    fs::write(&mine, "Mine.\n").unwrap();
    let (asked, out) = case.add_with_yes();
    assert!(stderr(&asked).contains("exactly the same is taken over"));
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let answer: Added = decode(&out.stdout).unwrap();
    assert_eq!(answer.steps, [Step::Paired, Step::Configured]);
    let taken = answer.sync.computers[0].skills.iter();
    let taken = taken.flat_map(|skill| &skill.taken_over);
    let taken: Vec<_> = taken.map(|it| (it.kept, PathBuf::from(&it.path))).collect();
    let expected = ["other", "format-note"].map(|name| (true, same.join(name)));
    assert_eq!(taken, expected);
    assert_eq!(fs::read_to_string(&mine).unwrap(), "Mine.\n");
    assert!(same.join("other").is_symlink() && !other.join("other").is_symlink());
    case.check();
}

/// Of the tools that have them here. The same parts, in the file of that computer.
#[test]
fn the_general_instructions_go_along_with_the_same_yes() {
    let give = |case: &Case, text: &str| {
        fs::create_dir_all(case.two.desk.path("instructions")).unwrap();
        fs::write(case.two.desk.path("instructions/general.md"), text).unwrap();
        fs::write(case.two.desk.path("instructions/codex.md"), "Codex.\n").unwrap();
        let file = case.two.desk.path("private/.codex/AGENTS.md");
        let table = format!(
            "\n\n[targets.desk.products.codex.instructions]\nfile = \"{}\"\nparts = \
             [\"instructions/general.md\", \"instructions/codex.md\"]\n",
            file.display()
        );
        fs::write(case.two.desk.path("fleet.toml"), case.config() + &table).unwrap();
    };
    let has = "the general instructions, which tell an AI agent what to do\n    for codex in";
    let case = Case::new();
    let without = case.config();
    added(&case.add_with_yes().1);
    let block = case.config()[without.len()..].to_owned();

    // It was added before this computer had any. Their files are allowed already.
    give(&case, "Be kind.\n");
    let (asked, out) = case.add_with_yes();
    let text = stderr(&asked);
    assert!(text.contains(has), "{text}");
    assert!(!text.contains("CLAUDE.md") && !text.contains("this computer may"));
    assert_eq!(added(&out).steps, [Step::Configured]);
    let file = case.home(".codex/AGENTS.md");
    let placed = || fs::read_to_string(&file).unwrap();
    assert_eq!(placed(), "Be kind.\n\nCodex.\n");
    assert!(!case.home(".claude/CLAUDE.md").exists());
    assert!(case.config().contains(&block));
    assert!(added(&case.add(&[])).steps.is_empty());

    // All at once, and another text means another yes.
    let case = Case::new();
    give(&case, "Be kind.\n");
    let asked = case.add(&[]);
    assert!(stderr(&asked).contains(has));
    let general = case.two.desk.path("instructions/general.md");
    fs::write(&general, "Be brief.\n").unwrap();
    let old = failed(&case.add(&["--yes", &code_in(&asked)]));
    assert_eq!(old.code, ErrorCode::NotApproved);

    // What somebody wrote there stays, and everything else goes on.
    let file = case.home(".codex/AGENTS.md");
    fs::write(&file, "Mine.\n").unwrap();
    let (_, out) = case.add_with_yes();
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert_eq!(fs::read_to_string(&file).unwrap(), "Mine.\n");
    case.check();
    let answer: Added = decode(&out.stdout).unwrap();
    assert_eq!(answer.steps, [Step::Paired, Step::Configured]);
}

/// `CLAUDE_CONFIG_DIR` and `CODEX_HOME` are about this computer only.
#[test]
fn a_folder_that_was_moved_here_is_at_its_usual_place_there() {
    let case = Case::new();
    let desk = &case.two.desk;
    fs::create_dir_all(desk.path("instructions")).unwrap();
    fs::write(desk.path("instructions/general.md"), "Be kind.\n").unwrap();
    let moved = |name: &str| desk.path("private/.own").join(name).display().to_string();
    let text = |product: &str, file: &str| {
        let parts = "parts = [\"instructions/general.md\"]";
        let table = format!("[targets.desk.products.{product}.instructions]");
        format!("\n{table}\nfile = \"{}\"\n{parts}\n", moved(file))
    };
    let config = format!(
        "{}\n\n[targets.desk.products.claude]\nskills = \"{}\"\n{}{}",
        case.config(),
        moved("skills"),
        text("claude", "CLAUDE.md"),
        text("codex", "AGENTS.md"),
    );
    fs::write(desk.path("fleet.toml"), config).unwrap();
    // Something else there can have the same name.
    fs::create_dir(case.home(".own")).unwrap();

    let (asked, out) = case.add_with_yes();
    added(&out);
    assert!(!stderr(&asked).contains(".own"), "{}", stderr(&asked));
    case.check();
    assert_eq!(names(&case.home(".own")), [""; 0]);
    for file in [".claude/CLAUDE.md", ".codex/AGENTS.md"] {
        assert_eq!(fs::read_to_string(case.home(file)).unwrap(), "Be kind.\n");
    }
}

#[test]
fn a_connection_that_is_lost_is_no_problem_the_next_time() {
    for (job, code) in [
        ("[ \"$1\" = version ] && exit 1", ErrorCode::NotInstalled),
        ("[ \"$1\" = pair ] && exit 1", ErrorCode::InvalidMessage),
        // The offer is there, and the answer is not.
        (
            "[ \"$1\" = pair ] && { FLEET \"$@\" >/dev/null; exit 1; }",
            ErrorCode::InvalidMessage,
        ),
        ("[ \"$1\" = worker ] && exit 1", ErrorCode::InvalidMessage),
        (
            "[ \"$1\" = worker ] && { FLEET \"$@\" </dev/null; exit 1; }",
            ErrorCode::InvalidMessage,
        ),
    ] {
        let case = Case::new();
        let config = case.config();
        case.first(&job.replace("FLEET", env!("CARGO_BIN_EXE_fleet")));
        let out = case.add(&[]);
        let error = match failed(&out) {
            asks if asks.code == ErrorCode::ApprovalRequired => {
                let error = failed(&case.add(&["--yes", &code_in(&out)]));
                let text = error.to_string();
                assert!(text.contains("run the same command again"), "{job}: {text}");
                error
            }
            error => error,
        };
        assert_eq!(error.code, code, "{job}: {error}");
        assert_eq!(case.config(), config);
        assert!(case.two.paired().is_none());
        if let Some(offer) = stored_offer(&case.two.laptop) {
            case.two.hide(offer.code.shown());
        }

        case.first("");
        added(&case.add_with_yes().1);
        case.check();
    }
}

/// Killed at every step of the store on one side: `here`, or there in this command. The
/// syncing has its own tests, so what counts are the steps before that begins.
#[cfg(feature = "crash-test")]
mod crash_test {
    use std::sync::Mutex;

    use super::*;

    fn killed_everywhere(side: &str, least: usize) {
        fleet::crash::NO_FLUSH.store(true, Ordering::Relaxed);
        let kill = |at: usize| {
            let case = Case::new();
            let config = case.config();
            let yes = code_in(&case.add(&[]));
            let mut command = case.command_for("laptop", &["--json", "--yes", &yes]);
            match side {
                "here" => drop(command.env("FLEET_CRASH_AT", at.to_string())),
                _ => case.first(&format!(
                    "[ \"$1\" = {side} ] && export FLEET_CRASH_AT={at}"
                )),
            }
            let out = command.output().unwrap();
            case.two.hide_stored();
            case.two.print(stdout(&out) + &stderr(&out));
            if let Some(offer) = stored_offer(&case.two.laptop) {
                case.two.hide(offer.code.shown());
            }
            let is_configured = case.config() != config;
            if is_configured {
                // Never before the pairing works.
                let (here, there) = (case.two.paired().unwrap(), case.two.pairing().unwrap());
                assert_eq!(here.enrolment.pairing, there.id, "{side} {at}");
            }
            if side != "here" {
                case.first("");
            }
            let out = case.add(&[]);
            if out.status.code() != Some(0) {
                added(&case.add(&["--yes", &code_in(&out)]));
            }
            case.check();
            !is_configured
        };
        let count = terminal::until_done(MOST, kill);
        assert!((least..MOST).contains(&count), "{side}: {count}");
    }

    /// More than there are steps on any side.
    const MOST: usize = 30;

    /// A second try would find the new pairing or the new target and place skills there, and a
    /// loss of power can still take that away here.
    #[test]
    fn what_may_not_last_is_not_for_a_second_try() {
        fleet::crash::NO_FLUSH.store(true, Ordering::Relaxed);
        let lost = Mutex::new(Vec::new());
        let fail = |at: usize| {
            let case = Case::new();
            // From an earlier pairing. It goes away before the new one is written here.
            let known = case.two.desk.store();
            known.replace("status/targets/laptop.json", b"{}").unwrap();
            let config = case.config();
            let yes = code_in(&case.add(&[]));
            let mut command = case.command_for("laptop", &["--json", "--yes", &yes]);
            let out = command
                .env("FLEET_FAIL_AT", at.to_string())
                .output()
                .unwrap();
            case.two.hide_stored();
            if let Some(offer) = stored_offer(&case.two.laptop) {
                case.two.hide(offer.code.shown());
            }
            if out.status.success() {
                return false;
            }
            let Ok(Failure { error, action }) = decode(&out.stdout) else {
                // From then on it is the report of a sync.
                return true;
            };
            let can_repeat = action.unwrap().can_repeat;
            let text = error.to_string();
            let mut told = ["run the same command again", "'fleet add"].iter();
            let is_told = told.any(|told| text.contains(told));
            assert!(can_repeat || !is_told, "{at}: {error}");
            let is_there = (case.two.paired().is_some(), case.config() != config);
            if error.code == ErrorCode::NotDurable {
                assert!(!can_repeat, "{error}");
                let state = match is_there {
                    (true, true) => "laptop is in the configuration.",
                    _ => "Whether this one has it too, and keeps it, is not certain.",
                };
                assert!(text.contains(state), "{at}: {error}");
                lost.lock().unwrap().push(is_there);
            } else {
                assert!(!is_there.1, "{at}: {error}");
            }
            true
        };
        let most = 200;
        let count = terminal::until_done(most, fail);
        assert!(count < most, "{count}");
        let mut lost = lost.into_inner().unwrap();
        lost.sort_unstable();
        assert_eq!(lost, [(false, false), (true, false), (true, true)]);
    }

    #[test]
    fn a_kill_here_is_no_problem_the_next_time() {
        killed_everywhere("here", 8);
    }

    #[test]
    fn a_kill_there_while_it_offers_is_no_problem_the_next_time() {
        killed_everywhere("pair", 5);
    }

    #[test]
    fn a_kill_there_while_it_pairs_is_no_problem_the_next_time() {
        killed_everywhere("worker", 5);
    }
}

#[test]
fn a_computer_keeps_its_name_and_a_name_has_one_computer() {
    let case = Case::new();
    let names = |error: Error, code, part: &str| {
        assert_eq!(error.code, code, "{error}");
        assert!(error.to_string().contains(part), "{error}");
    };
    // No name can be made of an address.
    let error = failed(&case.add_to("192.0.2.7", &[]));
    names(error, ErrorCode::InvalidValue, "--name");
    let error = failed(&case.add_to("desk", &[]));
    names(error, ErrorCode::NameConflict, "--name");
    for host in [
        "-oProxyCommand=x",
        "alice@-x",
        "a;b",
        "alice@desk@x",
        "$(id)",
    ] {
        let out = case
            .two
            .desk
            .command(&["add", "--json", "--", host])
            .output();
        let error = failed(&out.unwrap());
        assert_eq!(error.code, ErrorCode::Usage, "{host}: {error}");
    }

    let out = case.add_to("192.0.2.7", &["--name", "laptop"]);
    let yes = code_in(&out);
    added(&case.add_to("192.0.2.7", &["--name", "laptop", "--yes", &yes]));
    case.check();
    // By its host and by its name.
    for host in ["192.0.2.7", "laptop"] {
        assert!(added(&case.add_to(host, &[])).steps.is_empty());
    }
    let error = failed(&case.add_to("192.0.2.7", &["--name", "tablet"]));
    names(error, ErrorCode::NameConflict, "as laptop");
    let error = failed(&case.add_to("elsewhere", &["--name", "laptop"]));
    names(error, ErrorCode::NameConflict, "192.0.2.7");
    // The same computer in another way.
    let error = failed(&case.add_to("elsewhere", &["--name", "tablet"]));
    names(error, ErrorCode::WrongTarget, "--name laptop");
    let error = failed(&case.add_to("elsewhere", &[]));
    names(error, ErrorCode::NameConflict, "192.0.2.7");
}

#[test]
fn this_computer_itself_is_not_added() {
    let case = Case::new();
    let mut command = case.command_for("laptop", &["--json"]);
    command.env("HOME", case.home(""));
    let error = failed(&command.output().unwrap());
    assert_eq!(error.code, ErrorCode::WrongTarget, "{error}");
    assert!(
        error.to_string().contains("this computer itself"),
        "{error}"
    );
}

/// What a script says for `fleet version`, if it is not this version.
fn version(program: &str, protocol: u32) -> String {
    let mut version = fleet::version::ProgramVersion::current();
    version.program = program.into();
    version.protocol = protocol;
    let line = String::from_utf8(encode(&version).unwrap()).unwrap();
    format!("[ \"$1\" = version ] && {{ echo '{line}'; exit; }}")
}

fn is_this_program(path: &std::path::Path) -> bool {
    let meta = fs::symlink_metadata(path).unwrap();
    let digest = |path: &std::path::Path| Digest::of(&fs::read(path).unwrap());
    meta.is_file() && digest(path) == digest(env!("CARGO_BIN_EXE_fleet").as_ref())
}

#[test]
fn fleet_comes_there_with_the_same_yes_and_an_older_one_is_replaced() {
    let case = Case::new();
    fs::remove_dir_all(case.home(".local")).unwrap();
    let before = case.all();
    let asked = case.add(&[]);
    let text = stderr(&asked);
    let new = env!("CARGO_PKG_VERSION");
    let line = format!("  Fleet {new}, a copy of the one here, as ");
    assert!(text.contains(&line), "{text}");
    assert_eq!(case.all(), before);
    let out = case.add(&["--yes", &code_in(&asked)]);
    let all = [Step::Installed, Step::Paired, Step::Configured];
    assert_eq!(added(&out).steps, all);
    case.check();
    let is_installed = || {
        assert!(is_this_program(&case.program()));
        assert_eq!(names(&case.home(".local/bin")), ["fleet"]);
    };
    is_installed();
    assert!(added(&case.add(&[])).steps.is_empty());

    // The pairing stays, and a yes is for one version that goes away.
    case.first(&version("0.0.1", 1));
    let old = code_in(&case.add(&[]));
    case.first(&version("0.0.2", 1));
    let asked = case.add(&["--yes", &old]);
    assert_eq!(failed(&asked).code, ErrorCode::NotApproved);
    let text = stderr(&asked);
    assert!(text.contains("instead of \"0.0.2\" at "), "{text}");
    // What the sync places is there every time, and the rest is not new.
    assert!(text.contains("2 skills: example/format-note, example/other"));
    assert!(!text.contains("may do this") && !text.contains("New in "));
    let out = case.add(&["--yes", &code_in(&asked)]);
    assert_eq!(added(&out).steps, [Step::Installed]);
    is_installed();
    case.check();
}

#[test]
fn only_an_older_fleet_at_its_own_place_is_replaced() {
    let case = Case::new();
    let refused = |code, part: &str| {
        let before = case.all();
        let error = failed(&case.add(&[]));
        assert_eq!(error.code, code, "{error}");
        assert!(error.to_string().contains(part), "{error}");
        assert_eq!(case.all(), before);
    };
    case.first(&version("99.0.0", 99));
    refused(ErrorCode::UnsupportedVersion, "too new for this one");
    // It is newer, and it can talk with this one.
    case.first(&version("99.0.0", 1));
    let text = stderr(&case.add(&[]));
    assert!(text.contains("may do this") && !text.contains("a copy of"));

    // As a package manager or a repository with settings leaves it.
    case.first(&version("0.0.1", 1));
    let other = case.home("other");
    fs::rename(case.program(), &other).unwrap();
    symlink(&other, case.program()).unwrap();
    refused(ErrorCode::UnsupportedVersion, "Something else decides");
    fs::remove_file(case.program()).unwrap();
    fs::remove_dir(case.home(".local/bin")).unwrap();
    fs::create_dir(case.home("bin")).unwrap();
    symlink(case.home("bin"), case.home(".local/bin")).unwrap();
    refused(ErrorCode::NotInstalled, "Something else decides");

    fs::write(case.program(), "#!/bin/sh\ntouch \"$HOME/started\"\n").unwrap();
    refused(ErrorCode::NotManaged, "not a program of Fleet");
    assert!(!case.home("started").exists());
    fs::remove_file(case.program()).unwrap();
    symlink("nowhere", case.program()).unwrap();
    refused(ErrorCode::NotManaged, "not a program of Fleet");

    // The configuration has another place for it.
    let config = case.config();
    let route = format!(
        "\n\n[targets.laptop]\nplatform = \"{}\"\ntransport = \"ssh\"\nssh = \"laptop\"\n\
         fleet = \"{}\"\nssh_config = \"{}\"\nprofiles = [\"work\"]\n",
        platform(),
        other.display(),
        case.two.ssh("config").display()
    );
    fs::write(case.two.desk.path("fleet.toml"), config + &route).unwrap();
    refused(ErrorCode::UnsupportedVersion, "so it is yours");
}

#[test]
fn what_comes_to_the_place_of_fleet_meanwhile_stays() {
    let case = Case::new();
    fs::remove_file(case.program()).unwrap();
    let write = || fs::write(case.program(), "mine").unwrap();
    assert_eq!(case.typed(write, "yes\n").error(), ErrorCode::Busy);
    assert_eq!(fs::read(case.program()).unwrap(), b"mine");

    case.first(&version("0.0.1", 1));
    let other = || case.first(&version("0.0.2", 1));
    assert_eq!(case.typed(other, "yes\n").error(), ErrorCode::Busy);
    let text = fs::read_to_string(case.program()).unwrap();
    assert!(text.contains("0.0.2"));
    assert_eq!(names(&case.home(".local/bin")), ["fleet"]);
    assert!(case.two.pairing().is_none() && !case.config().contains("laptop"));
}

/// As it was at the look, or nothing comes there: also no folder.
#[test]
fn another_computer_behind_the_same_name_gets_no_fleet() {
    for (before, after) in [(None, 1), (Some(1), 2)] {
        let case = Case::new();
        fs::remove_dir_all(case.home(".local")).unwrap();
        if let Some(number) = before {
            installed(&case, number);
        }
        let there = std::cell::RefCell::new(Vec::new());
        let swap = || {
            installed(&case, after);
            *there.borrow_mut() = snapshot(&case.two.laptop.path("private"));
        };
        let done = case.typed(swap, "yes\n");
        if before.is_none() {
            // Fleet can get its ID at any time. It is the same computer.
            assert_eq!(done.exit, Some(0), "{done:?}");
            continue;
        }
        assert_eq!(done.error(), ErrorCode::WrongTarget, "{done:?}");
        assert!(done.text().contains("Nothing was changed"), "{done:?}");
        let now = snapshot(&case.two.laptop.path("private"));
        assert_eq!(now, there.into_inner());
        assert!(!case.config().contains("laptop"));
    }
}

/// Whoever can write there can put something else at the place of Fleet.
#[test]
fn fleet_does_not_come_in_a_folder_that_others_can_write() {
    let case = Case::new();
    fs::remove_file(case.program()).unwrap();
    let id = |what: &str| String::from_utf8(run("/usr/bin/id", &[what])).unwrap();
    // Linux makes a group for each user, with nobody else in it.
    let is_private = id("-un") == id("-gn");
    let local = case.home(".local");
    let folders = [
        local.clone(),
        local.join("bin"),
        local.parent().unwrap().to_owned(),
    ];
    for (folder, mode, is_open) in [
        (&folders[2], 0o777, true),
        (&folders[0], 0o777, true),
        (&folders[1], 0o757, true),
        (&folders[1], 0o775, !is_private),
        (&folders[1], 0o755, false),
        (&folders[1], 0o700, false),
    ] {
        chmod(folder, mode);
        let before = case.all();
        let error = failed(&case.add(&[]));
        if is_open {
            assert_eq!(error.code, ErrorCode::NotInstalled, "{mode:o}: {error}");
            let how = format!("chmod go-w {}", quoted(folder.to_str().unwrap()));
            assert!(error.to_string().contains(&how), "{error}");
        } else {
            assert_eq!(error.code, ErrorCode::ApprovalRequired, "{mode:o}: {error}");
        }
        assert_eq!(case.all(), before);
        chmod(folder, 0o755);
    }
    let done = case.typed(|| chmod(&folders[1], 0o777), "yes\n");
    assert_eq!(done.error(), ErrorCode::Busy, "{done:?}");
    assert!(names(&folders[1]).is_empty());
}

/// Nothing there can clean up then, so the next time does.
#[test]
fn a_kill_during_the_copy_leaves_nothing_for_long() {
    let case = Case::new();
    fs::remove_file(case.program()).unwrap();
    let pid = case.home("pid");
    let text = format!(
        "perl -e 'while (sysread STDIN, $_, 65536) {{ $n += length($_); syswrite STDOUT, $_; \
         if ($n > 1e6) {{ kill 9, `cat {0}`; exit }} exit if /null; exit\\n\\z/ }}' | \
         /bin/sh -c 'echo $$ >{0}; exec /bin/sh'\nexit\n",
        pid.display()
    );
    case.startup(&text);
    let (_, out) = case.add_with_yes();
    let error = failed(&out);
    assert!(error.to_string().contains("run the same command again"));
    let folder = case.home(".local/bin");
    let left = names(&folder);
    assert!(
        left.len() == 1 && left[0].starts_with(".fleet-add."),
        "{left:?}"
    );
    case.startup("");

    // Only what has exactly this form and is old goes.
    let stay = [
        ".fleet-add.Abc12",
        ".fleet-add.Abc1234",
        ".fleet-add.Abc-12",
        "mine",
    ];
    for name in stay {
        fs::write(folder.join(name), "").unwrap();
    }
    fs::create_dir(folder.join(".fleet-add.Folder")).unwrap();
    for name in names(&folder) {
        let path = folder.join(name);
        run(
            "/usr/bin/touch",
            &["-t", "202001010000", path.to_str().unwrap()],
        );
    }
    fs::write(folder.join(".fleet-add.Abc123"), "").unwrap();
    added(&case.add_with_yes().1);
    let mut expected: Vec<_> = stay.map(str::to_owned).into();
    expected.extend([".fleet-add.Abc123", ".fleet-add.Folder", "fleet"].map(str::to_owned));
    expected.sort();
    assert_eq!(names(&folder), expected);
    assert!(is_this_program(&case.program()));
    case.check();
}

/// Damaged, thrown away because it does not start, and a connection that is lost during the
/// copy and after it.
#[test]
fn a_copy_that_does_not_arrive_whole_is_never_fleet() {
    let part = "$n < 1e6 && $n + length($_) >= 1e6";
    let lose = "{ kill 9, $ENV{SSHD}; exit }";
    let damage = format!("if ({part}) {{ substr($_, 0, 1) ^= \"\\1\" }}");
    let other = "s/ new=(.*?)\"program\":\"/ new=$1\"program\":\"9/";
    let lost = format!("if ({part}) {lose}");
    let untold = format!("if (/\\ndone\\n/) {lose}");
    let cases = [
        (damage.as_str(), "", ErrorCode::ContentMismatch, false),
        (other, "", ErrorCode::NotInstalled, false),
        (lost.as_str(), "", ErrorCode::NotReachable, false),
        ("", untold.as_str(), ErrorCode::NotReachable, true),
    ];
    terminal::each(&cases, |&(there, back, code, arrives)| {
        let case = Case::new();
        fs::remove_file(case.program()).unwrap();
        // The script that looks around ends while its input stays open.
        let filter = |job: &str| {
            format!(
                "perl -e 'while (sysread STDIN, $_, 65536) {{ {job}; $n += length($_); \
                 syswrite STDOUT, $_; exit if /null; exit\\n\\z/ }}'"
            )
        };
        let text = format!(
            "export SSHD=$PPID\n{} | /bin/sh | {}\nexit\n",
            filter(there),
            filter(back)
        );
        case.startup(&text);
        let (_, out) = case.add_with_yes();
        let error = failed(&out);
        assert_eq!(error.code, code, "{error}");
        assert!(error.to_string().contains("run the same command again"));
        assert!(case.two.pairing().is_none() && !case.config().contains("laptop"));
        // Without a connection the script there ends a moment later.
        let expected: &[&str] = if arrives { &["fleet"] } else { &[] };
        let until = std::time::Instant::now() + LIMIT;
        while names(&case.home(".local/bin")) != expected {
            assert!(std::time::Instant::now() < until, "{there}{back}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        case.startup("");
        let steps = added(&case.add_with_yes().1).steps;
        assert_eq!(steps.contains(&Step::Installed), !arrives);
        assert!(is_this_program(&case.program()));
        case.check();
    });
}

/// It can only run `fleet worker`, and may not give itself more.
#[test]
fn a_key_for_only_the_worker_cannot_make_an_offer() {
    let case = Case::new();
    let key = fs::read_to_string(case.two.ssh("user.pub")).unwrap();
    let program = case.program();
    let only = format!("command=\"{} worker\" {key}", program.display());
    fs::write(case.two.ssh("authorized"), &only).unwrap();
    let error = failed(&case.add(&[]));
    assert_eq!(error.code, ErrorCode::InvalidMessage, "{error}");
    assert!(
        error.to_string().contains("limited to one command"),
        "{error}"
    );

    // Also after it could look around.
    fs::write(case.two.ssh("authorized"), &key).unwrap();
    let limit = || fs::write(case.two.ssh("authorized"), &only).unwrap();
    let done = case.typed(limit, "yes\n");
    assert_eq!(done.error(), ErrorCode::InvalidMessage);
    assert!(stored_offer(&case.two.laptop).is_none() && case.two.pairing().is_none());
}

#[test]
fn a_shell_that_prints_something_gets_advice_before_anything_changes() {
    let case = Case::new();
    case.startup("printf 'welcome back'\n");
    let before = case.all();
    let error = failed(&case.add(&[]));
    assert_eq!(error.code, ErrorCode::InvalidMessage);
    assert!(error.to_string().contains("[ -t 1 ]"), "{error}");
    assert_eq!(case.all(), before);
    case.startup("[ -t 1 ] && printf 'welcome back'\n");
    added(&case.add_with_yes().1);
    case.check();
}

/// The other side knows the marker, and says whatever it wants.
#[test]
fn a_hostile_answer_changes_nothing_and_shows_nothing_as_it_is() {
    let case = Case::new();
    let honest = [
        ("home", "/home/example"),
        ("user", "alice"),
        ("boot", "x"),
        ("platform", platform()),
        ("name", "laptop"),
        ("path", "/home/example/.local/bin/fleet"),
        ("product", "codex"),
        ("skills", "/home/example/.agents/skills"),
        ("end", "yes"),
    ];
    let answer = |name: &str, value: &str| {
        let part = |(key, honest): &(&str, &str)| match *key == name {
            true => format!("{key}={value}\\0"),
            false => format!("{key}={honest}\\0"),
        };
        honest.iter().map(part).collect::<String>()
    };
    let says = |body: &str| {
        let read = "read -r line; marker=${line#marker=}; marker=${marker%% *}";
        let text = format!("{read}\nprintf '\\n%s\\n' \"$marker\"\n{body}\nexit\n");
        case.startup(&text);
        let out = case.add(&[]);
        assert!(!stderr(&out).contains('\u{1b}'), "{out:?}");
        assert!(!stdout(&out).contains('\u{1b}'), "{out:?}");
        failed(&out)
    };
    let before = snapshot(&case.two.desk.path(""));
    let long = "x".repeat(300);
    for body in [
        answer("home", "example"),
        answer("home", "/home/example/../../etc"),
        answer("home", "/home/\\033[2J"),
        answer("skills", ".agents/skills"),
        answer("skills", "/x\\ny"),
        answer("product", "surprise"),
        answer("path", ""),
        // Then nobody could tell later whether it is still the same computer.
        answer("boot", ""),
        answer("end", "no"),
        answer("end", "yes\\0more=1"),
        answer("user", "\\377"),
        "no answer at all".into(),
        String::new(),
    ] {
        let error = says(&format!("printf '{body}'"));
        assert_eq!(error.code, ErrorCode::InvalidMessage, "{body}: {error}");
    }
    let error = says("yes");
    assert_eq!(error.code, ErrorCode::InvalidMessage, "{error}");
    for (name, value, code) in [
        ("path", "/home/example/$(id)", ErrorCode::UnsafePath),
        ("path", "/home/example/a b", ErrorCode::UnsafePath),
        ("platform", "\\033[2J", ErrorCode::InvalidValue),
        ("platform", &long, ErrorCode::InvalidValue),
        // It has no Fleet, and a person sees the name as text.
        ("name", "\\033]0;x\\007", ErrorCode::ApprovalRequired),
    ] {
        let error = says(&format!("printf '{}'", answer(name, value)));
        assert_eq!(error.code, code, "{name} {value}: {error}");
    }
    // Everything fits, so a person sees what it says, and as text.
    let version = encode(&fleet::version::ProgramVersion::current()).unwrap();
    let version = String::from_utf8(version).unwrap();
    let body = answer("name", "\\033[2Jdesk\\n  user:   root").replace("path=", "fleet=%s\\0path=");
    let error = says(&format!("printf '{body}' '{version}'"));
    assert_eq!(error.code, ErrorCode::ApprovalRequired, "{error}");
    let now = snapshot(&case.two.desk.path(""));
    let is_own = |line: &&String| !line.contains("/ssh");
    let own = |all: &[String]| all.iter().filter(is_own).cloned().collect::<Vec<_>>();
    assert_eq!(own(&now), own(&before));
}

/// `ssh` decides who gets in. Fleet only says what a person can do then.
#[test]
fn who_does_not_get_in_reads_the_exact_steps() {
    let case = Case::new();
    let known = fs::read_to_string(case.two.ssh("known")).unwrap();
    let key = fs::read_to_string(case.two.ssh("authorized")).unwrap();
    let config = fs::read_to_string(case.two.ssh("config")).unwrap();
    let refused = |has: &[&str], has_not: &[&str]| {
        let before = case.all();
        let out = case.add(&[]);
        let error = failed(&out);
        assert_eq!(error.code, ErrorCode::NotReachable, "{error}");
        assert_eq!(case.all(), before);
        let told = stderr(&out);
        for part in has {
            assert!(told.contains(part), "{part}: {told}");
        }
        for part in has_not {
            assert!(!told.contains(part), "{part}: {told}");
        }
        error.to_string()
    };
    let compare = "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub";
    let copy = format!(
        "ssh-copy-id -F '{}' laptop\n",
        case.two.ssh("config").display()
    );

    fs::write(case.two.ssh("known"), "").unwrap();
    let new = "ssh-keygen -t ed25519";
    let error = refused(&[compare, new, &copy, "An agent cannot do this"], &[]);
    assert!(error.contains("run the same command again"), "{error}");

    // Something else answers. Nothing here makes that easy to ignore.
    case.two.know("other-host");
    let error = refused(
        &["WARNING", "ANOTHER COMPUTER", compare],
        &["ssh-copy-id", "ssh-keygen -R", "run the same command"],
    );
    assert!(error.contains("ANOTHER COMPUTER"), "{error}");
    assert!(!error.contains("run the same command"), "{error}");
    fs::write(case.two.ssh("known"), &known).unwrap();

    // It lets nobody in with this key.
    fs::write(case.two.ssh("authorized"), "").unwrap();
    fs::create_dir(case.two.desk.path("private/.ssh")).unwrap();
    fs::write(case.two.desk.path("private/.ssh/id_ed25519.pub"), "").unwrap();
    refused(&[&copy, "Fleet never sees it"], &[compare, new]);
    fs::write(case.two.ssh("authorized"), &key).unwrap();

    // Nobody listens on that port.
    let lines = config
        .lines()
        .filter(|line| !line.starts_with("ProxyCommand"));
    let text: Vec<_> = lines.collect();
    let text = text.join("\n").replace("desk.example", "127.0.0.1");
    fs::write(case.two.ssh("config"), format!("{text}\nPort 1\n")).unwrap();
    let error = refused(&["Remote Login", "on the same network"], &["ssh-copy-id"]);
    assert!(error.contains("Connection refused"), "{error}");

    // A mistake in the settings is no reason to look at the other computer.
    fs::write(case.two.ssh("config"), "Nonsense yes\n").unwrap();
    refused(&[], &["Remote Login", "ssh-copy-id"]);

    // After the steps the same command goes on.
    fs::write(case.two.ssh("config"), &config).unwrap();
    added(&case.add_with_yes().1);
    case.check();
}

#[test]
fn without_a_configuration_it_says_where_to_begin() {
    let case = Case::new();
    fs::remove_file(case.two.desk.path("fleet.toml")).unwrap();
    let error = failed(&case.add(&[]));
    assert_eq!(error.code, ErrorCode::MissingFile);
    assert!(error.to_string().contains("fleet share"), "{error}");
}
