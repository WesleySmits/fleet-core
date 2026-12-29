use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use fleet::config::{Change, ChosenBy, File, Location, MAX_FILE_BYTES, PinReport, Report, load};
use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::failure::Failure;
use fleet::model::{Desired, Digest, MAX_INSTRUCTIONS_BYTES, MAX_PACKAGE_BYTES, Platform, Route};
use tempfile::TempDir;

const CONFIG: &str = r#"schema = 1
owner = "alice"

[targets.desk]
platform = "macos-arm64"
transport = "local"
profiles = ["work"]

[targets.desk.products.codex]
skills = "/Users/example/.codex/skills"

[profiles.work]
skills = [
  "example/format-note",
]
"#;

/// Two packages; the selected one requires the other.
fn lock() -> String {
    let package = |name: &str, requires: &str| {
        format!(
            r#"
[[package]]
name = "example/{name}"
kind = "skill"
version = "1.0.0"
license = "MIT"
source = "skills/{name}"
requires = [{requires}] # of {name}

[[package.files]]
path = "SKILL.md" # of {name}
sha256 = "{}"
size = 6 # of {name}
executable = false
"#,
            Digest::of(b"skill\n").hex()
        )
    };
    let first = package("format-note", r#""example/other""#);
    format!("schema = 1\n{first}{}", package("other", ""))
}

/// A folder with both files and the two sources they refer to.
fn folder(config: &str, lock: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("fleet.toml"), config).unwrap();
    fs::write(dir.path().join("fleet.lock"), lock).unwrap();
    for name in ["format-note", "other"] {
        let source = dir.path().join("skills").join(name);
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("SKILL.md"), "skill\n").unwrap();
    }
    dir
}

fn check(dir: &Path) -> (Report, Option<Desired>) {
    let path = dir.join("fleet.toml").into_os_string();
    let checked = load(&Location::choose(Some(path), None, None).unwrap());
    assert_eq!(checked.folder, dir);
    assert_eq!(
        checked.desired.is_some(),
        checked.report.problems.is_empty()
    );
    (checked.report, checked.desired)
}

type Found = Vec<(File, Option<u32>, ErrorCode)>;

fn problems(dir: &Path) -> Found {
    let found = check(dir).0.problems.into_iter();
    found.map(|p| (p.file, p.line, p.code)).collect()
}

fn line_of(text: &str, marker: &str) -> u32 {
    let at = text.find(marker).expect("the marker is in the text");
    text[..at].matches('\n').count() as u32 + 1
}

fn replaced(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "{from}");
    text.replacen(from, to, 1)
}

/// Each change gives exactly one problem, on the line that holds the marker.
fn expect(file: File, code: ErrorCode, changes: &[(&str, &str, &str)]) {
    for (from, to, marker) in changes {
        let (mut config, mut lock) = (CONFIG.to_owned(), lock());
        let text = match file {
            File::Config => &mut config,
            File::Lock => &mut lock,
        };
        *text = replaced(text, from, to);
        let expected = vec![(file, Some(line_of(text, marker)), code)];
        assert_eq!(
            problems(folder(&config, &lock).path()),
            expected,
            "{from} -> {to}"
        );
    }
}

#[test]
fn a_valid_configuration_gives_everything_that_planning_needs() {
    let dir = folder(CONFIG, &lock());
    let desired = check(dir.path()).1.expect("no problems");

    assert_eq!(desired.config, Digest::of(CONFIG.as_bytes()));
    assert_eq!(desired.lock, Digest::of(lock().as_bytes()));
    assert_eq!(desired.owner.as_str(), "alice");
    let target = &desired.targets[&"desk".parse().unwrap()];
    assert_eq!(target.platform, Platform::MacosArm64);
    assert_eq!(
        target.products[&"codex".parse().unwrap()],
        "/Users/example/.codex/skills"
    );

    let (skill, profiles) = target.skills.first_key_value().unwrap();
    assert_eq!(profiles.iter().collect::<Vec<_>>(), ["work"]);
    let closure = desired.closure(skill).unwrap();
    let names: Vec<_> = closure.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["example/other", "example/format-note"]);
    let package = closure[1];
    assert_eq!(package.license, "MIT");
    assert_eq!(package.version, "1.0.0");
    assert_eq!(package.source.as_str(), "skills/format-note");
    assert_eq!(package.files[0].path.as_str(), "SKILL.md");
    assert_eq!(package.files[0].sha256, Digest::of(b"skill\n"));
    assert_eq!(
        (package.files[0].size, package.files[0].executable),
        (6, false)
    );
    // Calculated outside Fleet, from the document that docs/contracts.md describes.
    assert_eq!(package.tree.hex(), TREE);
}

/// `{"data":{"files":[{"executable":false,"path":"SKILL.md","sha256":…,"size":6}]},"major":1,"schema":"fleet.tree"}`
const TREE: &str = "6f0578383456011edf03856301dcd71327dc9b8a3c522e459424a8f607c6be33";

#[test]
fn the_details_of_a_package_are_kept_and_all_count_in_its_tree() {
    let digest = Digest::of(b"");
    let extra = format!(
        "[[package.files]]\npath = \"A.sh\"\nsha256 = \"{}\"\nsize = 0\nexecutable = true\n",
        digest.hex()
    );
    let config = replaced(CONFIG, "macos-arm64", "linux-x86_64");
    let dir = folder(&config, &(lock() + &extra));
    fs::write(dir.path().join("skills/other/A.sh"), "").unwrap();
    let desired = check(dir.path()).1.expect("no problems");
    let target = &desired.targets[&"desk".parse().unwrap()];
    assert_eq!(target.platform, Platform::LinuxX86_64);
    let package = &desired.packages[&"example/other".parse().unwrap()];
    assert!(package.files[1].executable);
    // The lock lists A.sh last, the tree is sorted.
    assert_eq!(
        package.tree.hex(),
        "d4e79c546f408315b3f3046087cb00eb89760ee5fbf8e8ea90c84353a6d828ac"
    );
}

#[test]
fn an_incomplete_value_gives_an_error_instead_of_a_part() {
    let skill = "example/format-note".parse().unwrap();
    let other = "example/other".parse().unwrap();
    let desired = check(folder(CONFIG, &lock()).path()).1.unwrap();

    let mut incomplete = desired.clone();
    incomplete.packages.remove(&other);
    let error = incomplete.closure(&skill).unwrap_err();
    assert_eq!(error.code, ErrorCode::MissingPin);

    let mut circular = desired;
    let package = circular.packages.get_mut(&other).unwrap();
    package.requires.insert(skill.clone());
    let error = circular.closure(&skill).unwrap_err();
    assert_eq!(error.code, ErrorCode::DependencyCycle);
}

/// What a target over SSH has in the place of `transport = "local"`.
fn ssh(host: &str, fleet: &str, more: &str) -> String {
    format!("transport = \"ssh\"\nssh = \"{host}\"\nfleet = \"{fleet}\"\n{more}")
}

#[test]
fn a_target_over_ssh_says_how_to_reach_it() {
    let route = |text: &str| {
        let config = replaced(CONFIG, "transport = \"local\"", text);
        let desired = check(folder(&config, &lock()).path()).1.expect(text);
        desired.targets[&"desk".parse().unwrap()].route.clone()
    };
    assert_eq!(route("transport = \"local\""), None);
    let mut expected = Route {
        host: "Desk_1.example-a".into(),
        fleet: "/opt/Fleet_1.0-a/fleet".into(),
        ssh_config: None,
    };
    let (host, fleet) = (expected.host.clone(), expected.fleet.clone());
    assert_eq!(route(&ssh(&host, &fleet, "")), Some(expected.clone()));
    // Only this computer reads the last one, so it can have any name.
    expected.ssh_config = Some("/Users/example/my ssh/config".into());
    let more = "ssh_config = \"/Users/example/my ssh/config\"";
    assert_eq!(route(&ssh(&host, &fleet, more)), Some(expected));
    route(&ssh(&"a".repeat(255), "/fleet", ""));
    let with_user = "Alice_1.b-c@Desk_1.example-a";
    let found = route(&ssh(with_user, "/fleet", "")).unwrap();
    assert_eq!(found.host, with_user);
}

#[test]
fn a_target_can_say_where_its_projects_are() {
    let local = "transport = \"local\"";
    let folders = |text: &str| {
        let config = replaced(CONFIG, local, &format!("{local}\n{text}"));
        let desired = check(folder(&config, &lock()).path()).1.expect(text);
        desired.targets[&"desk".parse().unwrap()].projects.clone()
    };
    assert_eq!(folders(""), Vec::<String>::new());
    let text = "projects = [\"/srv/my work\", \"/home/example/Projects\"]";
    assert_eq!(folders(text), ["/home/example/Projects", "/srv/my work"]);
    for (code, list) in [
        (ErrorCode::UnsafePath, "\"Projects\""),
        (ErrorCode::UnsafePath, "\"~/Projects\""),
        (ErrorCode::UnsafePath, "\"/a/../b\""),
        (ErrorCode::InvalidValue, "\"/a\", \"/a\""),
        (ErrorCode::InvalidValue, &"\"/a\",".repeat(21)),
    ] {
        let text = format!("{local}\nprojects = [{list}]");
        expect(File::Config, code, &[(local, &text, "projects = ")]);
    }
}

