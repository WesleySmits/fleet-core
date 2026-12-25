//! `fleet share` with the real program, in a home folder of its own.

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
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fleet::config::Report;
use fleet::contract::decode;
use fleet::error::{Error, ErrorCode};
use fleet::share::Shared;
use fleet::sync::Synced;
use route::Two;
use support::Scratch;
use terminal::{Terminal, code_in, names};
use world::{chmod, snapshot, stderr, stdout};

const CLAUDE: &str = ".claude/skills";
const CODEX: &str = ".agents/skills";
const ANTIGRAVITY: &str = ".gemini/config/skills";

struct Home {
    _scratch: Scratch,
    path: PathBuf,
}

impl Home {
    fn new() -> Self {
        let scratch = Scratch(tempfile::tempdir().unwrap());
        let path = scratch.path().canonicalize().unwrap().join("alice");
        fs::create_dir(&path).unwrap();
        Self {
            _scratch: scratch,
            path,
        }
    }

    /// With these folders, which are empty.
    fn with(folders: &[&str]) -> Self {
        let home = Self::new();
        for folder in folders {
            fs::create_dir_all(home.at(folder)).unwrap();
        }
        home
    }

    /// Three tools with the same skill, different ones, links, and skills of one tool.
    fn full() -> Self {
        let home = Self::with(&[CLAUDE, CODEX, ".codex", ".gemini", ".claude/skills/.system"]);
        for tool in [CLAUDE, CODEX] {
            home.skill(tool, "notes", "How to take notes.\n");
            home.skill(tool, "deploy", &format!("Deploy like {tool}.\n"));
        }
        home.skill(CODEX, "review", "Review it.\n");
        symlink(
            "../../.agents/skills/review",
            home.at(CLAUDE).join("review"),
        )
        .unwrap();
        home.skill(CLAUDE, "draw", "Draw it.\n");
        home
    }

    fn at(&self, below: &str) -> PathBuf {
        self.path.join(below)
    }

    /// A skill with a script. Whoever starts that leaves a trace.
    fn skill(&self, tool: &str, name: &str, text: &str) {
        let folder = self.at(tool).join(name);
        fs::create_dir_all(folder.join("scripts")).unwrap();
        fs::write(folder.join("SKILL.md"), text).unwrap();
        let script = folder.join("scripts/run.sh");
        fs::write(&script, "#!/bin/sh\ntouch \"$HOME/started\"\n").unwrap();
        chmod(&script, 0o755);
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fleet"));
        command
            .args(args)
            .env_clear()
            .env("HOME", &self.path)
            .env("USER", "Alice B.")
            .env("FLEET_HOME", self.at("state"))
            .current_dir("/");
        #[cfg(feature = "crash-test")]
        if fleet::crash::skips_flushes() {
            command.env("FLEET_NO_FLUSH", "1");
        }
        command
    }