#[test]
fn a_tool_only_says_what_differs_from_its_name() {
    let with = |tools: &str| folder(&format!("{CONFIG}{tools}"), &lock());
    let desired = |tools: &str| check(with(tools).path()).1.expect(tools);
    assert_eq!(desired("").tools, []);
    let tools = "[tools.python]\nformula = \"python@3.13\"\ncommand = \"python3\"\n[tools.gh]\n";
    let tools = desired(tools).tools.into_iter();
    let tools: Vec<_> = tools
        .map(|tool| {
            [
                tool.name.into(),
                tool.formula.into(),
                String::from(tool.command),
            ]
        })
        .collect();
    assert_eq!(tools, [["gh"; 3], ["python", "python@3.13", "python3"]]);

    for (code, wrong) in [
        (ErrorCode::InvalidValue, "[tools.Gh]"),
        (ErrorCode::InvalidValue, "[tools.\"node@24\"]"),
        (
            ErrorCode::InvalidValue,
            "[tools.gh]\nformula = \"example/tap/gh\"",
        ),
        (ErrorCode::InvalidValue, "[tools.gh]\nformula = \"--cask\""),
        (ErrorCode::InvalidValue, "[tools.gh]\ncommand = \"../gh\""),
        (ErrorCode::UnknownField, "[tools.gh]\nversion = \"2\""),
    ] {
        let found = problems(with(wrong).path());
        let codes: Vec<_> = found.into_iter().map(|(_, _, code)| code).collect();
        assert_eq!(codes, [code], "{wrong}");
    }
}

/// What stands here gets to `ssh` and to the shell of another computer.
#[test]
fn a_route_can_hold_no_option_and_nothing_that_a_shell_takes_for_more() {
    let local = "transport = \"local\"";
    let expect = |code, text: &str, marker: &str| {
        expect(File::Config, code, &[(local, text, marker)]);
    };
    let long = "a".repeat(256);
    for host in [
        "",
        "-v",
        "-oProxyCommand=x",
        "alice@",
        "@desk",
        "-lalice@desk",
        "alice@-v",
        "alice@bob@desk",
        "alice:x@desk",
        "a b@desk",
        "$(x)@desk",
        "desk:22",
        "[::1]",
        "a b",
        "a;b",
        "$(x)",
        "a/b",
        "a%h",
        "a\\nb",
        "caf\u{e9}",
        &long,
    ] {
        let text = ssh(host, "/opt/fleet", "");
        expect(ErrorCode::InvalidValue, &text, "ssh = ");
    }
    let long = format!("/{long}");
    for path in [
        "",
        "/",
        "fleet",
        "~/fleet",
        "-x",
        "/a b",
        "/a;b",
        "/$HOME/fleet",
        "/a'b",
        "/a\\\\b",
        "/a\\nb",
        "/a*",
        "/a/../b",
        "/a//b",
        "/a/",
        "/caf\u{e9}",
        &long,
    ] {
        let text = ssh("desk", path, "");
        expect(ErrorCode::UnsafePath, &text, "fleet = ");
    }
    for path in ["", "config", "~/config", "/a/../b", "/a\\nb"] {
        let text = ssh("desk", "/fleet", &format!("ssh_config = \"{path}\""));
        expect(ErrorCode::UnsafePath, &text, "ssh_config = ");
    }
    for missing in ["ssh = \"desk\"\n", "fleet = \"/fleet\"\n"] {
        let text = replaced(&ssh("desk", "/fleet", ""), missing, "");
        expect(ErrorCode::MissingField, &text, "[targets.desk]");
    }
    // Otherwise somebody could think that this target is reached over SSH.
    for (key, value) in [
        ("ssh", "desk"),
        ("fleet", "/fleet"),
        ("ssh_config", "/config"),
    ] {
        let text = format!("{local}\n{key} = \"{value}\"");
        expect(ErrorCode::UnknownField, &text, &format!("{key} = "));
    }
}

#[test]
fn unknown_fields_are_reported_at_every_level() {
    use File::*;
    let unknown = ErrorCode::UnknownField;
    expect(
        Config,
        unknown,
        &[
            ("owner =", "extra = 1\nowner =", "extra"),
            ("transport", "extra = 1\ntransport", "extra"),
            ("skills = \"", "extra = 1\nskills = \"", "extra"),
            ("skills = [", "extra = 1\nskills = [", "extra"),
        ],
    );
    expect(
        Lock,
        unknown,
        &[
            ("schema = 1", "schema = 1\nextra = 1", "extra"),
            ("kind", "extra = 1\nkind", "extra"),
            ("size", "extra = 1\nsize", "extra"),
        ],
    );
}

#[test]
fn paths_that_could_lead_elsewhere_are_refused() {
    let bad = [
        "../x",
        "a/../b",
        "a/..",
        "/etc",
        "~/x",
        "~",
        "a\\\\b",
        "a//b",
        "a/",
        ".",
        "",
        "caf\u{e9}",
        "cafe\u{301}",
        "a b",
    ];
    for path in bad {
        let source = format!("source = \"{path}\"");
        let file = format!(
            "path = \"{path}\" # extra\nsha256 = \"{}\"\nsize = 1\nexecutable = false\n\n[[package.files]]\npath = \"SKILL.md\"",
            "0".repeat(64)
        );
        expect(
            File::Lock,
            ErrorCode::UnsafePath,
            &[
                ("source = \"skills/other\"", &source, &source),
                ("path = \"SKILL.md\"", &file, "# extra"),
            ],
        );
    }
    for path in [
        "~/skills",
        "skills",
        "",
        "/",
        "/a/../b",
        "/a//b",
        "/a/",
        "/a/./b",
        "/a\\nb",
        "/a\\u200Bb",
        "/a\\u061Cb",
    ] {
        let to = format!("skills = \"{path}\"");
        let from = "skills = \"/Users/example/.codex/skills\"";
        expect(File::Config, ErrorCode::UnsafePath, &[(from, &to, &to)]);
    }
}

#[test]
fn symbolic_links_inside_a_source_are_refused() {
    let lock = lock();
    let outside = TempDir::new().unwrap();
    fs::write(outside.path().join("SKILL.md"), "skill\n").unwrap();
    let source_line = Some(line_of(&lock, "source = \"skills/other\""));
    let file_line = Some(line_of(&lock, "# of other\nsha256"));

    let dir = folder(CONFIG, &lock);
    let skill = dir.path().join("skills/other/SKILL.md");
    fs::remove_file(&skill).unwrap();
    symlink(outside.path().join("SKILL.md"), &skill).unwrap();
    assert_eq!(
        problems(dir.path()),
        [(File::Lock, file_line, ErrorCode::UnsafePath)]
    );

    let dir = folder(CONFIG, &lock);
    let source = dir.path().join("skills/other");
    fs::remove_dir_all(&source).unwrap();
    symlink(outside.path(), &source).unwrap();
    assert_eq!(
        problems(dir.path()),
        [(File::Lock, source_line, ErrorCode::UnsafePath)]
    );

    // A link higher up leads elsewhere just as well.
    let dir = folder(CONFIG, &lock);
    fs::rename(dir.path().join("skills"), dir.path().join("real")).unwrap();
    symlink("real", dir.path().join("skills")).unwrap();
    let found = problems(dir.path());
    assert_eq!(found.len(), 2);
    assert_eq!(found[1], (File::Lock, source_line, ErrorCode::UnsafePath));
}

#[test]
fn a_missing_source_or_file_is_reported_where_it_is_pinned() {
    let lock = lock();
    let dir = folder(CONFIG, &lock);
    let source = dir.path().join("skills/other");
    fs::remove_file(source.join("SKILL.md")).unwrap();
    let line = Some(line_of(&lock, "# of other\nsha256"));
    let missing = ErrorCode::MissingFile;
    assert_eq!(problems(dir.path()), [(File::Lock, line, missing)]);

    fs::create_dir(source.join("SKILL.md")).unwrap();
    let not_a_file = [(File::Lock, line, ErrorCode::InvalidValue)];
    assert_eq!(problems(dir.path()), not_a_file);

    fs::remove_dir_all(&source).unwrap();
    let line = Some(line_of(&lock, "source = \"skills/other\""));
    assert_eq!(problems(dir.path()), [(File::Lock, line, missing)]);
}

#[test]
fn dependency_cycles_are_reported_at_the_requirement_that_closes_them() {
    let from = "requires = [] # of other";
    for to in [
        "requires = [\"example/format-note\"] # closes",
        "requires = [\"example/other\"] # closes",
        "requires = [\n\"example/format-note\" # closes\n]",
    ] {
        let cycle = ErrorCode::DependencyCycle;
        expect(File::Lock, cycle, &[(from, to, "# closes")]);
    }

    // Also when no profile selects any of it.
    let config = replaced(CONFIG, "  \"example/format-note\",", "");
    let to = "requires = [\"example/other\"] # closes";
    let lock = replaced(&lock(), from, to);
    let line = Some(line_of(&lock, "# closes"));
    assert_eq!(
        problems(folder(&config, &lock).path()),
        [(File::Lock, line, ErrorCode::DependencyCycle)]
    );
}

#[test]
fn every_used_package_has_exactly_one_pin() {
    let missing = ErrorCode::MissingPin;
    let from = "  \"example/format-note\",";
    let to = "  \"example/format-note\",\n  \"example/absent\",";
    expect(File::Config, missing, &[(from, to, "example/absent")]);
    let from = "requires = []";
    let to = "requires = [\"example/absent\"]";
    expect(File::Lock, missing, &[(from, to, "example/absent")]);

    // The second pin is wrong even when it says the same.
    let mut twice = lock();
    let again = twice.split_off(twice.rfind("\n[[package]]").unwrap());
    let twice = format!("{twice}{again}{}", again.replacen("name =", "name  =", 1));
    let line = Some(line_of(&twice, "name  ="));
    assert_eq!(
        problems(folder(CONFIG, &twice).path()),
        [(File::Lock, line, ErrorCode::DuplicatePin)]
    );
}

#[test]
fn an_unreadable_name_does_not_make_the_pin_look_missing() {
    let from = "name = \"example/other\"";
    let to = "name = \"Example/other\"";
    expect(File::Lock, ErrorCode::InvalidValue, &[(from, to, to)]);
    // Nor does an unreadable path make the skill file look missing.
    let to = "path = \"./SKILL.md\"";
    let from = "path = \"SKILL.md\"";
    expect(File::Lock, ErrorCode::UnsafePath, &[(from, to, to)]);
}

#[test]
fn a_repeated_entry_is_refused() {
    let invalid = ErrorCode::InvalidValue;
    let config = [
        ("[\"work\"]", "[\"work\",\n'work']", "'work'"),
        (
            "  \"example/format-note\",",
            "  \"example/format-note\",\n  'example/format-note',",
            "'example",
        ),
    ];
    expect(File::Config, invalid, &config);
    let from = "[\"example/other\"]";
    let to = "[\"example/other\",\n'example/other']";
    expect(File::Lock, invalid, &[(from, to, "'example")]);
}

#[test]
fn lists_and_tables_have_a_limit() {
    let targets = |count: usize| -> String {
        let target =
            |n| format!("[targets.t{n}]\nplatform = \"macos-arm64\"\ntransport = \"local\"\n");
        (0..count).map(target).collect()
    };
    let list = |count: usize| -> String { (0..count).map(|n| format!("\"a/p{n}\",")).collect() };
    let config = "schema = 1\nowner = \"alice\"\n";
    let found = |config: &str, lock: &str| -> Vec<ErrorCode> {
        let found = problems(folder(config, lock).path());
        found.into_iter().map(|(_, _, code)| code).collect()
    };
    let refused = [ErrorCode::InvalidValue];

    let empty = "schema = 1\n";
    assert_eq!(found(&(config.to_owned() + &targets(100)), empty), []);
    assert_eq!(found(&(config.to_owned() + &targets(101)), empty), refused);

    let tools = |count| -> String {
        let tools = (0..count).map(|n| format!("[tools.t{n}]\n"));
        config.to_owned() + &tools.collect::<String>()
    };
    assert_eq!(found(&tools(100), empty), []);
    assert_eq!(found(&tools(101), empty), refused);

    let products = |count| -> String {
        let product = |n| format!("[targets.t0.products.p{n}]\nskills = \"/p{n}\"\n");
        config.to_owned() + &targets(1) + &(0..count).map(product).collect::<String>()
    };
    assert_eq!(found(&products(20), empty), []);
    assert_eq!(found(&products(21), empty), refused);

    let requiring = |count| {
        replaced(
            &lock(),
            "requires = []",
            &format!("requires = [{}]", list(count)),
        )
    };
    assert_eq!(found(CONFIG, &requiring(20)), [ErrorCode::MissingPin; 20]);
    assert_eq!(found(CONFIG, &requiring(21)), refused);

    let selecting = |count| format!("{config}[profiles.work]\nskills = [{}]\n", list(count));
    assert_eq!(found(&selecting(1000), empty), [ErrorCode::MissingPin; 200]);
    assert_eq!(found(&selecting(1001), empty), refused);

    // Too many pins say nothing about which pins are missing.
    let pins = "[[package]]\n".repeat(1001);
    assert_eq!(found(CONFIG, &(empty.to_owned() + &pins)), refused);
}

#[test]
fn skills_that_would_be_linked_under_one_name_conflict() {
    // Both selected: the line in the profile.
    let renamed = lock().replace("name = \"example/other\"", "name = \"second/format-note\"");
    let independent = replaced(&renamed, "[\"example/other\"]", "[]");
    let both = replaced(
        CONFIG,
        "  \"example/format-note\",",
        "  \"example/format-note\",\n  \"second/format-note\",",
    );
    let line = Some(line_of(&both, "second/format-note"));
    let conflict = ErrorCode::NameConflict;
    assert_eq!(
        problems(folder(&both, &independent).path()),
        [(File::Config, line, conflict)]
    );
    // Pinned but not selected together: allowed.
    assert_eq!(problems(folder(CONFIG, &independent).path()), []);

    // One is only required by the other, but gets a link too.
    let required = replaced(&renamed, "[\"example/other\"]", "[\"second/format-note\"]");
    let line = Some(line_of(CONFIG, "  \"example/format-note\""));
    assert_eq!(
        problems(folder(CONFIG, &required).path()),
        [(File::Config, line, conflict)]
    );

    // Neither is selected: the pin of the second one.
    let third = &lock()[lock().rfind("\n[[package]]").unwrap()..];
    let third = replaced(third, "example/other", "second/other") + "# end";
    let both = "[\"example/other\", \"second/other\"]";
    let required = replaced(&lock(), "[\"example/other\"]", both) + &third;
    let from_end = third.matches('\n').count() as u32 - 1;
    let line = Some(line_of(&required, "# end") - from_end);
    assert_eq!(
        problems(folder(CONFIG, &required).path()),
        [(File::Lock, line, conflict)]
    );
}

#[test]
fn a_product_can_have_profiles_of_its_own() {
    let products = |own: &str, other: &str| {
        let to = format!(
            "[targets.desk.products.codex]\nprofiles = [{own}] # own\n\
             skills = \"/Users/example/.codex/skills\"\n\
             [targets.desk.products.other]\nprofiles = [{other}] # other\n\
             skills = \"/Users/example/.other/skills\"\n\
             [profiles.more]\nskills = [\"second/format-note\"] # more\n\n[profiles.work]"
        );
        let from = "[targets.desk.products.codex]\nskills = \"/Users/example/.codex/skills\"\n\n[profiles.work]";
        replaced(CONFIG, from, &to)
    };
    let renamed = lock().replace("name = \"example/other\"", "name = \"second/format-note\"");
    let lock = replaced(&renamed, "[\"example/other\"]", "[]");

    // Each product gets what the target has, and its own on top of that.
    let nobody = |config: &str| config.replacen("profiles = [\"work\"]", "profiles = []", 1);
    let apart = nobody(&products("\"work\"", "\"more\""));
    let (report, desired) = check(folder(&apart, &lock).path());
    assert_eq!(report.problems, []);
    let desired = desired.unwrap();
    let target = desired.targets.values().next().unwrap();
    assert!(target.skills.is_empty());
    let names = |product: &str| {
        let selected = desired.selected(target, [&product.parse().unwrap()]);
        let names = selected.into_iter().map(|(skill, profiles)| {
            let profiles: Vec<_> = profiles.into_iter().collect();
            format!("{skill} by {}", profiles.join(" "))
        });
        names.collect::<Vec<_>>()
    };
    assert_eq!(names("codex"), ["example/format-note by work"]);
    assert_eq!(names("other"), ["second/format-note by more"]);
    assert_eq!(names("third"), [""; 0]);

    // Two of one name clash only where both go, and that is told once.
    let clash = |config: &str| {
        let line = Some(line_of(config, "# more"));
        let found = problems(folder(config, &lock).path());
        assert_eq!(found, [(File::Config, line, ErrorCode::NameConflict)]);
    };
    clash(&products("", "\"more\""));
    clash(&products("\"more\"", "\"more\""));

    let unknown = products("", "\"none\"");
    let line = Some(line_of(&unknown, "# other"));
    assert_eq!(
        problems(folder(&unknown, &lock).path()),
        [(File::Config, line, ErrorCode::UnknownProfile)]
    );
}

#[test]
fn files_that_some_file_system_would_merge_conflict() {
    let entry = |path: &str| {
        let zeros = "0".repeat(64);
        format!(
            "[[package.files]]\npath = \"{path}\" # extra\nsha256 = \"{zeros}\"\nsize = 1\nexecutable = false\n"
        )
    };
    for path in ["SKILL.md", "skill.MD", "SKILL.md/x"] {
        let lock = lock() + &entry(path);
        let line = Some(line_of(&lock, "# extra"));
        let found = problems(folder(CONFIG, &lock).path());
        let conflict = (File::Lock, line, ErrorCode::NameConflict);
        assert!(found.contains(&conflict), "{path}: {found:?}");
    }
}

#[test]
fn two_products_cannot_share_a_skills_folder() {
    let from = "[profiles.work]";
    for folder in [".codex/skills", ".Codex/SKILLS"] {
        let to = format!(
            "[targets.desk.products.other]\nskills = \"/Users/example/{folder}\" # same\n\n{from}"
        );
        let conflict = ErrorCode::NameConflict;
        expect(File::Config, conflict, &[(from, &to, "# same")]);
    }
}

/// The general instructions of `codex`, in the place of the first profile.
const INSTRUCTIONS: &str = r#"[targets.desk.products.codex.instructions]
file = "/Users/example/.codex/AGENTS.md"
parts = [
  "texts/general.md", # first
  "texts/codex.md", # second
]

[profiles.work]"#;

fn instructed() -> String {
    replaced(CONFIG, "[profiles.work]", INSTRUCTIONS)
}

/// The folder with the parts in it.
fn with_texts(config: &str) -> TempDir {
    let dir = folder(config, &lock());
    let texts = dir.path().join("texts");
    fs::create_dir(&texts).unwrap();
    for (name, text) in [("general.md", "General.\n\n"), ("codex.md", "\nCodex.")] {
        fs::write(texts.join(name), text).unwrap();
    }
    dir
}