    fn fleet(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Without somebody to ask: what would be in the list, and the code for a yes to it.
    fn list(&self) -> (String, String) {
        let was = self.all();
        let out = self.fleet(&["share", "--json"]);
        assert_eq!(out.status.code(), Some(4), "{out:?}");
        same(&self.all(), &was);
        (stderr(&out), code_in(&out))
    }

    fn share(&self) -> (Option<i32>, Shared) {
        let (_, code) = self.list();
        read(&self.fleet(&["share", "--yes", &code, "--json"]))
    }

    /// Shares and expects that all of it worked.
    fn shared(&self) -> Synced {
        let (exit, shared) = self.share();
        assert_eq!(exit, Some(0), "{shared:?}");
        shared.sync.unwrap()
    }

    /// Nothing is new, so nothing is asked or changed.
    fn no_news(&self) -> Shared {
        let was = self.all();
        let (exit, shared) = read(&self.fleet(&["share", "--json"]));
        assert_eq!((exit, &shared.sync), (Some(0), &None), "{shared:?}");
        same(&self.all(), &was);
        shared
    }

    /// Everything in the home folder.
    fn all(&self) -> Vec<String> {
        assert!(!self.at("started").exists());
        snapshot(&self.path)
    }

    /// Every item in the skills folders, with all that is in it.
    fn items(&self) -> Vec<String> {
        let folders = [CLAUDE, CODEX, ANTIGRAVITY].map(|tool| self.at(tool));
        let folders = folders.iter().filter(|folder| folder.exists());
        let items = folders.flat_map(|f| names(f).into_iter().map(|name| f.join(name)));
        let lines = items.flat_map(|item| snapshot(&item));
        // A link that is put back is made anew, so it has another time. Its rights are 777
        // on Linux.
        let timeless = |line: String| {
            let cut = [" 120755 ", " 120777 "].iter();
            let Some((path, rest)) = cut.filter_map(|mode| line.split_once(mode)).next() else {
                return line;
            };
            format!("{path} {}", rest.split_once(' ').unwrap().1)
        };
        lines.map(timeless).collect()
    }

    fn config(&self) -> String {
        fs::read_to_string(self.at(".config/fleet/fleet.toml")).unwrap()
    }

    fn configure(&self, text: &str) {
        fs::create_dir_all(self.at(".config/fleet")).unwrap();
        fs::write(self.at(".config/fleet/fleet.toml"), text).unwrap();
    }

    /// Which skills the tool has from Fleet, without the one that comes with it.
    fn placed(&self, tool: &str) -> Vec<String> {
        let folder = self.at(tool);
        let releases = self.at("state/releases");
        let is_ours = |name: &String| {
            let to = fs::read_link(folder.join(name));
            let is_skill = |to: PathBuf| to.starts_with(&releases) && to.join("SKILL.md").is_file();
            *name != "fleet" && to.is_ok_and(is_skill)
        };
        names(&folder).into_iter().filter(is_ours).collect()
    }
}

/// Compares two snapshots, and shows only what differs.
#[track_caller]
fn same(now: &[String], was: &[String]) {
    let only = |a: &[String], b: &[String]| -> Vec<String> {
        a.iter().filter(|line| !b.contains(line)).cloned().collect()
    };
    let nothing = Vec::<String>::new();
    assert_eq!((only(now, was), only(was, now)), (nothing.clone(), nothing));
}

fn read(out: &Output) -> (Option<i32>, Shared) {
    let shared = decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    (out.status.code(), shared)
}

fn error(out: &Output) -> Error {
    decode(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"))
}

/// What was left alone, with the kind of reason.
fn left(shared: &Shared) -> Vec<(&str, ErrorCode)> {
    let left = shared.left_alone.iter();
    left.map(|left| (left.what.as_str(), left.reason.code))
        .collect()
}

#[test]
fn other_process() {
    route::perform();
}

#[test]
fn an_account_without_tools_stays_as_it_is() {
    let home = Home::new();
    let was = home.all();
    let out = home.fleet(&["share"]);
    assert_eq!((out.status.code(), stderr(&out)), (Some(0), String::new()));
    assert_eq!(
        stdout(&out),
        "There is no AI tool here that Fleet knows. It looked for:\n  claude: \"~/.claude\"\n  \
         codex: \"~/.codex\"\n  antigravity: \"~/.gemini\"\nNothing was changed.\n"
    );
    same(&home.all(), &was);

    // A tool without skills only gets the one that comes with Fleet.
    let home = Home::with(&[".claude"]);
    home.shared();
    assert_eq!(names(&home.at(CLAUDE)), ["fleet"]);
    let shared = home.no_news();
    assert_eq!((shared.tools.len(), shared.skills.len()), (1, 0));
    assert_eq!(
        stdout(&home.fleet(&["share"])),
        "There is nothing new to share.\nAI tools on this computer:\n  claude  \
         \"~/.claude/skills\"\nA skill is a folder with a SKILL.md, for example \
         \"~/.claude/skills/my-skill/SKILL.md\".\nNothing was changed.\n"
    );
}

#[test]
fn one_tool_is_enough_to_begin_and_later_skills_are_added() {
    let home = Home::with(&[CLAUDE]);
    home.skill(CLAUDE, "notes", "One.\n");
    let was = home.items();
    home.shared();
    assert_eq!(home.placed(CLAUDE), ["notes"]);

    // Nobody else can read it, and what was executable still is.
    let folder = home.at(".config/fleet");
    for (path, mode) in [
        ("", 0o700),
        ("fleet.toml", 0o600),
        ("fleet.lock", 0o600),
        ("skills", 0o700),
        ("skills/notes/SKILL.md", 0o600),
        ("skills/notes/scripts/run.sh", 0o700),
    ] {
        let found = fs::metadata(folder.join(path)).unwrap().permissions();
        assert_eq!(found.mode() & 0o777, mode, "{path}");
    }
    assert_eq!(names(&folder), ["fleet.lock", "fleet.toml", "skills"]);
    assert!(home.config().contains("\nowner = \"alice-b\"\n"));
    home.no_news();

    let first = home.config();
    home.skill(CLAUDE, "review", "Two.\n");
    home.shared();
    assert_eq!(home.placed(CLAUDE), ["notes", "review"]);
    let added = first.replace("/notes\"]", "/notes\", \"alice-b/review\"]");
    assert_eq!(home.config(), added);
    home.no_news();

    // Another tool gets everything too.
    fs::create_dir(home.at(".codex")).unwrap();
    let (list, _) = home.list();
    assert!(list.contains("  codex   \"~/.agents/skills\" (Fleet makes this folder)\n"));
    assert!(list.contains("  alice-b/notes for codex\n"), "{list}");
    home.shared();
    assert_eq!(home.placed(CODEX), ["notes", "review"]);
    assert!(!was.is_empty());
}

#[test]
fn three_tools_get_every_skill_that_is_not_disputed() {
    let home = Home::full();
    let was = home.items();
    let (list, code) = home.list();
    let (_, size) = list.split_once("7 files, ").unwrap();
    let (size, _) = size.split_once(".\n").unwrap();
    let expected = format!(
        "AI tools on this computer:
  claude       \"~/.claude/skills\"
  codex        \"~/.agents/skills\"
  antigravity  \"~/.gemini/config/skills\" (Fleet makes this folder)

New skills to share. Each goes to every tool above:
  alice-b/fleet, which comes with Fleet and teaches an agent to use it: new for claude, codex and antigravity
  alice-b/draw: from claude; new for codex and antigravity
  alice-b/notes: from claude and codex; new for antigravity
  alice-b/review: from claude and codex; new for antigravity

Left alone:
  deploy: the tools have different files under this name. Make them the same, or give one of them another name, and run 'fleet share' again
    \"~/.claude/skills/deploy\"
    \"~/.agents/skills/deploy\"

What happens:
  Fleet makes \"~/.config/fleet/fleet.toml\"
  and puts copies of all this next to it: 7 files, {size}.
  Every tool gets links to these copies. What was in that place is kept, and
  'fleet rollback' puts it back. The ID for that comes at the end.
"
    );
    assert!(list.starts_with(&expected), "{list}");

    let out = home.fleet(&["share", "--yes", &code]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    for tool in [CLAUDE, CODEX, ANTIGRAVITY] {
        assert_eq!(home.placed(tool), ["draw", "notes", "review"], "{tool}");
    }
    let end = "\nWhat is next:
  To change a skill or a text, edit it in \"~/.config/fleet\" and run 'fleet sync'.
  To share a new one, run 'fleet share' again.
  For another computer, run 'fleet add NAME'.
  Before that folder goes to Git or to anybody else, look for passwords in it.\n";
    assert!(text.ends_with(end), "{text}");
    let shared = home.no_news();
    assert_eq!(left(&shared), [("deploy", ErrorCode::NameConflict)]);

    // The way back gives everything back, and the next sync shares it again.
    let (_, id) = text.split_once("fleet rollback ").unwrap();
    let out = home.fleet(&["rollback", &id[..8]]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    same(&home.items(), &was);
    let (_, shared) = home.share();
    assert_eq!((shared.skills.len(), home.placed(CODEX).len()), (0, 3));
}

#[test]
fn what_cannot_be_taken_is_reported_and_not_touched() {
    let home = Home::with(&[CLAUDE, ".codex", CODEX]);
    home.skill(CLAUDE, "good", "Good.\n");
    let folder = home.at(CLAUDE);
    for name in [
        "Upper",
        "hollow",
        "a b",
        "x\n\u{1b}[31my",
        "instructions",
        "linked",
        "secret",
        "git",
    ] {
        home.skill(CLAUDE, name, "x");
    }
    symlink("/etc/hosts", folder.join("linked/hosts")).unwrap();
    fs::create_dir(folder.join("git/.git")).unwrap();
    chmod(&folder.join("secret/SKILL.md"), 0);
    fs::create_dir(folder.join("hollow/empty")).unwrap();
    symlink("nowhere", folder.join("gone")).unwrap();
    // Too large for a skill, without any contents on the disk.
    home.skill(CLAUDE, "large", "x");
    let large = fs::File::create(folder.join("large/data")).unwrap();
    large.set_len(fleet::model::MAX_PACKAGE_BYTES + 1).unwrap();
    // The other tool has something else under a name that would go there.
    home.skill(CLAUDE, "taken", "x");
    fs::write(home.at(CODEX).join("taken"), "mine").unwrap();
    // These are no skills.
    home.skill(CLAUDE, ".hidden", "x");
    fs::create_dir(folder.join("empty")).unwrap();
    fs::write(folder.join("notes.txt"), "x").unwrap();
    let is_good = |line: &String| line.contains("/good") || line.contains("/fleet");
    let mut was = home.items();
    was.retain(|line| !is_good(line));

    let (exit, shared) = home.share();
    assert_eq!(exit, Some(0), "{shared:?}");
    let expected = [
        ("Upper", ErrorCode::InvalidValue),
        ("a b", ErrorCode::InvalidValue),
        ("git", ErrorCode::InvalidValue),
        ("gone", ErrorCode::MissingFile),
        ("hollow", ErrorCode::InvalidValue),
        ("instructions", ErrorCode::NameConflict),
        ("large", ErrorCode::PackageTooLarge),
        ("linked", ErrorCode::UnsafePath),
        ("secret", ErrorCode::Unreadable),
        ("taken", ErrorCode::NotManaged),
        ("x\n\u{1b}[31my", ErrorCode::InvalidValue),
    ];
    assert_eq!(left(&shared), expected);
    assert_eq!(names(&home.at(".config/fleet/skills")), ["fleet", "good"]);
    let mut now = home.items();
    now.retain(|line| !is_good(line));
    assert_eq!(now, was);
    // A name can do nothing to the terminal.
    let text = stdout(&home.fleet(&["share"]));
    assert!(text.contains("  \"x\\n\\u{1b}[31my\": its name"), "{text}");
    assert!(text.contains(": hollow/empty is an empty folder"), "{text}");
}

/// Written by hand, with everything that a careless program would lose.
const OWN: &str = "# My skills.\nschema   = 1\nowner = 'bob' # me\n\n\
    [profiles.work]\nskills = [\n  \"bob/old\", # keep, this one\n]\n\n\
    [targets.desk] # here\nplatform = \"PLATFORM\"\ntransport = \"local\"\n\
    profiles = [ 'work' ]\n\n  [targets.desk.products.agents]\n  skills = \"HOME/.agents/skills\"\n\n\
    [targets.laptop]\nplatform = \"linux-x86_64\"\ntransport = \"ssh\"\nssh = \"laptop\"\n\
    fleet = \"/home/example/fleet\"\nprofiles = [\"work\"]\n\
    products.codex.skills = \"/home/example/.codex/skills\"\n# the end";

fn own(home: &Home) -> String {
    OWN.replace("PLATFORM", fleet::version::platform())
        .replace("HOME", home.path.to_str().unwrap())
}

/// A home folder with that configuration and its skill, which is not placed yet.
fn configured() -> Home {
    let home = Home::with(&[CLAUDE, CODEX, ".codex"]);
    home.configure(&own(&home));
    home.skill(".config/fleet/skills", "old", "Old.\n");
    home
}

#[test]
fn a_configuration_of_somebody_gets_only_what_is_new() {
    let home = configured();
    let old = home.config();
    home.skill(CLAUDE, "notes", "One.\n");
    let (list, _) = home.list();
    for line in [
        // Under the name that it has in there.
        "\n  agents  \"~/.agents/skills\"\n  claude  \"~/.claude/skills\"\n",
        "\n  bob/notes: from claude; new for agents\n",
        "\n  bob/old for agents\n  bob/old for claude\n",
        "\nOther computers with the same profile get the new skills too: laptop.\n",
        "\n  Fleet adds to \"~/.config/fleet/fleet.toml\"\n",
    ] {
        assert!(list.contains(line), "{line} {list}");
    }
    let (_, shared) = home.share();
    let computers = shared.sync.unwrap().computers;
    let targets: Vec<_> = computers.iter().map(|c| c.target.as_str()).collect();
    assert_eq!(targets, ["desk", "laptop"]);
    // Nobody paired with the laptop here.
    assert!(computers[0].error.is_none() && computers[1].error.is_some());
    let claude = format!(
        "\n[targets.desk.products.claude]\nskills = \"{}\"\n",
        home.at(CLAUDE).display()
    );
    let expected = old
        .replace(
            "this one\n",
            "this one\n  \"bob/fleet\",\n  \"bob/notes\",\n",
        )
        .replace(
            "/.agents/skills\"\n",
            &format!("/.agents/skills\"\n{claude}"),
        );
    assert_eq!(home.config(), expected);
    assert_eq!(home.placed(CLAUDE), ["notes", "old"]);
    assert_eq!(home.placed(CODEX), ["notes", "old"]);
}

#[test]
fn a_configuration_that_cannot_be_extended_is_left_to_its_owner() {
    let home = configured();
    let braces = home.config().replace(
        "\n  [targets.desk.products.agents]\n  skills = ",
        "products = { agents = { skills = ",
    );
    let braces = braces.replace("/.agents/skills\"\n", "/.agents/skills\" } }\n");
    home.configure(&braces);
    home.skill(CLAUDE, "notes", "One.\n");
    let was = home.all();
    let out = home.fleet(&["share"]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    let claude = home.at(CLAUDE).display().to_string();
    let lines = format!(
        "\n[targets.desk.products.claude]\nskills = {claude:?}\n\n[profiles.work]\n\
         skills = [\"bob/notes\"]\n"
    );
    assert!(text.contains(&lines), "{text}");
    assert!(
        text.contains(&format!("\n  \"{claude}/notes\"\n")),
        "{text}"
    );
    let (exit, shared) = read(&home.fleet(&["share", "--json"]));
    assert_eq!((exit, shared.add_by_hand), (Some(3), Some(lines)));
    same(&home.all(), &was);

    // One with a mistake is reported like 'fleet config check' does.
    home.configure(&braces.replace("schema", "shcema"));
    let out = home.fleet(&["share", "--json"]);
    let report: Report = decode(&out.stdout).unwrap();
    assert_eq!(
        (out.status.code(), report.problems.is_empty()),
        (Some(3), false)
    );
}

#[test]
fn another_skill_in_the_configuration_is_never_overwritten() {
    let home = configured();
    let sources = ".config/fleet/skills";
    // In no profile: one that differs, and one that is the same.
    home.skill(sources, "notes", "Other.\n");
    home.skill(sources, "draw", "Draw.\n");
    home.skill(CLAUDE, "notes", "One.\n");
    home.skill(CLAUDE, "draw", "Draw.\n");
    home.skill(CLAUDE, "old", "New.\n");
    let theirs = |name| snapshot(&home.at(sources).join(name));
    let was = ["notes", "draw", "old"].map(theirs);
    let (exit, shared) = home.share();
    let expected = [
        ("notes", ErrorCode::NameConflict),
        ("old", ErrorCode::NotManaged),
    ];
    // Nobody paired with the laptop here, and it gets the new skill too.
    assert_eq!((exit, left(&shared)), (Some(5), expected.to_vec()));
    assert_eq!(["notes", "draw", "old"].map(theirs), was);
    assert_eq!(home.placed(CLAUDE), ["draw"]);
    assert_eq!(home.placed(CODEX), ["draw", "old"]);
}

/// The rest of the configuration is for `fleet sync`.
#[test]
fn nothing_is_pinned_or_placed_that_is_not_in_the_list() {
    let home = configured();
    let rules = home.at(".codex/AGENTS.md").display().to_string();
    let config = own(&home).replace(
        ".agents/skills\"\n",
        &format!(
            ".agents/skills\"\n  instructions.file = {rules:?}\n  \
             instructions.parts = [\"rules.md\"]\n"
        ),
    );
    let desk = "\n[profiles.other]\nskills = [\"bob/else\", \"bob/more\"]\n[targets.server]\n\
                platform = \"linux-x86_64\"\ntransport = \"ssh\"\nssh = \"server\"\n\
                fleet = \"/home/example/fleet\"\nprofiles = [\"other\"]\n\
                products.codex.skills = \"/home/example/.codex/skills\"\n";
    let sources = ".config/fleet/skills";
    fs::write(home.at(".config/fleet/rules.md"), "Be kind.\n").unwrap();
    home.skill(sources, "else", "One.\n");
    home.skill(sources, "more", "One.\n");
    home.configure(&(config + desk));
    assert_eq!(home.fleet(&["config", "pin"]).status.code(), Some(0));
    let lock = || fs::read_to_string(home.at(".config/fleet/fleet.lock")).unwrap();
    let pinned = lock();

    // A text that this computer waits for is in the list. An edit for another one is not.
    fs::write(home.at(&rules), "Be kind.\n").unwrap();
    home.skill(sources, "else", "Two.\n");
    home.skill(CLAUDE, "notes", "One.\n");
    let (list, code) = home.list();
    let more = "  'fleet sync' has more to do: the configuration also asks for something that is \
                not\n  in this list.\n";
    assert!(list.contains(more), "{list}");
    assert!(!list.contains("server") && !list.contains("fleet.lock"));
    let line = "\n  bob/instructions for agents \"~/.codex/AGENTS.md\"\n";
    assert!(list.contains(line), "{list}");
    // It does not count for the code either, because nothing happens to it.
    home.skill(sources, "else", "Three.\n");
    assert_eq!(home.list().1, code);
    // What the text says is not in the list, but it is in the code.
    let part = home.at(".config/fleet/rules.md");
    fs::write(&part, "Be loud.\n").unwrap();
    assert_ne!(home.list().1, code);
    fs::write(&part, "Be kind.\n").unwrap();

    let (_, shared) = home.share();
    assert!(shared.has_more);
    assert!(home.at(&rules).is_symlink());
    let synced = shared.sync.unwrap();
    let targets: Vec<_> = synced.computers.iter().map(|c| c.target.as_str()).collect();
    assert_eq!(targets, ["desk", "laptop"]);
    assert_eq!(home.placed(CLAUDE), ["notes", "old"]);
    let (now, new) = (lock(), "\n[[package]]\nname = \"bob/fleet\"");
    assert_eq!(now.split(new).next().unwrap(), pinned);

    // An edit that this computer waits for is in the list, and in the code with its files.
    home.skill(sources, "old", "New.\n");
    let (list, code) = home.list();
    assert!(
        list.contains("\n  bob/old for agents\n  bob/old for claude\n"),
        "{list}"
    );
    assert!(
        list.contains("fleet.lock in line with the files of bob/old.\n"),
        "{list}"
    );
    assert!(!list.contains("laptop"), "{list}");
    home.skill(sources, "old", "Now.\n");
    let (same, other) = home.list();
    assert_eq!(list.split("yes ").next(), same.split("yes ").next());
    assert_ne!(code, other);
    // So is one without a pin, which would make the configuration useless.
    let (start, rest) = now
        .split_once("\n[[package]]\nname = \"bob/more\"")
        .unwrap();
    let rest = rest.split_once("\n[[package]]").unwrap().1;
    let less = format!("{start}\n[[package]]{rest}");
    fs::write(home.at(".config/fleet/fleet.lock"), less).unwrap();
    let (list, code) = home.list();
    assert!(
        list.contains("the files of bob/old and bob/more.\n"),
        "{list}"
    );
    home.skill(sources, "more", "Two.\n");
    assert_ne!(home.list().1, code);
}

#[test]
fn files_of_somebody_else_next_to_the_configuration_stay() {
    let home = Home::with(&[CLAUDE, ".config/fleet/.share"]);
    home.skill(CLAUDE, "notes", "One.\n");
    let own = [".share/mine", ".share.toml", ".share-1"].map(|name| {
        let path = home.at(".config/fleet").join(name);
        fs::write(&path, "Mine.\n").unwrap();
        path
    });
    home.shared();
    for path in own {
        assert_eq!(fs::read_to_string(path).unwrap(), "Mine.\n");
    }
    let all = [
        ".share",
        ".share-1",
        ".share.toml",
        "fleet.lock",
        "fleet.toml",
        "skills",
    ];
    assert_eq!(names(&home.at(".config/fleet")), all);
}

#[test]
fn a_tool_that_nothing_can_be_placed_for_does_not_stop_the_others() {
    let home = Home::with(&[CLAUDE, ".codex", CODEX, ".gemini"]);
    home.skill(CLAUDE, "one", "One.\n");
    // Nobody can make a folder in there.
    chmod(&home.at(".gemini"), 0o555);
    let (list, _) = home.list();
    assert!(list.contains("antigravity: its skills folder is not there and cannot be made: "));
    let (exit, shared) = home.share();
    let antigravity = ("antigravity", ErrorCode::NotPermitted);
    assert_eq!((exit, left(&shared)), (Some(0), vec![antigravity]));
    assert!(!home.config().contains("antigravity"));

    // The folder of a tool in the configuration is gone. That is said once.
    fs::remove_dir_all(home.at(".agents")).unwrap();
    home.skill(CLAUDE, "three", "Three.\n");
    home.skill(CLAUDE, "two", "Two.\n");
    let (exit, shared) = home.share();
    let codex = ("codex", ErrorCode::MissingFile);
    assert_eq!((exit, left(&shared)), (Some(0), vec![antigravity, codex]));
    assert_eq!(home.placed(CLAUDE), ["one", "three", "two"]);
    assert!(!home.at(CODEX).exists());
    fs::create_dir_all(home.at(CODEX)).unwrap();
    chmod(&home.at(".gemini"), 0o755);
    home.shared();
    assert_eq!(home.placed(CODEX), ["one", "three", "two"]);
    assert_eq!(home.placed(ANTIGRAVITY), ["one", "three", "two"]);
}

#[test]
fn one_that_fails_leaves_nothing_and_an_edit_after_it_is_shared() {
    let home = Home::with(&[CLAUDE, ".codex", ".config/fleet"]);
    home.skill(CLAUDE, "notes", "One.\n");
    let folder = home.at(".config/fleet");
    chmod(&folder, 0o555);
    let was = home.all();
    let stopped = error(&home.fleet(&["share", "--json"]));
    assert_eq!(stopped.code, ErrorCode::NotPermitted);
    assert!(
        stopped
            .to_string()
            .contains("the folder of the configuration")
    );
    same(&home.all(), &was);

    // This is only found while it is done.
    chmod(&folder, 0o755);
    let skills = folder.join("skills");
    fs::create_dir(&skills).unwrap();
    chmod(&skills, 0o555);
    let was = home.items();
    let (_, code) = home.list();
    let out = home.fleet(&["share", "--yes", &code, "--json"]);
    assert_eq!(error(&out).code, ErrorCode::Internal);
    same(&home.items(), &was);
    assert!(!home.at(".agents").exists());
    assert_eq!(names(&folder), ["skills"]);

    chmod(&skills, 0o755);
    home.skill(CLAUDE, "notes", "Two.\n");
    home.shared();
    assert_eq!(home.placed(CODEX), ["notes"]);
    let text = fs::read_to_string(home.at(CODEX).join("notes/SKILL.md"));
    assert_eq!(text.unwrap(), "Two.\n");
}

#[test]
fn too_many_files_together_are_found_before_the_question() {
    let home = Home::with(&[CLAUDE]);
    for (name, count) in [("big", 900), ("bigger", 950), ("small", 1)] {
        home.skill(CLAUDE, name, "One.\n");
        for number in 0..count {
            let file = format!("{number}-{}", "x".repeat(240));
            fs::write(home.at(CLAUDE).join(name).join(file), "").unwrap();
        }
    }
    let out = home.fleet(&["share", "--json"]);
    let error = error(&out);
    assert_eq!(error.code, ErrorCode::MessageTooLarge);
    let message = error.to_string();
    let largest = "alice-b/bigger (952 files), alice-b/big (902 files), alice-b/small (3 files)";
    assert!(message.contains(largest), "{message}");
    assert!(message.contains("fleet.lock is larger than"), "{message}");
    assert!(!home.at(".config").exists() && !home.at("state").exists());
    fs::rename(home.at(CLAUDE).join("bigger"), home.at("bigger")).unwrap();
    home.shared();
    assert_eq!(home.placed(CLAUDE), ["big", "small"]);
}

#[test]
fn a_link_out_of_the_tools_is_in_the_list_and_in_the_code() {
    let home = Home::with(&[CLAUDE, ".codex", CODEX, "work", "other"]);
    home.skill("work", "notes", "One.\n");
    home.skill("other", "notes", "One.\n");
    let link = home.at(CODEX).join("notes");
    symlink(home.at("work/notes"), &link).unwrap();
    symlink("../../.agents/skills/notes", home.at(CLAUDE).join("notes")).unwrap();
    // One in the folder of another tool is none of these.
    home.skill(CODEX, "review", "Two.\n");
    symlink(
        "../../.agents/skills/review",
        home.at(CLAUDE).join("review"),
    )
    .unwrap();
    let (list, code) = home.list();
    let line = "  alice-b/notes: from claude and codex\n    That is a link to \"~/work/notes\". \
                Edits there no longer count.\n  alice-b/review: from claude and codex\n\n";
    assert!(list.contains(line), "{list}");

    fs::remove_file(&link).unwrap();
    symlink(home.at("other/notes"), &link).unwrap();
    let was = home.all();
    let out = home.fleet(&["share", "--yes", &code, "--json"]);
    assert_eq!(error(&out).code, ErrorCode::NotApproved);
    same(&home.all(), &was);
    let (_, shared) = home.share();
    let to = home.at("other/notes").display().to_string();
    assert_eq!(shared.skills[1].links, [to]);
    assert!(home.at("other/notes/SKILL.md").exists());
}

#[test]
fn a_link_to_what_is_not_shared_itself_is_in_the_list() {
    let home = Home::with(&[CLAUDE, ".codex", CODEX, "work"]);
    // Fleet leaves the pack alone, but not what a link takes out of it.
    home.skill(CLAUDE, "pack", "Pack.\n");
    fs::create_dir(home.at(CLAUDE).join("pack/.git")).unwrap();
    home.skill(&format!("{CLAUDE}/pack"), "review", "One.\n");
    symlink("pack/review", home.at(CLAUDE).join("review")).unwrap();
    // This is shared, but under another name.
    home.skill(CODEX, "notes", "One.\n");
    symlink(home.at(CODEX).join("notes"), home.at(CLAUDE).join("write")).unwrap();
    let (list, _) = home.list();
    for (name, to) in [
        ("review", ".claude/skills/pack/review"),
        ("write", ".agents/skills/notes"),
    ] {
        let line = format!(
            "  alice-b/{name}: from claude; new for codex\n    That is a link to \"~/{to}\". \
             Edits there no longer count.\n"
        );
        assert!(list.contains(&line), "{list}");
    }
    assert_eq!(list.matches("That is a link").count(), 2, "{list}");
    home.shared();

    // The configuration has it, and a link of the user is in the place.
    let home = configured();
    home.skill("work", "old", "Old.\n");
    fs::create_dir_all(home.at("work")).unwrap();
    symlink(home.at("work/old"), home.at(CLAUDE).join("old")).unwrap();
    let (list, _) = home.list();
    let line = "  bob/old for claude\n    That is a link to \"~/work/old\". Edits there no longer \
                count.\n";
    assert!(list.contains(line), "{list}");
    home.skill(CODEX, "old", "Old.\n");
    fs::remove_file(home.at(CLAUDE).join("old")).unwrap();
    symlink("../../.agents/skills/old", home.at(CLAUDE).join("old")).unwrap();
    let (list, _) = home.list();
    assert!(!list.contains("That is a link"), "{list}");
}

#[test]
fn only_what_is_copied_is_counted() {
    let home = Home::with(&[CLAUDE]);
    for folder in [CLAUDE, ".config/fleet/skills"] {
        home.skill(folder, "notes", "One.\n");
    }
    let has_own = |home: &Home| {
        fs::create_dir_all(home.at(".config/fleet/skills/fleet")).unwrap();
        fs::write(home.at(OWN_SKILL), FLEET_SKILL).unwrap();
    };
    has_own(&home);
    let (list, _) = home.list();
    let line = "\n  Fleet makes \"~/.config/fleet/fleet.toml\".\n";
    assert!(list.contains(line), "{list}");
    home.skill(CLAUDE, "review", "Two.\n");
    let (list, _) = home.list();
    assert!(list.contains("next to it: 2 files, "), "{list}");
    home.shared();

    // The same for a text.
    let home = instructed([Some("One.\n"), None, None]);
    fs::create_dir_all(home.at(".config/fleet/instructions")).unwrap();
    fs::write(home.at(".config/fleet/instructions/general.md"), "One.\n").unwrap();
    has_own(&home);
    let (list, _) = home.list();
    assert!(list.contains(line), "{list}");
    home.skill(CLAUDE, "review", "Two.\n");
    let (list, _) = home.list();
    let line = "puts copies of what is not there yet next to it: 2 files, ";
    assert!(list.contains(line), "{list}");
    let (_, shared) = home.share();
    assert!(shared.instructions[0].is_copied);
}

#[test]
fn a_skill_that_somebody_does_not_want_to_share_stays_where_it_is() {
    let home = Home::full();
    let was = snapshot(&home.at(".claude/skills/draw"));
    let (list, all) = home.list();
    assert!(list.contains("\n  alice-b/draw: from claude"), "{list}");
    let out = home.fleet(&["share", "--json", "--without", "draw"]);
    let (list, code) = (stderr(&out), code_in(&out));
    assert!(!list.contains("alice-b/draw"), "{list}");
    let line = "\n  draw: you asked to leave it out. The next 'fleet share' offers it again\n    \
                \"~/.claude/skills/draw\"\n";
    assert!(list.contains(line), "{list}");

    // A yes is for the whole list, so not with another choice.
    let before = home.all();
    for args in [
        &["share", "--json", "--yes", &code][..],
        &["share", "--json", "--yes", &all, "--without", "draw"],
        &[
            "share",
            "--json",
            "--yes",
            &code,
            "--without",
            "draw",
            "--without",
            "notes",
        ],
    ] {
        assert_eq!(error(&home.fleet(args)).code, ErrorCode::NotApproved);
    }
    // This one is left alone already, and nobody has the other.
    for name in ["deploy", "nobody"] {
        let out = home.fleet(&["share", "--json", "--without", name]);
        assert_eq!(out.status.code(), Some(2));
        let message = error(&out).to_string();
        assert!(
            message.contains(name) && message.contains("draw, notes, review"),
            "{message}"
        );
    }
    same(&home.all(), &before);

    // With the full name too, and with more than one.
    let args = [
        "share",
        "--json",
        "--without",
        "draw",
        "--without",
        "alice-b/review",
    ];
    let code = code_in(&home.fleet(&args));
    let (exit, shared) = read(&home.fleet(&[&args[..], &["--yes", &code]].concat()));
    let alone = ["deploy", "draw", "review"];
    let names: Vec<_> = left(&shared).into_iter().map(|(name, _)| name).collect();
    assert_eq!((exit, &names[..]), (Some(0), &alone[..]));
    assert_eq!(home.placed(CLAUDE), ["notes"]);
    assert_eq!(snapshot(&home.at(".claude/skills/draw")), was);
    for name in ["draw", "review"] {
        assert!(!home.config().contains(name));
        assert!(!home.at(".config/fleet/skills").join(name).exists());
    }

    // Nothing remembers it.
    let (_, shared) = read(&home.fleet(&args));
    assert_eq!((shared.skills.len(), shared.sync), (0, None));
    home.shared();
    assert_eq!(home.placed(CODEX), ["draw", "notes", "review"]);

    let out = home.fleet(&["share", "--json", "--without", "draw"]);
    let message = error(&out).to_string();
    let how = "alice-b/draw is in fleet.toml already. To take it away, take it out of there and run \
               'fleet remove alice-b/draw'";
    assert!(message.contains(how), "{message}");
}

/// Fleet places what a skill requires, so it cannot stay away alone.
#[test]
fn a_skill_that_another_one_requires_is_not_left_out_alone() {
    let home = Home::with(&[CLAUDE, CODEX, ".codex"]);
    home.skill(CLAUDE, "alpha", "One.\n");
    home.skill(CLAUDE, "beta", "Two.\n");
    let run = home.shared().id.unwrap().to_string();
    assert_eq!(home.fleet(&["rollback", &run]).status.code(), Some(0));
    let lock = home.at(".config/fleet/fleet.lock");
    let text = fs::read_to_string(&lock).unwrap();
    let (start, beta) = text.split_at(text.find("name = \"alice-b/beta\"").unwrap());
    let version = "version = \"1\"\n";
    let requires = format!("{version}requires = [\"alice-b/alpha\"]\n");
    fs::write(
        &lock,
        start.to_owned() + &beta.replacen(version, &requires, 1),
    )
    .unwrap();
    let all = home.config();
    let without = |names: &[&str]| {
        let drop =
            |text: String, name: &&str| text.replace(&format!("    \"alice-b/{name}\",\n"), "");
        let text = names.iter().fold(all.clone(), drop);
        assert_ne!(text, all);
        home.configure(&text);
    };
    let left_out = |names: &[&str]| {
        let options = names.iter().flat_map(|name| ["--without", name]);
        let args: Vec<_> = ["share", "--json"].into_iter().chain(options).collect();
        home.fleet(&args)
    };

    // Both are new. The files of an earlier run are there.
    without(&["alpha", "beta"]);
    let message = error(&left_out(&["alpha"])).to_string();
    let how = "--without alpha: alice-b/beta requires it, so leave that one out too";
    assert!(message.contains(how), "{message}");
    let list = stderr(&left_out(&["alpha", "beta"]));
    assert!(
        list.contains("Its files are in skills/alpha next to the configuration already"),
        "{list}"
    );

    // Now the other one only waits for its place.
    without(&["alpha"]);
    let out = left_out(&["alpha"]);
    assert_eq!(out.status.code(), Some(2));
    let message = error(&out).to_string();
    let how = "alice-b/beta requires it, so take that one out of fleet.toml first";
    assert!(message.contains(how), "{message}");

    // Also if it is there for one tool only.
    without(&["alpha", "beta"]);
    let codex = "products.codex]\n";
    let own = format!("{codex}profiles = [\"one\"]\n");
    let text = home.config().replace(codex, &own);
    home.configure(&(text + "\n[profiles.one]\nskills = [\"alice-b/beta\"]\n"));
    let message = error(&left_out(&["alpha"])).to_string();
    assert!(message.contains(how), "{message}");
    let message = error(&left_out(&["beta"])).to_string();
    let how = "alice-b/beta is in fleet.toml already";
    assert!(message.contains(how), "{message}");
    without(&["alpha"]);

    // No tool has it any more, so the list says why it comes.
    fs::remove_dir_all(home.at(CLAUDE).join("alpha")).unwrap();
    let (list, _) = home.list();
    let line = "\nSkills above require these, so they are placed too: alice-b/alpha.\n";
    assert!(list.contains(line), "{list}");
    home.shared();
    assert_eq!(home.placed(CODEX), ["alpha", "beta"]);
}

/// Many disks see one name there.
#[test]
fn names_that_differ_only_in_case_are_all_left_alone() {
    let home = Home::with(&[CLAUDE, ".codex", CODEX]);
    home.skill(CLAUDE, "Review", "One.\n");
    home.skill(CODEX, "review", "One.\n");
    home.shared();
    let shared = home.no_news();
    let both = ["Review", "review"].map(|name| (name, ErrorCode::NameConflict));
    assert_eq!(left(&shared), both);

    // The configuration has it already, and the place of the other tool is taken.
    let home = configured();
    home.skill(CLAUDE, "Old", "Old.\n");
    let (list, _) = home.list();
    assert!(!list.contains("bob/old for claude"), "{list}");
    let theirs = home.at(CLAUDE).join("Old");
    let was = snapshot(&theirs);
    let (_, shared) = home.share();
    assert_eq!(left(&shared), [("Old", ErrorCode::NameConflict)]);
    assert_eq!(snapshot(&theirs), was);
    assert_eq!(names(&home.at(CLAUDE)), ["Old", "fleet"]);
    assert_eq!(home.placed(CODEX), ["old"]);
}

/// The next sync would find a link where the source was.
#[test]
fn a_source_of_the_configuration_stays_where_it_is() {
    let home = configured();
    assert_eq!(home.fleet(&["config", "pin"]).status.code(), Some(0));
    // The sources of the user are in the folder that the tool reads.
    fs::rename(
        home.at(".config/fleet/skills"),
        home.at(".config/fleet/mine"),
    )
    .unwrap();
    let lock = home.at(".config/fleet/fleet.lock");
    let text = fs::read_to_string(&lock).unwrap();
    fs::write(&lock, text.replace("skills/old", "mine/old")).unwrap();
    home.configure(&own(&home).replace(CODEX, ".config/fleet/mine"));
    let source = home.at(".config/fleet/mine/old");
    let was = snapshot(&source);

    home.skill(".config/fleet/mine", "notes", "One.\n");
    let (list, _) = home.list();
    assert!(list.contains("old: ") && list.contains("source of your configuration"));
    let (exit, shared) = home.share();
    // The laptop is not paired.
    assert_eq!(
        (exit, left(&shared)),
        (Some(5), vec![("old", ErrorCode::NotManaged)])
    );
    assert_eq!(snapshot(&source), was);
    assert_eq!(home.placed(".config/fleet/mine"), ["notes"]);
    assert_eq!(home.placed(CODEX), ["notes", "old"]);
}

#[test]
fn variables_and_links_can_move_the_folders_of_a_tool() {
    let home = Home::with(&["own/claude/skills", ".claude", ".codex"]);
    home.skill("own/claude/skills", "notes", "One.\n");
    let run = |home: &Home, args: &[&str], folder: &Path| {
        let mut command = home.command(args);
        command.env("CLAUDE_CONFIG_DIR", folder).output().unwrap()
    };
    let moved = |args: &[&str], folder: &Path| run(&home, args, folder);
    // The usual folder has nothing.
    assert!(!home.list().0.contains("alice-b/notes"));
    let folder = home.at("own/claude");
    let out = moved(&["share", "--json"], &folder);
    let out = moved(&["share", "--yes", &code_in(&out)], &folder);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(home.placed("own/claude/skills"), ["notes"]);
    assert_eq!(home.placed(CODEX), ["notes"]);
    let out = moved(&["share", "--json"], Path::new("own"));
    assert_eq!(error(&out).code, ErrorCode::Usage);

    // The folder of a tool is that of the configuration, so its skills are the copies.
    let home = Home::with(&[".config/fleet/skills", ".codex", CODEX]);
    home.skill(CODEX, "notes", "One.\n");
    let folder = home.at(".config/fleet");
    let out = run(&home, &["share", "--json"], &folder);
    let out = run(
        &home,
        &["share", "--yes", &code_in(&out), "--json"],
        &folder,
    );
    let (exit, shared): (_, Shared) = read(&out);
    assert_eq!(left(&shared), [("claude", ErrorCode::NameConflict)]);
    assert_eq!((exit, home.placed(CODEX)), (Some(0), vec!["notes".into()]));

    // Both tools have one folder, so there is only one of them to place in.
    let home = Home::with(&[".claude", ".codex", CODEX]);
    symlink("../.agents/skills", home.at(CLAUDE)).unwrap();
    home.skill(CODEX, "notes", "One.\n");
    let (exit, shared) = home.share();
    assert_eq!(left(&shared), [("codex", ErrorCode::NameConflict)]);
    let reason = shared.left_alone[0].reason.to_string();
    assert!(reason.contains("general instructions stay"), "{reason}");
    assert_eq!((exit, home.placed(CODEX)), (Some(0), vec!["notes".into()]));
    assert!(home.at(CLAUDE).is_symlink());
    assert!(!home.config().contains("/.claude"));
}

#[test]
fn a_yes_is_only_for_what_was_in_the_list() {
    let home = Home::full();
    let (_, code) = home.list();
    let file = home.at(CLAUDE).join("draw/SKILL.md");
    fs::write(&file, "Drew it.\n").unwrap();
    let was = home.all();
    let out = home.fleet(&["share", "--yes", &code, "--json"]);
    assert_eq!(error(&out).code, ErrorCode::NotApproved);
    assert_eq!(out.status.code(), Some(4));
    same(&home.all(), &was);

    // The list looks the same if a file only gets another name.
    let names = ["a.md", "b.md"].map(|name| home.at(CLAUDE).join("draw").join(name));
    fs::write(&names[0], "A.\n").unwrap();
    let (before, code) = home.list();
    fs::rename(&names[0], &names[1]).unwrap();
    let (after, other) = home.list();
    assert_eq!(before.split("yes ").next(), after.split("yes ").next());
    assert_ne!(code, other);

    // The same while the question is there.
    let terminal = Terminal::start(home.command(&["share", "--json"]));
    assert!(terminal.wait());
    fs::write(&file, "Draws it.\n").unwrap();
    let was = home.items();
    terminal.answer("yes\n");
    assert_eq!(terminal.end().error(), ErrorCode::NotApproved);
    same(&home.items(), &was);
    assert!(!home.at(".config").exists());

    let terminal = Terminal::start(home.command(&["share", "--json"]));
    assert!(terminal.wait());
    terminal.answer("no\n");
    assert_eq!(terminal.end().error(), ErrorCode::NotApproved);
    assert!(!home.at(".config").exists());
    let terminal = Terminal::start(home.command(&["share"]));
    assert!(terminal.wait());
    terminal.answer("yes\n");
    let done = terminal.end();
    assert_eq!(done.exit, Some(0), "{done:?}");
    assert_eq!(home.placed(ANTIGRAVITY), ["draw", "notes", "review"]);
}

#[test]
fn a_managed_computer_gets_its_skills_from_another() {
    let two = Two::new();
    two.pair();
    let home = Home::full();
    let was = home.items();
    let mut command = home.command(&["share", "--json"]);
    let out = command
        .env("FLEET_HOME", two.laptop.root())
        .output()
        .unwrap();
    let error = error(&out);
    assert_eq!(error.code, ErrorCode::WrongTarget);
    // With the name of the computer that these tests run on.
    let message = error.to_string();
    let is_right = message.starts_with("this computer gets its skills from ")
        && message.contains("; run 'fleet share' there.");
    assert!(is_right, "{message}");
    same(&home.items(), &was);
    assert!(!home.at(".config").exists());
}

/// The one that comes with Fleet.
const FLEET_SKILL: &str = include_str!("../skills/fleet/SKILL.md");
const OWN_SKILL: &str = ".config/fleet/skills/fleet/SKILL.md";

#[test]
fn the_skill_of_fleet_belongs_to_its_owner_from_then_on() {
    let home = Home::with(&[".claude", ".codex"]);
    home.shared();
    let read = |file: &str| fs::read_to_string(home.at(file)).unwrap();
    for tool in [CLAUDE, CODEX] {
        assert_eq!(read(&format!("{tool}/fleet/SKILL.md")), FLEET_SKILL);
    }
    home.no_news();
    // Edited, and then taken out of the profile.
    fs::write(home.at(OWN_SKILL), "Mine.\n").unwrap();
    assert_eq!(home.fleet(&["sync"]).status.code(), Some(0));
    home.no_news();
    assert_eq!(read(".claude/skills/fleet/SKILL.md"), "Mine.\n");
    home.configure(&home.config().replace("\"alice-b/fleet\"", ""));
    home.no_news();
    home.skill(CLAUDE, "notes", "One.\n");
    let (_, shared) = home.share();
    assert_eq!(shared.skills.len(), 1);
    assert_eq!(read(OWN_SKILL), "Mine.\n");
}

#[test]
fn the_skill_of_fleet_can_be_left_out() {
    let home = Home::with(&[".claude", ".codex"]);
    let args = ["share", "--json", "--without", "fleet"];
    // Then there is nothing to ask.
    let (exit, shared) = read(&home.fleet(&args));
    assert_eq!((exit, shared.sync), (Some(0), None));
    home.skill(CLAUDE, "notes", "One.\n");
    let out = home.fleet(&args);
    let line =
        "\n  fleet: you asked to leave it out. The next 'fleet share' offers it again\n\nWhat";
    assert!(stderr(&out).contains(line), "{out:?}");
    let (exit, shared) = read(&home.fleet(&[&args[..], &["--yes", &code_in(&out)]].concat()));
    assert_eq!((exit, shared.skills.len()), (Some(0), 1));
    assert!(!home.at(OWN_SKILL).exists());
    // Never placed, so it is offered again.
    home.shared();
    assert!(home.at(OWN_SKILL).exists());
}

#[test]
fn another_skill_that_is_called_fleet_stays() {
    let home = Home::with(&[".claude", ".codex"]);
    home.skill(CLAUDE, "fleet", "For my cars.\n");
    home.shared();
    for file in [OWN_SKILL, ".agents/skills/fleet/SKILL.md"] {
        assert_eq!(fs::read_to_string(home.at(file)).unwrap(), "For my cars.\n");
    }
    home.no_news();
    // One that cannot be shared, one that is no skill and one next to the configuration.
    let home = Home::with(&[".claude", ".codex"]);
    home.skill(CLAUDE, "fleet", "For my cars.\n");
    home.skill(CODEX, "fleet", "For my ships.\n");
    let shared = home.no_news();
    assert_eq!(left(&shared), [("fleet", ErrorCode::NameConflict)]);
    let home = Home::with(&[CLAUDE]);
    fs::write(home.at(CLAUDE).join("fleet"), "My cars.\n").unwrap();
    let shared = home.no_news();
    assert_eq!(left(&shared), [("fleet", ErrorCode::NotManaged)]);
    let home = Home::with(&[CLAUDE]);
    home.skill(".config/fleet/skills", "fleet", "For my cars.\n");
    assert_eq!(home.no_news().skills, []);
}

#[cfg(feature = "crash-test")]
mod crash_test_own {
    use super::*;

    #[test]
    fn an_older_text_of_the_skill_is_updated_unless_somebody_edited_it() {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        // That is what Fleet takes for an older text of its own in these tests.
        const OLDER: &str = "An older text.\n";
        let home = Home::with(&[".claude", ".codex"]);
        home.shared();
        let sync_with = |text: &str| {
            fs::write(home.at(OWN_SKILL), text).unwrap();
            assert_eq!(home.fleet(&["sync"]).status.code(), Some(0));
        };
        sync_with("An older text, and mine.\n");
        home.no_news();
        sync_with(OLDER);
        let more = home.at(".config/fleet/skills/fleet/more.md");
        fs::write(&more, "Mine.\n").unwrap();
        assert_eq!(home.fleet(&["sync"]).status.code(), Some(0));
        home.no_news();
        fs::remove_file(&more).unwrap();
        sync_with(OLDER);

        let config = home.config();
        let (list, _) = home.list();
        let line = "\nThe skill that comes with Fleet gets a newer text. You did not edit it.\n";
        assert!(list.contains(line), "{list}");
        let (exit, shared) = home.share();
        assert_eq!((exit, shared.updates_own_skill), (Some(0), true));
        for file in [OWN_SKILL, ".claude/skills/fleet/SKILL.md"] {
            assert_eq!(fs::read_to_string(home.at(file)).unwrap(), FLEET_SKILL);
        }
        assert_eq!(home.config(), config);
        home.no_news();

        // Together with a new skill. If that fails, the older text is there again.
        sync_with(OLDER);
        home.skill(CLAUDE, "notes", "One.\n");
        let folder = home.at(".config/fleet/skills");
        chmod(&folder, 0o555);
        let (_, code) = home.list();
        let out = home.fleet(&["share", "--yes", &code, "--json"]);
        assert_eq!(error(&out).code, ErrorCode::Internal);
        assert_eq!(fs::read_to_string(home.at(OWN_SKILL)).unwrap(), OLDER);
        chmod(&folder, 0o755);
        let (exit, shared) = home.share();
        let done = (exit, shared.updates_own_skill, shared.skills.len());
        assert_eq!(done, (Some(0), true, 1));
        for tool in [CLAUDE, CODEX] {
            let file = home.at(tool).join("fleet/SKILL.md");
            assert_eq!(fs::read_to_string(file).unwrap(), FLEET_SKILL);
            assert_eq!(home.placed(tool), ["notes"]);
        }
        home.no_news();
    }
}

const OWN_FILES: [&str; 3] = [".claude/CLAUDE.md", ".codex/AGENTS.md", ".gemini/GEMINI.md"];

/// Three tools without skills, and with these instructions.
fn instructed(texts: [Option<&str>; 3]) -> Home {
    let home = Home::with(&[".claude", ".codex", ".gemini"]);
    for (file, text) in OWN_FILES.iter().zip(texts) {
        if let Some(text) = text {
            fs::write(home.at(file), text).unwrap();
        }
    }
    home
}

/// What each tool reads, and whether it comes from Fleet.
fn read_by_tools(home: &Home) -> [Option<(String, bool)>; 3] {
    OWN_FILES.map(|file| {
        let text = fs::read_to_string(home.at(file)).ok()?;
        let to = fs::read_link(home.at(file));
        Some((text, to.is_ok_and(|to| to.starts_with(home.at("state")))))
    })
}

#[test]
fn the_same_instructions_become_one_file_for_every_tool() {
    // Without a line end, or with too many: what they have is what they keep.
    for text in ["Be kind.", "Be kind.\n\n\n"] {
        let home = instructed([Some(text), None, Some(text)]);
        fs::remove_file(home.at(OWN_FILES[2])).unwrap();
        symlink("../.claude/CLAUDE.md", home.at(OWN_FILES[2])).unwrap();
        let (list, code) = home.list();
        let expected = "\nGeneral instructions. Every tool gets this text:\n  \
                        \"instructions/general.md\":\n    \
                        from claude \"~/.claude/CLAUDE.md\"\n    \
                        from antigravity \"~/.gemini/GEMINI.md\"\n    \
                        new for codex \"~/.codex/AGENTS.md\"\n";
        assert!(list.contains(expected), "{list}");
        assert!(!list.contains("Be kind"), "{list}");
        let out = home.fleet(&["share", "--yes", &code]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let ours = || Some((text.to_owned(), true));
        assert_eq!(read_by_tools(&home), [ours(), ours(), ours()]);
        let folder = home.at(".config/fleet");
        let expected = ["fleet.lock", "fleet.toml", "instructions", "skills"];
        assert_eq!(names(&folder), expected);
        let part = folder.join("instructions/general.md");
        assert_eq!(fs::read_to_string(&part).unwrap(), text);
        assert_eq!(
            fs::metadata(&part).unwrap().permissions().mode() & 0o777,
            0o600
        );
        home.no_news();

        // And the way back.
        let text_out = stdout(&out);
        let (_, id) = text_out.split_once("fleet rollback ").unwrap();
        let out = home.fleet(&["rollback", &id[..8]]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let theirs = || Some((text.to_owned(), false));
        assert_eq!(read_by_tools(&home), [theirs(), None, theirs()]);
        assert!(!home.at(OWN_FILES[0]).is_symlink());
        assert!(home.at(OWN_FILES[2]).is_symlink());
        let (list, _) = home.list();
        let line = "\n  alice-b/instructions for codex \"~/.codex/AGENTS.md\"\n";
        assert!(list.contains(line), "{list}");
    }
}

#[test]
fn different_instructions_stay_with_their_own_tool() {
    let home = instructed([Some("One.\n"), Some("Two.\n"), None]);
    let (list, _) = home.list();
    let expected = "\nGeneral instructions. The tools do not have the same, so each keeps exactly \
                    its own text:\n  \
                    \"instructions/claude.md\":\n    from claude \"~/.claude/CLAUDE.md\"\n  \
                    \"instructions/codex.md\":\n    from codex \"~/.codex/AGENTS.md\"\n  \
                    To make one of them later, name the \
                    same file under 'parts' for each tool in\n  \"~/.config/fleet/fleet.toml\", \
                    and run 'fleet sync'.\n  Without a text, as now: antigravity\n";
    assert!(list.contains(expected), "{list}");
    home.shared();
    let [one, two] = ["One.\n", "Two.\n"].map(|text| Some((text.to_owned(), true)));
    assert_eq!(read_by_tools(&home), [one.clone(), two, None]);
    home.no_news();

    // As the list said.
    let config = home.config();
    home.configure(&config.replace("instructions/codex.md", "instructions/claude.md"));
    let out = home.fleet(&["sync"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(read_by_tools(&home), [one.clone(), one.clone(), None]);
    // Now there is one text, so the third gets it, from the same file.
    let (_, shared) = home.share();
    let [text] = &shared.instructions[..] else {
        panic!("{shared:?}")
    };
    assert_eq!(text.parts, ["instructions/claude.md"]);
    assert_eq!(read_by_tools(&home), [one.clone(), one.clone(), one]);

    // Nobody sees this difference in an editor.
    let home = instructed([Some("One.\n"), Some("One."), None]);
    let (list, _) = home.list();
    let line = "\nGeneral instructions. Only the empty space at the end differs, so each tool \
                keeps\nexactly its own text:\n";
    assert!(list.contains(line), "{list}");
    home.shared();
    let [one, two] = ["One.\n", "One."].map(|text| Some((text.to_owned(), true)));
    assert_eq!(read_by_tools(&home), [one, two, None]);
}

#[test]
fn instructions_that_cannot_be_taken_stay_where_they_are() {
    let home = instructed([Some("See @rules.md\n"), Some("Two.\n"), Some(" \n")]);
    let file = home.at(".codex/AGENTS.override.md");
    fs::write(&file, "Mine.\n").unwrap();
    home.skill(CODEX, "notes", "One.\n");
    let was = read_by_tools(&home);
    let (exit, shared) = home.share();
    let expected = [
        ("AGENTS.override.md", ErrorCode::NameConflict),
        ("CLAUDE.md", ErrorCode::UnsafePath),
        ("GEMINI.md", ErrorCode::InvalidValue),
    ];
    assert_eq!((exit, left(&shared)), (Some(0), expected.to_vec()));
    assert_eq!((shared.instructions, read_by_tools(&home)), (vec![], was));
    assert!(!home.at(".config/fleet/instructions").exists());

    // The text of the others is not the only one, so nobody else gets it.
    fs::remove_file(&file).unwrap();
    fs::remove_file(home.at(OWN_FILES[2])).unwrap();
    let (list, _) = home.list();
    let line = "\nGeneral instructions. Another tool has some that Fleet leaves alone, so nobody \
                else\ngets this text:\n  \"instructions/codex.md\":\n";
    assert!(list.contains(line), "{list}");
    assert!(!list.contains("To make one of them"), "{list}");
    let (_, shared) = home.share();
    let [text] = &shared.instructions[..] else {
        panic!("{shared:?}")
    };
    assert_eq!((text.had_by.len(), text.new_for.len()), (1, 0));
    assert_eq!(text.parts, ["instructions/codex.md"]);
    assert_eq!(read_by_tools(&home)[2], None);
    let out = home.fleet(&["share"]);
    assert!(!stdout(&out).contains("rules.md"), "{out:?}");
}

#[test]
fn a_text_that_is_a_link_or_that_cannot_be_replaced_is_in_the_list() {
    let home = instructed([None, None, None]);
    fs::create_dir(home.at("work")).unwrap();
    fs::write(home.at("work/rules.md"), "One.\n").unwrap();
    fs::write(home.at("work/other.md"), "One.\n").unwrap();
    let link = home.at(OWN_FILES[0]);
    symlink(home.at("work/rules.md"), &link).unwrap();
    chmod(&home.at(".gemini"), 0o555);
    let (list, code) = home.list();
    let line = "    from claude \"~/.claude/CLAUDE.md\"\n    That is a link to \
                \"~/work/rules.md\". Edits there no longer count.\n    new for codex \
                \"~/.codex/AGENTS.md\"\n";
    assert!(list.contains(line), "{list}");

    // The same text, but from another place.
    fs::remove_file(&link).unwrap();
    symlink(home.at("work/other.md"), &link).unwrap();
    let was = home.all();
    let out = home.fleet(&["share", "--yes", &code, "--json"]);
    assert_eq!(error(&out).code, ErrorCode::NotApproved);
    same(&home.all(), &was);
    let (exit, shared) = home.share();
    let to = home.at("work/other.md").display().to_string();
    assert_eq!((exit, &shared.instructions[0].links), (Some(0), &vec![to]));
    let one = || Some(("One.\n".to_owned(), true));
    assert_eq!(read_by_tools(&home), [one(), one(), None]);
    assert!(!home.at("work/other.md").is_symlink());

    // Nothing can be placed in this folder, so the others go on without it.
    let home = instructed([Some("One.\n"), Some("One.\n"), None]);
    home.skill(CLAUDE, "notes", "One.\n");
    fs::create_dir(home.at(".agents")).unwrap();
    chmod(&home.at(".codex"), 0o555);
    let (exit, shared) = home.share();
    let agents = ("AGENTS.md", ErrorCode::NotPermitted);
    assert_eq!((exit, left(&shared)), (Some(0), vec![agents]));
    assert_eq!(read_by_tools(&home)[0], one());
    assert_eq!(home.placed(CODEX), ["notes"]);
}

/// What stays as it is does not become what the link of another tool leads to.
#[test]
fn a_link_to_the_text_of_a_tool_that_is_left_alone_is_in_the_list() {
    for is_first in [true, false] {
        let home = instructed([None, Some("One.\n"), None]);
        symlink("../.codex/AGENTS.md", home.at(OWN_FILES[0])).unwrap();
        fs::create_dir(home.at(".agents")).unwrap();
        if is_first {
            fs::write(home.at(".codex/AGENTS.override.md"), "Mine.\n").unwrap();
        } else {
            chmod(&home.at(".codex"), 0o555);
        }
        let (list, _) = home.list();
        let line = "    from claude \"~/.claude/CLAUDE.md\"\n    That is a link to \
                    \"~/.codex/AGENTS.md\". Edits there no longer count.\n";
        assert!(list.contains(line), "{list}");
        let (exit, shared) = home.share();
        let to = home.at(OWN_FILES[1]).display().to_string();
        assert_eq!((exit, &shared.instructions[0].links), (Some(0), &vec![to]));
        assert_eq!(shared.left_alone.len(), 1);
        let one = |is_ours| Some(("One.\n".to_owned(), is_ours));
        assert_eq!(read_by_tools(&home), [one(true), one(false), None]);
    }
}

#[test]
fn an_import_is_found_and_the_list_warns_if_it_goes_to_another_tool() {
    // Without the backslash this is not one path, and without the link not the right folder.
    let home = instructed([Some("Read @my\\ rules.md first.\n"), None, None]);
    let left_alone = "\nLeft alone:\n  \"CLAUDE.md\": it imports a file with '@' and ";
    assert!(home.list().0.contains(left_alone));
    fs::create_dir_all(home.at("work/rules")).unwrap();
    fs::write(home.at("work/all.md"), "Read @./rules first.\n").unwrap();
    fs::remove_file(home.at(OWN_FILES[0])).unwrap();
    symlink("../work/all.md", home.at(OWN_FILES[0])).unwrap();
    assert!(home.list().0.contains(left_alone));

    let warning = "    It takes in another file with '@'. Not every tool can do that.\n";
    fs::write(home.at("work/all.md"), "Read @~/work/more.md first.\n").unwrap();
    let (list, _) = home.list();
    let line = format!(
        "    new for codex \"~/.codex/AGENTS.md\"\n    new for antigravity \
                        \"~/.gemini/GEMINI.md\"\n{warning}"
    );
    assert!(list.contains(&line), "{list}");
    // It stays with the tool that has it, so there is nothing to say.
    fs::write(home.at(OWN_FILES[1]), "Two.\n").unwrap();
    assert!(!home.list().0.contains(warning));
}

/// The configuration and the environment have to mean the same folder.
#[test]
fn the_instructions_of_a_tool_that_was_moved_are_left_alone() {
    let home = instructed([Some("Old.\n"), None, None]);
    home.skill(CLAUDE, "notes", "One.\n");
    fs::create_dir(home.at(".claude-work")).unwrap();
    let own = home.at(".claude/skills").display().to_string();
    home.configure(&format!(
        "schema = 1\nowner = \"alice\"\n[targets.desk]\nplatform = \"{}\"\n\
         transport = \"local\"\nprofiles = [\"shared\"]\nproducts.claude.skills = {own:?}\n\
         [profiles.shared]\nskills = []\n",
        fleet::version::platform()
    ));
    fs::write(home.at(".config/fleet/fleet.lock"), "schema = 1\n").unwrap();
    let moved = |args: &[&str]| {
        let mut command = home.command(args);
        command.env("CLAUDE_CONFIG_DIR", home.at(".claude-work"));
        command.output().unwrap()
    };
    for text in [None, Some("Work.\n")] {
        if let Some(text) = text {
            fs::write(home.at(".claude-work/CLAUDE.md"), text).unwrap();
        }
        let out = moved(&["share", "--json"]);
        let list = stderr(&out);
        assert!(!list.contains("General instructions"), "{list}");
        let line = "\n  \"CLAUDE.md\": the configuration has another skills folder for claude, ";
        assert!(list.contains(line), "{list}");
        assert!(
            list.contains("\n    \"~/.claude-work/CLAUDE.md\"\n"),
            "{list}"
        );
    }
    let out = moved(&["share", "--json"]);
    let out = moved(&["share", "--yes", &code_in(&out), "--json"]);
    let (exit, shared) = read(&out);
    assert_eq!((exit, shared.instructions), (Some(0), vec![]));
    let work = fs::read_to_string(home.at(".claude-work/CLAUDE.md")).unwrap();
    assert_eq!(work, "Work.\n");
    let old = Some(("Old.\n".to_owned(), false));
    assert_eq!(read_by_tools(&home), [old, None, None]);

    // Without the variable both are the same folder again.
    let (list, _) = home.list();
    assert!(
        list.contains("    from claude \"~/.claude/CLAUDE.md\"\n"),
        "{list}"
    );
}

/// An older Fleet placed one part with a line end that the part itself does not have.
#[test]
fn a_text_of_one_part_is_placed_as_it_is() {
    let home = instructed([Some("One.\n"), None, None]);
    home.shared();
    let part = home.at(".config/fleet/instructions/general.md");
    fs::write(&part, "One.").unwrap();
    let (list, _) = home.list();
    let lines = "\nThe configuration has these already, and they are placed too:\n  \
                 alice-b/instructions for antigravity \"~/.gemini/GEMINI.md\"\n  \
                 alice-b/instructions for claude \"~/.claude/CLAUDE.md\"\n  \
                 alice-b/instructions for codex \"~/.codex/AGENTS.md\"\n";
    assert!(list.contains(lines), "{list}");
    assert!(!list.contains("That is a link"), "{list}");
    home.shared();
    let one = || Some(("One.".to_owned(), true));
    assert_eq!(read_by_tools(&home), [one(), one(), one()]);
    home.no_news();
}

#[test]
fn a_file_with_another_text_in_the_folder_of_the_configuration_stays() {
    let home = instructed([Some("One.\n"), None, None]);
    let folder = home.at(".config/fleet/instructions");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("general.md"), "Mine.\n").unwrap();
    home.shared();
    assert_eq!(names(&folder), ["general-2.md", "general.md"]);
    assert_eq!(
        fs::read_to_string(folder.join("general.md")).unwrap(),
        "Mine.\n"
    );
    let one = || Some(("One.\n".to_owned(), true));
    assert_eq!(read_by_tools(&home), [one(), one(), one()]);

    // One that is the file of the tool itself, under a second name, cannot be both.
    let home = instructed([Some("One.\n"), None, None]);
    fs::create_dir_all(home.at(".config/fleet/instructions")).unwrap();
    let part = home.at(".config/fleet/instructions/general.md");
    fs::hard_link(home.at(OWN_FILES[0]), &part).unwrap();
    home.shared();
    assert_eq!(read_by_tools(&home), [one(), one(), one()]);
    assert!(home.config().contains("general-2.md"));
    // A link to it can go.
    let home = instructed([None, None, None]);
    fs::create_dir_all(home.at(".config/fleet/instructions")).unwrap();
    let part = home.at(".config/fleet/instructions/general.md");
    fs::write(&part, "One.\n").unwrap();
    symlink(&part, home.at(OWN_FILES[0])).unwrap();
    home.shared();
    assert_eq!(read_by_tools(&home), [one(), one(), one()]);
    assert!(!home.config().contains("general-2.md"));

    // Somebody changes the text while the question is there.
    let home = instructed([Some("One.\n"), None, None]);
    let (_, code) = home.list();
    fs::write(home.at(OWN_FILES[0]), "Two.\n").unwrap();
    let out = home.fleet(&["share", "--yes", &code, "--json"]);
    assert_eq!(error(&out).code, ErrorCode::NotApproved);
    assert!(!home.at(".config").exists());
}

#[cfg(feature = "crash-test")]
mod crash_test {
    use std::collections::BTreeSet;
    use std::io::{BufRead, BufReader, Write};
    use std::process::Stdio;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn the_first_one_that_was_killed_anywhere_is_finished_by_the_next() {
        killed_anywhere(true);
    }

    #[test]
    fn a_later_one_that_was_killed_anywhere_is_finished_by_the_next() {
        killed_anywhere(false);
    }

    /// Durable files and links under `folder`, ignoring `.tmp-` and `.share-`
    /// scratch files whose atomic publishing is already covered by `tests/store.rs`.
    fn durable_state(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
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

    /// Every point with a distinct durable state on disk, or every point if
    /// `FLEET_TEST_ALL` is set (like `tests/recovery.rs`).
    fn points(start: &impl Fn() -> Home) -> Vec<usize> {
        let home = start();
        let code = code_in(&home.command(&["share", "--json"]).output().unwrap());
        let mut child = home
            .command(&["share", "--yes", &code])
            .env("FLEET_PAUSE_AT", "1-")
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
                if is_all || seen.insert(durable_state(&home.path)) {
                    chosen.push(at);
                }
                stdin.write_all(b"\n").unwrap();
                stdin.flush().unwrap();
            }
        }
        assert!(child.wait().unwrap().code().is_some());
        chosen
    }

    fn killed_anywhere(is_new: bool) {
        fleet::crash::NO_FLUSH.store(true, Ordering::Relaxed);
        let start = || {
            let home = match is_new {
                true => Home::with(&[CLAUDE, CODEX, ".codex", ".gemini"]),
                false => configured(),
            };
            // The tools have a folder, a link, and no place for it. The skill of Fleet is
            // nowhere yet.
            home.skill(CLAUDE, "extra", "Extra.\n");
            symlink(home.at(CLAUDE).join("extra"), home.at(CODEX).join("extra")).unwrap();
            fs::write(home.at(OWN_FILES[1]), "Be kind.").unwrap();
            home
        };
        let run = |home: &Home, args: &[&str]| home.command(args).output().unwrap();
        let steps = points(&start);
        let kills = AtomicUsize::new(0);
        terminal::each(&steps, |&at| {
            let home = start();
            let was = home.items();
            let old = (!is_new).then(|| home.config());
            let ours = || Some(("Be kind.".to_owned(), true));
            let ask = || run(&home, &["share", "--json"]);
            let code = code_in(&ask());
            let mut command = home.command(&["share", "--yes", &code]);
            command.env("FLEET_CRASH_AT", at.to_string());
            let out = command.output().unwrap();
            assert!(out.status.code().is_none(), "{at}: {out:?}");
            kills.fetch_add(1, Ordering::Relaxed);
            // What is there is the old configuration or a new one that is right.
            let check = run(&home, &["config", "check"]);
            let now = home
                .at(".config/fleet/fleet.toml")
                .exists()
                .then(|| home.config());
            if now == old {
                same(&home.items(), &was);
            } else {
                assert_eq!(check.status.code(), Some(0), "{at}: {check:?}");
            }

            let is_done = |tool| {
                let has_text = read_by_tools(&home)[..2] == [ours(), ours()];
                has_text && home.placed(tool).contains(&"extra".into())
            };
            let asked = ask();
            if asked.status.code() == Some(4) {
                run(&home, &["share", "--yes", &code_in(&asked)]);
            }
            assert!(is_done(CLAUDE) && is_done(CODEX), "{at}");
            for tool in [CLAUDE, CODEX] {
                let text = fs::read_to_string(home.at(tool).join("fleet/SKILL.md"));
                assert_eq!(text.unwrap(), FLEET_SKILL, "{at}");
            }
            // A file that was being written can stay behind, under a name of its own.
            let is_left = |name: &String| [".tmp-", ".share-"].iter().any(|s| name.starts_with(s));
            let mut folder = names(&home.at(".config/fleet"));
            folder.retain(|name| !is_left(name));
            let expected = ["fleet.lock", "fleet.toml", "instructions", "skills"];
            assert_eq!(folder, expected, "{at}");
            // Every sync that there was is undone. One that has to wait for a later one is
            // refused, and has its turn after that. A rollback leaves a record too: that is
            // not one to undo.
            let mut syncs = names(&home.at("state/syncs"));
            syncs.retain(|name| !is_left(name));
            // Most of the time the last one goes first.
            let made = |id: &String| {
                fs::metadata(home.at("state/syncs").join(id))
                    .unwrap()
                    .modified()
                    .unwrap()
            };
            syncs.sort_by_key(|id| std::cmp::Reverse(made(id)));
            for _ in 0..syncs.len() {
                syncs.retain(|id| {
                    let id = id.trim_end_matches(".json");
                    run(&home, &["rollback", id]).status.code() != Some(0)
                });
            }
            assert!(syncs.is_empty(), "{at}: {syncs:?}");
            let now = home.items();
            let gone: Vec<_> = was.iter().filter(|item| !now.contains(item)).collect();
            assert!(gone.is_empty(), "{at}: {gone:?}");
            let theirs = Some(("Be kind.".to_owned(), false));
            assert_eq!(read_by_tools(&home)[..2], [None, theirs], "{at}");
        });
        let kills = kills.into_inner();
        assert!(kills > 80, "{kills}");
    }
}