#[test]
fn instructions_are_the_parts_in_the_order_of_the_list() {
    let text = |config: &str| {
        let desired = check(with_texts(config).path()).1.expect("no problems");
        let instructions = &desired.targets[&"desk".parse().unwrap()].instructions;
        assert_eq!(instructions.len(), 1);
        let found = &instructions[&"codex".parse().unwrap()];
        assert_eq!(found.file, "/Users/example/.codex/AGENTS.md");
        found.text.clone()
    };
    assert_eq!(text(&instructed()), "General.\n\n\nCodex.\n");
    // Not in the order of the alphabet, which the other is not either.
    let turned = instructed().replace("texts/general.md\", # first", "texts/x\",");
    let turned = turned.replace("texts/codex.md", "texts/general.md");
    let turned = turned.replace("texts/x", "texts/codex.md");
    assert_eq!(text(&turned), "\nCodex.\n\nGeneral.\n");
    // An editor can put a mark at the start, which is not a part of the text.
    let dir = with_texts(&instructed());
    let part = dir.path().join("texts/codex.md");
    let read = || {
        let desired = check(dir.path()).1.expect("no problems");
        let mut all = desired.targets.into_values().flat_map(|t| t.instructions);
        all.next().unwrap().1.text
    };
    fs::write(&part, "\u{feff}Codex.\u{feff}").unwrap();
    assert_eq!(read(), "General.\n\nCodex.\u{feff}\n");
    fs::write(&part, "\u{feff}\u{feff}Codex.").unwrap();
    assert_eq!(read(), "General.\n\n\u{feff}Codex.\n");
    // One text alone is exactly what is in the file, apart from that mark.
    let alone = instructed().replace("\"texts/general.md\", # first", "");
    let config = dir.path().join("fleet.toml");
    fs::write(&config, &alone).unwrap();
    for text in ["Codex.", "\nCodex. \n\n"] {
        fs::write(&part, format!("\u{feff}{text}")).unwrap();
        assert_eq!(read(), text);
    }
    fs::write(&config, instructed()).unwrap();
    fs::write(&part, "\u{feff} \n").unwrap();
    let found = problems(dir.path());
    let line = line_of(&instructed(), "# second");
    let expected = [(File::Config, Some(line), ErrorCode::InvalidValue)];
    assert_eq!(found, expected);
    let none = check(folder(CONFIG, &lock()).path()).1.unwrap();
    assert!(none.targets.values().all(|t| t.instructions.is_empty()));
}

/// Each of these is one problem, on the line that holds the marker.
#[test]
fn instructions_that_cannot_be_placed_are_refused() {
    use ErrorCode::*;
    let second = "\"texts/codex.md\", # second";
    let file = "file = \"/Users/example/.codex/AGENTS.md\"";
    let named = |name: &str| format!("file = \"{name}\"");
    let table = "[targets.desk.products.codex.instructions]";
    let other = |file: &str| {
        format!(
            "[targets.desk.products.other]\nskills = \"/Users/example/other\"\n\
             [targets.desk.products.other.instructions]\nfile = \"{file}\" # same\n\
             parts = [\"texts/general.md\"]\n\n[profiles.work]"
        )
    };
    let cases = [
        (
            second,
            "\"../codex.md\", # second".into(),
            UnsafePath,
            "# second",
        ),
        (
            second,
            "\"/texts/codex.md\", # second".into(),
            UnsafePath,
            "# second",
        ),
        (
            second,
            "\"texts/none.md\", # second".into(),
            MissingFile,
            "# second",
        ),
        (
            second,
            "\"texts\", # second".into(),
            InvalidValue,
            "# second",
        ),
        (
            second,
            "\"texts/link.md\", # second".into(),
            UnsafePath,
            "# second",
        ),
        (
            second,
            "\"away/codex.md\", # second".into(),
            UnsafePath,
            "# second",
        ),
        (
            second,
            "\"texts/latin.md\", # second".into(),
            InvalidSyntax,
            "# second",
        ),
        (
            second,
            "\"texts/empty.md\", # second".into(),
            InvalidValue,
            "# second",
        ),
        (
            second,
            "\"texts/general.md\", # second".into(),
            InvalidValue,
            "# second",
        ),
        (second, "5, # second".into(), InvalidValue, "# second"),
        (
            "parts = [",
            "extra = 1\nparts = [".into(),
            UnknownField,
            "extra",
        ),
        (file, "".into(), MissingField, table),
        (file, named(".codex/AGENTS.md"), UnsafePath, "file ="),
        (
            file,
            named("/Users/example/../AGENTS.md"),
            UnsafePath,
            "file =",
        ),
        (file, named("/AGENTS.md"), InvalidValue, "file ="),
        (
            file,
            named("/Users/example/agents.md"),
            InvalidValue,
            "file =",
        ),
        (
            file,
            named("/Users/example/AGENTS.txt"),
            InvalidValue,
            "file =",
        ),
        (
            file,
            named("/Users/example/config.toml"),
            InvalidValue,
            "file =",
        ),
        (
            "[profiles.work]",
            other("/Users/example/.codex/AGENTS.md"),
            NameConflict,
            "# same",
        ),
        (
            "[profiles.work]",
            other("/Users/example/.CODEX/AGENTS.md"),
            NameConflict,
            "# same",
        ),
    ];
    for (from, to, code, marker) in cases {
        let config = replaced(&instructed(), from, &to);
        let dir = with_texts(&config);
        let texts = dir.path().join("texts");
        fs::write(texts.join("latin.md"), b"caf\xe9 private").unwrap();
        fs::write(texts.join("empty.md"), " \n\t\n").unwrap();
        symlink("codex.md", texts.join("link.md")).unwrap();
        symlink("texts", dir.path().join("away")).unwrap();
        let found = check(dir.path()).0.problems;
        let [problem] = &found[..] else {
            panic!("{from} -> {to}: {found:?}")
        };
        let line = Some(line_of(&config, marker));
        assert_eq!(
            (problem.file, problem.line, problem.code),
            (File::Config, line, code),
            "{from} -> {to}: {problem:?}"
        );
        assert!(!format!("{problem:?}").contains("private"), "{problem:?}");
    }
    // Two programs may have files of the same name in folders of their own.
    let config = replaced(
        &instructed(),
        "[profiles.work]",
        &other("/Users/example/other/AGENTS.md"),
    );
    assert_eq!(problems(with_texts(&config).path()), []);
}

#[test]
fn instructions_have_a_number_of_parts_and_a_size() {
    let listed = |parts: &[String]| {
        let parts = format!("parts = [{}]", parts.join(", "));
        let (start, rest) = INSTRUCTIONS.split_once("parts = [").unwrap();
        let (_, end) = rest.split_once("]").unwrap();
        replaced(CONFIG, "[profiles.work]", &format!("{start}{parts}{end}"))
    };
    let found = |parts: &[String], size: usize| {
        let dir = with_texts(&listed(parts));
        for number in 1..=21 {
            let file = dir.path().join(format!("texts/{number}.md"));
            fs::write(file, "x".repeat(size)).unwrap();
        }
        let found = check(dir.path()).0.problems.into_iter();
        found.map(|p| p.code).collect::<Vec<_>>()
    };
    let named = |count: usize| -> Vec<_> {
        let names = (1..=count).map(|number| format!("\"texts/{number}.md\""));
        names.collect()
    };
    assert_eq!(found(&named(20), 1), []);
    assert_eq!(found(&named(21), 1), [ErrorCode::InvalidValue]);
    assert_eq!(found(&[], 1), [ErrorCode::MissingField]);
    // Two parts, the empty line between them and the end of the last line.
    let half = (MAX_INSTRUCTIONS_BYTES - 4) / 2;
    assert_eq!(found(&named(2), half), []);
    assert_eq!(found(&named(2), half + 1), [ErrorCode::MessageTooLarge]);
    assert_eq!(found(&named(1), 2 * half + 5), [ErrorCode::MessageTooLarge]);
}

/// Otherwise nobody could tell which of the two is meant.
#[test]
fn no_skill_has_the_name_of_the_instructions() {
    let taken = |text: &str| text.replace("example/other", "alice/instructions");
    let config = replaced(
        CONFIG,
        "  \"example/format-note\",\n",
        "  \"example/format-note\",\n  \"alice/instructions\",\n",
    );
    let line = |text: &str| line_of(text, "\"alice/instructions\"");
    let conflict = ErrorCode::NameConflict;
    let lock = taken(&lock());
    let pin = line_of(&lock, "name = \"alice/instructions\"") - 1;
    let found = problems(folder(CONFIG, &lock).path());
    assert_eq!(found, [(File::Lock, Some(pin), conflict)]);
    let found = problems(folder(&config, &lock).path());
    let expected = [
        (File::Config, Some(line(&config)), conflict),
        (File::Lock, Some(pin), conflict),
    ];
    assert_eq!(found, expected);
    // Those of another owner are a skill like any other.
    let theirs = |text: &str| text.replace("alice/instructions", "bob/instructions");
    assert_eq!(
        problems(folder(&theirs(&config), &theirs(&lock)).path()),
        []
    );
}

#[test]
fn values_of_the_wrong_kind_are_refused() {
    let invalid = ErrorCode::InvalidValue;
    expect(
        File::Config,
        invalid,
        &[
            ("macos-arm64", "windows-arm64", "platform"),
            ("\"local\"", "\"http\"", "transport"),
            ("\"alice\"", "\"Alice\"", "owner"),
            ("\"alice\"", "5", "owner"),
            (
                "[profiles.work]",
                "[targets.\"../x\"]\nplatform = \"macos-arm64\"\ntransport = \"local\"\n[profiles.work]",
                "../x",
            ),
            ("[\"work\"]", "\"work\"", "\"work\""),
        ],
    );
    let zero = format!("sha256 = \"{}\"", "0".repeat(63));
    let good = format!("sha256 = \"{}\"", Digest::of(b"skill\n").hex());
    let upper = good.to_uppercase().replace("SHA256", "sha256");
    expect(
        File::Lock,
        invalid,
        &[
            ("\"skill\"", "\"program\"", "program"),
            ("\"MIT\"", "\"\"", "license"),
            ("\"1.0.0\"", "\"1\\n2\"", "version"),
            ("\"1.0.0\"", "\" \"", "version"),
            ("\"1.0.0\"", "\"\u{e9}\"", "version"),
            ("\"MIT\"", &format!("\"{}\"", "x".repeat(129)), "license"),
            ("size = 6", "size = 18446744073709551616", "size"),
            ("size = 6", "size = -1", "size"),
            ("size = 6", "size = 6.0", "size"),
            ("= false", "= \"no\"", "executable"),
            (&good, &zero, "sha256"),
            (&good, &upper, "sha256"),
        ],
    );
    let longest = format!("\"{}\"", "(MIT OR x)".repeat(13)[..128].to_owned());
    let lock = replaced(&lock(), "\"MIT\"", &longest);
    assert_eq!(problems(folder(CONFIG, &lock).path()), []);
}

#[test]
fn unknown_versions_and_profiles_are_reported() {
    let version = ErrorCode::UnsupportedVersion;
    // Nothing else in a file of another version has a known meaning.
    let changes = [("schema = 1", "# newer\nschema = 2\nextra = 1", "schema")];
    expect(File::Config, version, &changes);
    expect(File::Lock, version, &changes);
    let changes = [("[\"work\"]", "[\"work\",\n\"play\"]", "play")];
    expect(File::Config, ErrorCode::UnknownProfile, &changes);
}

#[test]
fn missing_fields_are_reported_at_their_table() {
    let missing = ErrorCode::MissingField;
    expect(
        File::Lock,
        missing,
        &[("license = \"MIT\"\n", "", "[[package]]")],
    );
    expect(File::Lock, missing, &[("schema = 1\n", "\n", "\n")]);
    let changes = [("platform = \"macos-arm64\"\n", "", "[targets.desk]")];
    expect(File::Config, missing, &changes);
}

#[test]
fn a_skill_needs_its_skill_file() {
    let changes = [("path = \"SKILL.md\"", "path = \"README.md\"", "[[package]]")];
    let (config, lock) = (CONFIG, replaced(&lock(), changes[0].0, changes[0].1));
    let dir = folder(config, &lock);
    fs::write(dir.path().join("skills/format-note/README.md"), "").unwrap();
    let line = Some(line_of(&lock, "[[package]]"));
    assert_eq!(
        problems(dir.path()),
        [(File::Lock, line, ErrorCode::MissingFile)]
    );
}

#[test]
fn the_size_limit_counts_all_files_of_one_package() {
    // A second file of 10 bytes in the last package.
    let with_size = |size: u64| {
        let lock = replaced(&lock(), "size = 6 # of other", &format!("size = {size}"));
        let zeros = "0".repeat(64);
        format!(
            "{lock}\n[[package.files]]\npath = \"b\"\nsha256 = \"{zeros}\"\nsize = 10\nexecutable = true\n"
        )
    };
    for (size, fits) in [
        (MAX_PACKAGE_BYTES - 10, true),
        (MAX_PACKAGE_BYTES - 9, false),
        (u64::MAX, false),
    ] {
        let lock = with_size(size);
        let dir = folder(CONFIG, &lock);
        fs::write(dir.path().join("skills/other/b"), "").unwrap();
        let line = lock[..lock.rfind("[[package]]").unwrap()]
            .matches('\n')
            .count() as u32
            + 1;
        let expected: Found = match fits {
            true => vec![],
            false => vec![(File::Lock, Some(line), ErrorCode::PackageTooLarge)],
        };
        assert_eq!(problems(dir.path()), expected, "{size}");
    }
}

#[test]
fn toml_errors_are_reported_with_their_line() {
    let key = ErrorCode::DuplicateKey;
    let twice = "owner = \"alice\"\n\"owner\" = \"bob\"";
    expect(
        File::Config,
        key,
        &[
            ("owner = \"alice\"", twice, "\"owner\""),
            (
                "[profiles.work]",
                "[targets.desk] # again\n[profiles.work]",
                "# again",
            ),
        ],
    );
    let changes = [("kind = \"skill\"", "kind = \"skill", "kind")];
    let lock = replaced(&lock(), changes[0].0, changes[0].1);
    let found = problems(folder(CONFIG, &lock).path());
    let line = Some(line_of(&lock, "kind"));
    assert_eq!(found[0], (File::Lock, line, ErrorCode::InvalidSyntax));
}

#[test]
fn all_problems_in_both_files_are_reported_in_order() {
    let config = CONFIG
        .replace("\"alice\"", "\"Alice\"")
        .replace("transport", "transprot")
        .replace("example/format-note", "example/absent");
    let lock = lock()
        .replace("skills/other", "../other")
        .replace("license", "licence");
    use ErrorCode::*;
    use File::*;
    let codes: Vec<_> = problems(folder(&config, &lock).path())
        .into_iter()
        .map(|(file, _, code)| (file, code))
        .collect();
    assert_eq!(
        codes,
        [
            (Config, InvalidValue),
            (Config, MissingField),
            (Config, UnknownField),
            (Config, MissingPin),
            (Lock, MissingField),
            (Lock, UnknownField),
            (Lock, MissingField),
            (Lock, UnknownField),
            (Lock, UnsafePath),
        ]
    );
}

#[test]
fn files_that_cannot_be_read_as_text_are_reported() {
    let dir = folder(CONFIG, &lock());
    let path = dir.path().join("fleet.lock");
    let mut large = lock() + "#";
    large += &" ".repeat(MAX_FILE_BYTES - large.len());
    fs::write(&path, &large).unwrap();
    assert_eq!(problems(dir.path()), []);
    fs::write(&path, large + " ").unwrap();
    let whole_file = |code| [(File::Lock, None, code)];
    assert_eq!(problems(dir.path()), whole_file(ErrorCode::MessageTooLarge));
    fs::write(&path, b"schema = 1\n# \xff\n").unwrap();
    let not_text = [(File::Lock, Some(2), ErrorCode::InvalidSyntax)];
    assert_eq!(problems(dir.path()), not_text);
    fs::remove_file(&path).unwrap();
    assert_eq!(problems(dir.path()), whole_file(ErrorCode::MissingFile));
    // Every nested table needs one of these characters, also when it is in a list.
    let marks = |count: usize| format!("schema = 1\n#{}", ".[{.".repeat(count / 4));
    fs::write(&path, marks(20_000)).unwrap();
    let found = problems(dir.path());
    assert!(!found.contains(&whole_file(ErrorCode::MessageTooLarge)[0]));
    fs::write(&path, marks(20_004)).unwrap();
    assert_eq!(problems(dir.path()), whole_file(ErrorCode::MessageTooLarge));
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(problems(dir.path()), whole_file(ErrorCode::InvalidValue));
    fs::remove_dir(&path).unwrap();
    symlink("fleet.lock", &path).unwrap();
    assert_eq!(problems(dir.path()), whole_file(ErrorCode::Unreadable));
}

#[test]
fn a_linked_configuration_uses_the_lock_next_to_the_link() {
    let elsewhere = folder(CONFIG, "schema = 2\n");
    let dir = folder("", &lock());
    let path = dir.path().join("fleet.toml");
    fs::remove_file(&path).unwrap();
    symlink(elsewhere.path().join("fleet.toml"), &path).unwrap();
    assert_eq!(problems(dir.path()), []);
}

#[test]
fn an_unreadable_source_does_not_hide_other_problems() {
    let long = "a".repeat(255);
    let lock = replaced(&lock(), "skills/other", "locked/other").replacen(
        "skills/format-note",
        &format!("{}/b", &long[..253]),
        1,
    );
    let config = replaced(CONFIG, "\"alice\"", "\"Alice\"");
    let dir = folder(&config, &lock);
    let locked = dir.path().join("locked");
    fs::create_dir_all(locked.join("other")).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let found = problems(dir.path());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    let line = |marker| Some(line_of(&lock, marker));
    assert_eq!(
        found,
        [
            (File::Config, Some(2), ErrorCode::InvalidValue),
            (File::Lock, line("source = \"aaa"), ErrorCode::MissingFile),
            (File::Lock, line("source = \"locked"), ErrorCode::Unreadable),
        ]
    );
}

#[test]
fn a_name_that_differs_only_in_case_from_the_disk_is_missing() {
    let missing = ErrorCode::MissingFile;
    let to = "source = \"skills/Other\"";
    expect(
        File::Lock,
        missing,
        &[("source = \"skills/other\"", to, to)],
    );

    let dir = folder(CONFIG, &lock());
    let source = dir.path().join("skills/other");
    fs::rename(source.join("SKILL.md"), source.join("Skill.md")).unwrap();
    let line = Some(line_of(&lock(), "# of other\nsha256"));
    assert_eq!(problems(dir.path()), [(File::Lock, line, missing)]);
}

#[test]
fn a_source_has_to_be_a_folder() {
    let to = "source = \"skills/other/SKILL.md\"";
    let from = "source = \"skills/other\"";
    expect(File::Lock, ErrorCode::InvalidValue, &[(from, to, to)]);
}

#[test]
fn a_pinned_file_may_be_in_a_folder_but_not_below_a_file() {
    let extra = format!(
        "[[package.files]]\npath = \"docs/a.md\"\nsha256 = \"{}\"\nsize = 0\nexecutable = false\n",
        Digest::of(b"").hex()
    );
    let lock = lock() + &extra;
    let dir = folder(CONFIG, &lock);
    let docs = dir.path().join("skills/other/docs");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join("a.md"), "").unwrap();
    assert_eq!(problems(dir.path()), []);

    fs::remove_dir_all(&docs).unwrap();
    fs::write(&docs, "").unwrap();
    let line = Some(line_of(&lock, "path = \"docs/a.md\""));
    assert_eq!(
        problems(dir.path()),
        [(File::Lock, line, ErrorCode::InvalidValue)]
    );
}

fn make_pipe(path: &Path) {
    let made = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(made.success());
}

/// Opening a pipe waits until something writes to it, so this has a time limit.
#[test]
fn a_pipe_is_refused_without_waiting_for_a_writer() {
    for name in ["fleet.toml", "skills/other/SKILL.md"] {
        let dir = folder(CONFIG, &lock());
        let pipe = dir.path().join(name);
        fs::remove_file(&pipe).unwrap();
        make_pipe(&pipe);
        let mut child = Command::new(env!("CARGO_BIN_EXE_fleet"))
            .args(["config", "check", "--config"])
            .arg(dir.path().join("fleet.toml"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > end {
                child.kill().unwrap();
                panic!("the check waits for {name}");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(3));
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("is not a regular file"), "{text}");
    }
}

/// Runs the real program in `folder` with nothing but the given variables.
fn fleet(folder: &Path, variables: &[(&str, &Path)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fleet"))
        .args(["config", "check"])
        .args(args)
        .env_clear()
        .envs(variables.iter().copied())
        .current_dir(folder)
        .output()
        .unwrap()
}

#[test]
fn the_option_wins_over_the_variable_and_the_variable_over_the_default() {
    let root = TempDir::new().unwrap();
    let place = |name: &str| {
        let dir = root.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("fleet.toml"), "schema = 1\nowner = \"alice\"\n").unwrap();
        fs::write(dir.join("fleet.lock"), "schema = 1\n").unwrap();
        dir.join("fleet.toml")
    };
    let (option, variable) = (place("option"), place("variable"));
    let default = place("home/.config/fleet");
    let here = place("here");
    let here = here.parent().unwrap();
    let home = root.path().join("home");

    let both = [("HOME", home.as_path()), ("FLEET_CONFIG", &variable)];
    let option_path = option.to_str().unwrap();
    for (variables, args, path, chosen_by, reason) in [
        (
            &both[..],
            &["--config", option_path][..],
            &option,
            ChosenBy::Option,
            "--config",
        ),
        (&both, &[], &variable, ChosenBy::Environment, "FLEET_CONFIG"),
        (
            &both[..1],
            &[],
            &default,
            ChosenBy::Default,
            "the default location",
        ),
    ] {
        let out = fleet(here, variables, &[args, &["--json"]].concat());
        assert_eq!(out.status.code(), Some(0));
        let report = decode::<Report>(&out.stdout).unwrap();
        assert_eq!(Path::new(&report.config), path);
        assert_eq!(Path::new(&report.lock), path.with_file_name("fleet.lock"));
        assert_eq!(report.chosen_by, chosen_by);

        let out = fleet(here, variables, args);
        let text = String::from_utf8(out.stdout).unwrap();
        let first = format!("Configuration: {} (from {reason})\n", path.display());
        assert!(text.starts_with(&first), "{text}");
    }

    // Without a default file, the one in the current folder is still not used.
    fs::remove_file(&default).unwrap();
    let out = fleet(here, &both[..1], &["--json"]);
    assert_eq!(out.status.code(), Some(3));
    let report = decode::<Report>(&out.stdout).unwrap();
    assert_eq!(Path::new(&report.config), default);
    assert_eq!(report.problems[0].code, ErrorCode::MissingFile);

    // Nor through a variable whose meaning depends on the current folder.
    for variables in [
        &[
            ("HOME", home.as_path()),
            ("FLEET_CONFIG", Path::new("fleet.toml")),
        ][..],
        &[("HOME", home.as_path()), ("FLEET_CONFIG", Path::new(""))],
        &[("HOME", Path::new("."))],
        &[],
    ] {
        let out = fleet(here, variables, &["--json"]);
        assert_eq!(out.status.code(), Some(2), "{variables:?}");
        assert_eq!(
            decode::<Failure>(&out.stdout).unwrap().error.code,
            ErrorCode::Usage
        );
    }

    // Naming it on the command line is a clear choice.
    let out = fleet(here, &both, &["--config", "fleet.toml"]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn problems_are_shown_with_file_line_and_code_and_exit_3() {
    let config = replaced(CONFIG, "owner =", "\nextra = 1\nowner =");
    let dir = folder(&config, &lock());
    let path = dir.path().join("fleet.toml");
    let args = ["--config", path.to_str().unwrap()];
    let out = fleet(Path::new("/"), &[], &args);
    assert_eq!(out.status.code(), Some(3));
    assert!(out.stderr.is_empty());
    let text = String::from_utf8(out.stdout).unwrap();
    let shown = format!("\n{}:3: unknown-field: ", path.display());
    assert!(text.contains(&shown), "{text}");

    let lock_path = dir.path().join("fleet.lock");
    fs::write(&lock_path, "schema = 1\nextra = 1\n").unwrap();
    let text = String::from_utf8(fleet(Path::new("/"), &[], &args).stdout).unwrap();
    let shown = format!("\n{}:2: unknown-field: ", lock_path.display());
    assert!(text.contains(&shown), "{text}");

    fs::remove_file(&lock_path).unwrap();
    let text = String::from_utf8(fleet(Path::new("/"), &[], &args).stdout).unwrap();
    let shown = format!("\n{}: missing-file: ", lock_path.display());
    assert!(text.contains(&shown), "{text}");
}

#[test]
fn a_path_cannot_steer_the_terminal_or_add_a_line() {
    let root = TempDir::new().unwrap();
    let path = root
        .path()
        .join("a\u{1b}[2J\nNo problems found\u{202e}/b\u{1b}");
    let args = ["--config", path.to_str().unwrap()];
    let text = String::from_utf8(fleet(Path::new("/"), &[], &args).stdout).unwrap();
    assert!(!text.contains(['\u{1b}', '\u{202e}']), "{text:?}");
    assert!(!text.contains("\nNo problems"), "{text}");
}

#[test]
fn a_path_that_is_not_text_is_a_usage_error() {
    let path = OsStr::from_bytes(b"/a\xff/fleet.toml").to_owned();
    for (option, variable) in [(Some(path.clone()), None), (None, Some(path))] {
        let error = Location::choose(option, variable, None).unwrap_err();
        assert_eq!(error.code, ErrorCode::Usage);
    }
}

#[test]
fn messages_say_what_is_wrong() {
    let message = |config: &str, lock: &str| {
        let report = check(folder(config, lock).path()).0;
        report.problems[0].message.clone()
    };
    let twice = replaced(CONFIG, "owner", "schema = 1\nowner");
    assert_eq!(message(&twice, &lock()), "duplicate key \"schema\"");
    let negative = replaced(&lock(), "size = 6", "size = -1");
    let shown = message(CONFIG, &negative);
    assert!(
        shown.starts_with("size: \"-1\" is not from 0 to "),
        "{shown}"
    );
    let args = ["--config", "/a", "--config", "/b"];
    let out = fleet(Path::new("/"), &[], &args);
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(
        text.starts_with("fleet: --config was given twice"),
        "{text}"
    );
}

#[test]
fn a_report_with_very_many_problems_still_fits_in_one_message() {
    let fields: String = (0..5_000)
        .map(|n| format!("\"\\u001b{n}{}\" = 1\n", "x".repeat(20)))
        .collect();
    let dir = folder(&(fields + CONFIG), &lock());
    let path = dir.path().join("fleet.toml");
    let args = ["--config", path.to_str().unwrap()];
    let out = fleet(Path::new("/"), &[], &args);
    assert!(
        !out.stdout.contains(&0x1b),
        "control characters are escaped"
    );
    let out = fleet(Path::new("/"), &[], &[&args[..], &["--json"]].concat());
    assert_eq!(out.status.code(), Some(3));
    let report = decode::<Report>(&out.stdout).unwrap();
    assert_eq!(report.problem_count, 5_000);
    assert_eq!(report.problems.len(), 200);
}

#[test]
fn the_check_writes_nothing() {
    let dir = folder(CONFIG, &lock());
    let home = TempDir::new().unwrap();
    let state = |root: &Path| {
        let mut open = vec![root.to_owned()];
        let mut seen = Vec::new();
        while let Some(path) = open.pop() {
            let found = fs::symlink_metadata(&path).unwrap();
            if found.is_dir() {
                open.extend(fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            }
            let changed = (
                found.ctime(),
                found.ctime_nsec(),
                found.permissions().mode(),
            );
            seen.push((path, changed));
        }
        seen.sort();
        seen
    };
    let before = (state(dir.path()), state(home.path()));
    let path = dir.path().join("fleet.toml");
    let args = ["--config", path.to_str().unwrap()];
    assert!(
        fleet(home.path(), &[("HOME", home.path())], &args)
            .status
            .success()
    );
    assert_eq!((state(dir.path()), state(home.path())), before);
}

#[test]
fn only_config_check_with_known_options_is_accepted() {
    for args in [
        &["config"][..],
        &["config", "nonsense"],
        &["config", "check", "check"],
        &["config", "check", "--config"],
        &["config", "check", "--config", ""],
        &["config", "check", "--config", "/a", "--config", "/b"],
        &["config", "check", "--extra"],
        &["config", "check", "pin"],
        &["config", "pin", "check"],
        &["config", "pin", "example/other"],
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_fleet"))
            .args(args)
            .env_clear()
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn the_example_passes_and_its_lock_matches_the_files() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/local");
    let desired = check(&example).1.expect("the example has no problems");
    let mut pinned = Vec::new();
    for package in desired.packages.values() {
        for file in &package.files {
            let path = example
                .join(package.source.as_str())
                .join(file.path.as_str());
            let content = fs::read(&path).unwrap();
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(file.sha256, Digest::of(&content), "{path:?}");
            assert_eq!(file.size, content.len() as u64, "{path:?}");
            assert_eq!(file.executable, mode & 0o100 != 0, "{path:?}");
            pinned.push(path);
        }
    }
    assert_eq!(pinned.len(), 1);
    let skill = example.join("skills/format-note");
    assert_eq!(
        fs::read_dir(skill).unwrap().count(),
        1,
        "every file is pinned"
    );
}

/// Runs `fleet config pin` and gives its exit code and its document.
fn pin(dir: &Path) -> (Option<i32>, Vec<u8>) {
    let out = Command::new(env!("CARGO_BIN_EXE_fleet"))
        .args(["config", "pin", "--json", "--config"])
        .arg(dir.join("fleet.toml"))
        .env_clear()
        .output()
        .unwrap();
    assert!(out.stderr.is_empty(), "{out:?}");
    (out.status.code(), out.stdout)
}

/// What a successful run did.
fn pinned(dir: &Path) -> Vec<(String, Change)> {
    let (exit, out) = pin(dir);
    assert_eq!(exit, Some(0), "{}", String::from_utf8_lossy(&out));
    let packages = decode::<PinReport>(&out).unwrap().packages.into_iter();
    packages.map(|p| (p.name.to_string(), p.change)).collect()
}

fn changed(name: &str) -> (String, Change) {
    (name.to_owned(), Change::Changed)
}

fn read_lock(dir: &Path) -> String {
    fs::read_to_string(dir.join("fleet.lock")).unwrap()
}

fn block(path: &str, content: &[u8], executable: bool) -> String {
    let (digest, size) = (Digest::of(content), content.len());
    format!(
        "\n[[package.files]]\npath = \"{path}\"\nsha256 = \"{}\"\nsize = {size}\nexecutable = {executable}\n",
        digest.hex()
    )
}

#[test]
fn pinning_changes_only_what_differs_and_keeps_every_comment() {
    let start = format!("# mine\n{}\n# the end", lock());
    let dir = folder(CONFIG, &start);
    let skill = dir.path().join("skills/format-note");
    fs::write(skill.join("SKILL.md"), "edited skill\n").unwrap();
    assert_eq!(pinned(dir.path()), [changed("example/format-note")]);
    let old = Digest::of(b"skill\n");
    let edited = replaced(&start, old.hex(), Digest::of(b"edited skill\n").hex());
    let edited = replaced(&edited, "size = 6 #", "size = 13 #");
    assert_eq!(read_lock(dir.path()), edited);

    // New files come after those that were there, also in the middle.
    fs::create_dir(skill.join("bin")).unwrap();
    fs::write(skill.join("bin/run"), "run").unwrap();
    fs::write(skill.join("a.txt"), "").unwrap();
    fs::write(skill.join(".DS_Store"), "x").unwrap();
    assert_eq!(pinned(dir.path()), [changed("example/format-note")]);
    let next = "\n[[package]]\nname = \"example/other\"";
    let added = |executable| {
        let new = block("a.txt", b"", false) + &block("bin/run", b"run", executable);
        replaced(&edited, next, &(new + next))
    };
    assert_eq!(read_lock(dir.path()), added(false));

    let mode = |mode| fs::set_permissions(skill.join("bin/run"), PermissionsExt::from_mode(mode));
    mode(0o755).unwrap();
    assert_eq!(pinned(dir.path()), [changed("example/format-note")]);
    assert_eq!(read_lock(dir.path()), added(true));

    fs::remove_dir_all(skill.join("bin")).unwrap();
    fs::remove_file(skill.join("a.txt")).unwrap();
    assert_eq!(pinned(dir.path()), [changed("example/format-note")]);
    assert_eq!(read_lock(dir.path()), edited);

    // Nothing to do: the file itself is not even replaced.
    let state = || {
        let found = fs::metadata(dir.path().join("fleet.lock")).unwrap();
        (found.ino(), found.mtime(), found.mtime_nsec())
    };
    let before = state();
    assert_eq!(pinned(dir.path()), []);
    assert_eq!(state(), before);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn a_pin_may_start_without_files_and_keeps_its_line_endings() {
    let files = block("SKILL.md", b"skill\n", false);
    let head = "schema = 1\n\n[[package]]\nname = \"example/format-note\"\nkind = \"skill\"\n\
                version = \"1\"\nlicense = \"MIT\"\nsource = \"skills/format-note\"";
    for (start, expected) in [
        (head.to_owned(), format!("{head}\n{files}")),
        (format!("{head}\nfiles = []\n"), format!("{head}\n{files}")),
        (
            format!("{head}\nfiles = [] # none\n# end\n"),
            format!("{head}\n # none\n{files}# end\n"),
        ),
        (
            format!("{head}\n{}", block("gone.md", b"", false)),
            format!("{head}\n{files}"),
        ),
    ] {
        for end in ["\n", "\r\n"] {
            let dir = folder(CONFIG, &start.replace('\n', end));
            assert_eq!(pinned(dir.path()), [changed("example/format-note")]);
            assert_eq!(read_lock(dir.path()), expected.replace('\n', end));
            assert_eq!(problems(dir.path()), []);
        }
    }
}

#[test]
fn a_skill_in_a_profile_gets_a_pin_if_its_folder_is_there() {
    let expected = |name: &str| {
        format!(
            "\n[[package]]\nname = \"example/{name}\"\nkind = \"skill\"\nversion = \"1\"\n\
             license = \"unknown\"\nsource = \"skills/{name}\"\n{}",
            block("SKILL.md", b"skill\n", false)
        )
    };
    let added = |name: &str| (format!("example/{name}"), Change::Added);
    let dir = folder(CONFIG, "");
    fs::remove_file(dir.path().join("fleet.lock")).unwrap();
    assert_eq!(pinned(dir.path()), [added("format-note")]);
    let first = format!("schema = 1\n{}", expected("format-note"));
    assert_eq!(read_lock(dir.path()), first);

    let both = replaced(CONFIG, "skills = [\n", "skills = [\n  \"example/other\",\n");
    fs::write(dir.path().join("fleet.toml"), &both).unwrap();
    assert_eq!(pinned(dir.path()), [added("other")]);
    assert_eq!(read_lock(dir.path()), first.clone() + &expected("other"));
    assert_eq!(pinned(dir.path()), []);

    // One that has no folder does not stop the others, but is not forgotten.
    let more = replaced(&both, "skills = [\n", "skills = [\n  \"example/gone\",\n");
    let dir = folder(&more, "schema = 1\npackage = []\n");
    let (exit, out) = pin(dir.path());
    let report = decode::<PinReport>(&out).unwrap();
    assert_eq!((exit, report.packages.len()), (Some(3), 2));
    assert_eq!(report.check.problems[0].code, ErrorCode::MissingPin);
    assert_eq!(report.check.problem_count, 1);
    let (exit, out) = pin(dir.path());
    assert_eq!(
        (exit, decode::<Report>(&out).unwrap()),
        (Some(3), report.check)
    );

    // Without anything to pin, no lock file appears.
    fs::remove_file(dir.path().join("fleet.lock")).unwrap();
    fs::remove_dir_all(dir.path().join("skills")).unwrap();
    assert_eq!(pin(dir.path()).0, Some(3));
    assert!(!dir.path().join("fleet.lock").exists());
}

/// Each change is refused with one problem that names the line and the path, and
/// the lock file stays as it was, although another package could be pinned.
#[test]
fn a_lock_that_would_have_a_problem_is_not_written() {
    use ErrorCode::*;
    type Break = fn(&Path);
    let cases: &[(Break, ErrorCode, &str)] = &[
        (
            |s| symlink("SKILL.md", s.join("a")).unwrap(),
            UnsafePath,
            "skills/other/a is a symbolic",
        ),
        (
            |s| fs::create_dir(s.join(".git")).unwrap(),
            InvalidValue,
            "skills/other/.git belongs",
        ),
        (
            |s| fs::write(s.join("a b"), "").unwrap(),
            UnsafePath,
            "skills/other/a b cannot",
        ),
        (
            |s| make_pipe(&s.join("a")),
            InvalidValue,
            "skills/other/a is not a regular",
        ),
        (
            |s| fs::remove_file(s.join("SKILL.md")).unwrap(),
            MissingFile,
            "skills/other has no",
        ),
        (
            |s| fs::remove_dir_all(s).unwrap(),
            MissingFile,
            "skills/other does not exist",
        ),
        (
            |s| {
                let file = fs::File::create(s.join("a")).unwrap();
                file.set_len(MAX_PACKAGE_BYTES - 5).unwrap();
            },
            PackageTooLarge,
            "skills/other/a does not fit",
        ),
        (
            |s| (0..1000).for_each(|n| fs::write(s.join(n.to_string()), "").unwrap()),
            InvalidValue,
            "is one file too many",
        ),
    ];
    let refused = |dir: &Path, code, line, message: &str| {
        let before = read_lock(dir);
        let (exit, out) = pin(dir);
        let report = decode::<Report>(&out).unwrap();
        let found = &report.problems[0];
        assert_eq!((exit, report.problem_count), (Some(3), 1), "{report:?}");
        assert_eq!((found.code, found.line), (code, Some(line)), "{found:?}");
        assert!(found.message.contains(message), "{found:?}");
        assert_eq!(read_lock(dir), before);
    };
    let edited = |config: &str, lock: &str| {
        let dir = folder(config, lock);
        fs::write(dir.path().join("skills/format-note/new"), "").unwrap();
        dir
    };
    for (change, code, message) in cases {
        let dir = edited(CONFIG, &lock());
        change(&dir.path().join("skills/other"));
        let line = line_of(&lock(), "source = \"skills/other\"");
        refused(dir.path(), *code, line, message);
    }

    // The line is the one in the file, not in the text that was not written.
    let extra = lock().replace("[] # of other", "[]\nextra = 1");
    let line = line_of(&extra, "extra");
    refused(edited(CONFIG, &extra).path(), UnknownField, line, "extra");
    let twice = lock().replace("\"example/other\"\nkind", "\"example/format-note\"\nkind");
    let line = line_of(&twice, "source = \"skills/other\"") - 4;
    refused(edited(CONFIG, &twice).path(), DuplicatePin, line, "line 4");
    let lists = lock();
    let (head, _) = lists.split_once("\n[[package.files]]").unwrap();
    let list = format!(
        "{}\nfiles = [{{ path = \"SKILL.md\" }}]\n",
        head.replace("\"example/other\"", "")
    );
    let line = line_of(&list, "source");
    refused(
        edited(CONFIG, &list).path(),
        InvalidValue,
        line,
        "[[package.files]]",
    );

    // A new pin has no line yet, so the profile is shown. Nor can it be checked
    // without a configuration.
    let new = replaced(CONFIG, "skills = [\n", "skills = [\n  \"example/new\",\n");
    let dir = edited(&new, &lock());
    symlink("other", dir.path().join("skills/new")).unwrap();
    let line = line_of(&new, "\"example/new\"");
    refused(
        dir.path(),
        UnsafePath,
        line,
        "skills/new is a symbolic link",
    );
    let dir = edited("schema = 1\nowner", &lock());
    refused(dir.path(), InvalidSyntax, 2, "");
}

#[test]
fn pinning_writes_the_file_that_a_link_leads_to_and_keeps_its_mode() {
    let dir = folder(CONFIG, &lock());
    let (link, real) = (dir.path().join("fleet.lock"), dir.path().join("real/pins"));
    fs::create_dir(dir.path().join("real")).unwrap();
    fs::rename(&link, &real).unwrap();
    fs::set_permissions(&real, PermissionsExt::from_mode(0o440)).unwrap();
    symlink("real/pins", &link).unwrap();
    fs::write(dir.path().join("skills/other/SKILL.md"), "new").unwrap();
    assert_eq!(pinned(dir.path()), [changed("example/other")]);
    assert_eq!(fs::read_link(&link).unwrap(), Path::new("real/pins"));
    assert_eq!(fs::metadata(&real).unwrap().mode() & 0o7777, 0o440);
    assert_eq!(fs::read_dir(dir.path().join("real")).unwrap().count(), 1);
    assert_eq!(pinned(dir.path()), []);

    // Nothing is made in the place of a file that is only away.
    fs::remove_file(&real).unwrap();
    assert_eq!(pin(dir.path()).0, Some(3));
    assert!(!real.exists() && link.is_symlink());
}

#[test]
fn one_folder_gets_one_pin() {
    let refused = |config: &str, lock: &str, count, message: &str| {
        let dir = folder(config, lock);
        let (exit, out) = pin(dir.path());
        let report = match decode::<PinReport>(&out) {
            Ok(done) => done.check,
            Err(_) => decode::<Report>(&out).unwrap(),
        };
        assert_eq!((exit, report.problem_count), (Some(3), 1), "{report:?}");
        assert_eq!(report.problems[0].code, ErrorCode::MissingPin);
        assert_eq!(report.problems[0].message, message);
        assert_eq!(read_lock(dir.path()).matches("[[package]]").count(), count);
    };
    let typo = replaced(CONFIG, "example/format-note", "exmaple/format-note");
    let message = "exmaple/format-note is not pinned in the lock file; \
                   its folder is pinned as example/format-note";
    refused(&typo, &lock(), 2, message);
    let both = replaced(
        CONFIG,
        "skills = [\n",
        "skills = [\n  \"exmaple/format-note\",\n",
    );
    refused(&both, "schema = 1\n", 1, message);
}

#[test]
fn a_comment_in_an_empty_list_is_not_lost() {
    let (head, _) = lock()
        .split_once("\n[[package.files]]")
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .unwrap();
    let head = replaced(&head, "\"example/other\"", "");
    for start in [
        format!("{head}files = [\n  # note\n]\n"),
        "schema = 1\npackage = [\n  # note\n]\n".to_owned(),
    ] {
        let dir = folder(CONFIG, &start);
        let (exit, out) = pin(dir.path());
        assert_eq!(read_lock(dir.path()), start);
        let report = decode::<Report>(&out).unwrap();
        assert_eq!((exit, report.problem_count), (Some(3), 1), "{report:?}");
        assert!(report.problems[0].message.contains("write [[package]]"));
    }
}

#[test]
fn a_listed_folder_that_is_no_skill_says_why() {
    for name in ["README.md", "skill.md"] {
        let dir = folder(CONFIG, "schema = 1\n");
        let skill = dir.path().join("skills/format-note");
        fs::remove_file(skill.join("SKILL.md")).unwrap();
        fs::write(skill.join(name), "").unwrap();
        let report = decode::<Report>(&pin(dir.path()).1).unwrap();
        let found = &report.problems[0];
        assert_eq!(
            (report.problem_count, found.code),
            (1, ErrorCode::MissingFile)
        );
        assert_eq!(found.message, "skills/format-note has no SKILL.md");
        assert_eq!(found.line, Some(line_of(CONFIG, "\"example/format-note\"")));
    }
}

/// Writes `text` to the lock file while `fleet config pin` waits at a step of
/// its own write. Gives the exit code and document of that run.
#[cfg(feature = "crash-test")]
mod crash_test {
    use fleet::failure::Began;

    use super::*;

    fn pin_while_writing(dir: &Path, step: u32, text: &str) -> (Option<i32>, Vec<u8>) {
        use std::io::{BufRead, BufReader, Write};
        let mut child = Command::new(env!("CARGO_BIN_EXE_fleet"))
            .args(["config", "pin", "--json", "--config"])
            .arg(dir.join("fleet.toml"))
            .env_clear()
            .env("FLEET_PAUSE_AT", step.to_string())
            .env("FLEET_NO_FLUSH", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut errors = BufReader::new(child.stderr.take().unwrap());
        errors.read_line(&mut line).unwrap();
        assert!(line.starts_with("paused at"), "{line}");
        fs::write(dir.join("fleet.lock"), text).unwrap();
        child.stdin.take().unwrap().write_all(b"\n").unwrap();
        let out = child.wait_with_output().unwrap();
        // Both files and the skills, and nothing temporary.
        assert_eq!(fs::read_dir(dir).unwrap().count(), 3);
        (out.status.code(), out.stdout)
    }

    /// The first four steps are before the new file is put in place.
    #[test]
    fn a_change_by_somebody_else_during_the_write_is_kept() {
        for step in 1..=4 {
            let dir = folder(CONFIG, &lock());
            fs::write(dir.path().join("skills/other/SKILL.md"), "new").unwrap();
            let edited = lock() + "# mine\n";
            let (exit, out) = pin_while_writing(dir.path(), step, &edited);
            assert_eq!(read_lock(dir.path()), edited, "step {step}");
            assert_eq!(exit, Some(5));
            assert_eq!(decode::<Failure>(&out).unwrap().error.code, ErrorCode::Busy);
        }
    }

    #[test]
    fn two_runs_at_the_same_time_agree() {
        for start in [None, Some("schema = 1\n")] {
            let prepared = || {
                let dir = folder(CONFIG, start.unwrap_or_default());
                if start.is_none() {
                    fs::remove_file(dir.path().join("fleet.lock")).unwrap();
                }
                dir
            };
            let other = prepared();
            pinned(other.path());
            let new = read_lock(other.path());
            for step in 1..=4 {
                let dir = prepared();
                let (exit, _) = pin_while_writing(dir.path(), step, &new);
                assert_eq!((exit, read_lock(dir.path())), (Some(0), new.clone()));

                let dir = prepared();
                let (exit, out) = pin_while_writing(dir.path(), step, "schema = 1 # mine\n");
                assert_eq!(exit, Some(5));
                assert_eq!(decode::<Failure>(&out).unwrap().error.code, ErrorCode::Busy);
                assert_eq!(read_lock(dir.path()), "schema = 1 # mine\n");
            }
        }
    }

    #[test]
    fn an_interrupted_pin_leaves_the_old_or_the_new_lock() {
        let dir = folder(CONFIG, &lock());
        fs::write(dir.path().join("skills/other/SKILL.md"), "new").unwrap();
        let path = dir.path().join("fleet.lock");
        let mut results = Vec::new();
        for step in 1.. {
            fs::write(&path, lock()).unwrap();
            let config = dir.path().join("fleet.toml");
            let out = Command::new(env!("CARGO_BIN_EXE_fleet"))
                .args(["config", "pin", "--config", config.to_str().unwrap()])
                .env("FLEET_CRASH_AT", step.to_string())
                .env("FLEET_NO_FLUSH", "1")
                .output()
                .unwrap();
            let is_new = read_lock(dir.path()) != lock();
            results.push(is_new);
            // What is left does not hinder the next run, which finishes the work.
            assert_eq!(pinned(dir.path()).is_empty(), is_new);
            assert_eq!(problems(dir.path()), []);
            if out.status.success() {
                break;
            }
        }
        assert!(results.len() > 5 && results.is_sorted(), "{results:?}");
    }

    /// The next one would find the new lock and place skills by it, and a loss of power can
    /// still bring back the old one.
    #[test]
    fn a_new_lock_that_may_not_last_is_not_for_a_second_try() {
        let dir = folder(CONFIG, &lock());
        fs::write(dir.path().join("skills/other/SKILL.md"), "new").unwrap();
        let mut results = Vec::new();
        for flush in 1.. {
            fs::write(dir.path().join("fleet.lock"), lock()).unwrap();
            let out = Command::new(env!("CARGO_BIN_EXE_fleet"))
                .args(["config", "pin", "--json", "--config"])
                .arg(dir.path().join("fleet.toml"))
                .env("FLEET_FAIL_AT", flush.to_string())
                .env("FLEET_NO_FLUSH", "1")
                .output()
                .unwrap();
            if out.status.success() {
                break;
            }
            let action = decode::<Failure>(&out.stdout).unwrap().action.unwrap();
            let is_new = read_lock(dir.path()) != lock();
            let expected = match is_new {
                true => (Began::Yes, false),
                false => (Began::No, true),
            };
            assert_eq!((action.began, action.can_repeat), expected, "flush {flush}");
            results.push(is_new);
        }
        // Only the last flush comes after the new file is in place.
        assert_eq!(results, [false, false, true]);
    }
}
