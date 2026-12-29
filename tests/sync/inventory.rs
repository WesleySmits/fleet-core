//! `fleet inventory`: what is on a computer next to what the configuration asks for.

use fleet::contract::encode;
use fleet::inventory::{Comparison, Contents, Entry, Inventory, State};

use super::*;

fn look(world: &World, target: &str) -> Inventory {
    let out = world.fleet(&["inventory", "--target", target, "--json"]);
    assert!(out.status.success(), "{out:?}");
    decode(&out.stdout).unwrap()
}

fn states(all: &Inventory) -> Vec<(&str, &str, State)> {
    let items = all.items.iter();
    items
        .map(|e| (e.product.as_str(), e.name.as_str(), e.state))
        .collect()
}

fn of<'a>(all: &'a Inventory, name: &str) -> &'a Entry {
    let mut found = all.items.iter().filter(|e| e.name == name);
    let one = found.next().unwrap_or_else(|| panic!("{name}: {all:?}"));
    assert!(found.next().is_none());
    one
}

fn diff(world: &World, target: &str, product: &str, skill: &str) -> Comparison {
    let args = [
        "inventory",
        "diff",
        product,
        skill,
        "--target",
        target,
        "--json",
    ];
    let out = world.fleet(&args);
    assert!(out.status.success(), "{out:?}");
    decode(&out.stdout).unwrap()
}

fn texts(found: &Comparison) -> Vec<(&str, Option<&Contents>, Option<&Contents>)> {
    let files = found.files.iter();
    files
        .map(|f| {
            let [before, after] = [&f.before, &f.after].map(|s| s.as_ref().map(|s| &s.contents));
            (f.path.as_str(), before, after)
        })
        .collect()
}

#[test]
fn it_only_looks_and_never_shows_a_text_by_itself() {
    let world = instructed();
    let before = snapshot(&world.path("."));
    let all = look(&world, "desk");
    assert_eq!(
        states(&all),
        [
            ("codex", "AGENTS.md", State::Missing),
            ("claude", "CLAUDE.md", State::Missing),
            ("gemini", "GEMINI.md", State::Missing),
            ("codex", "format-note", State::Missing),
        ]
    );
    let (text, _) = world.both(&["inventory", "--target", "desk"]);
    assert!(text.contains("example/format-note: missing"), "{text}");
    assert!(!format!("{all:?}{text}").contains("Be kind"));
    // Not even a state folder.
    assert_eq!(snapshot(&world.path(".")), before);

    assert_eq!(sync(&world).0, Some(0));
    let before = snapshot(&world.path("."));
    let all = look(&world, "desk");
    assert!(
        all.items.iter().all(|e| e.state == State::Current),
        "{all:?}"
    );
    let skill = of(&all, "format-note");
    assert_eq!(skill.profiles, ["work"]);
    let release = skill.installed.as_ref().unwrap();
    assert_eq!(release.tree, skill.desired.as_ref().unwrap().tree);
    assert_eq!(snapshot(&world.path(".")), before);
}

#[test]
fn each_state_is_told_apart() {
    let world = one();
    assert_eq!(sync(&world).0, Some(0));
    // Edited next to the configuration: that counts before anybody pinned it.
    let lock = fs::read(world.path("fleet.lock")).unwrap();
    fs::write(world.path("src/other/SKILL.md"), "other 2.0.0\n").unwrap();
    let all = look(&world, "desk");
    assert_eq!(of(&all, "other").state, State::Different);
    assert_eq!(all.unpinned.len(), 1);
    assert_eq!(fs::read(world.path("fleet.lock")).unwrap(), lock);

    // Edited where a program reads it, and one that somebody put in the place of a link.
    let edited = world.release("format-note").join("SKILL.md");
    chmod(&edited, 0o644);
    fs::write(&edited, "mine\n").unwrap();
    fs::remove_file(world.skill("other")).unwrap();
    fs::create_dir(world.skill("other")).unwrap();
    // A skill of somebody else, and what is no skill at all.
    fs::create_dir(world.skill("own")).unwrap();
    fs::write(world.skill("own").join("SKILL.md"), "own\n").unwrap();
    fs::write(world.skill("notes.txt"), "").unwrap();
    let all = look(&world, "desk");
    let state = |name| of(&all, name).state;
    assert_eq!(state("format-note"), State::Edited);
    assert_eq!(state("other"), State::Foreign);
    assert_eq!(state("own"), State::External);
    let reason = of(&all, "format-note").reason.as_ref().unwrap();
    assert_eq!(reason.code, ErrorCode::ModifiedRelease);
    assert!(all.items.iter().all(|e| e.name != "notes.txt"));

    // Not asked for any more: Fleet says that it is still there.
    let world = one();
    assert_eq!(sync(&world).0, Some(0));
    world.configure(&[]);
    let all = look(&world, "desk");
    assert_eq!(of(&all, "other").state, State::Unused);
    assert_eq!(of(&all, "format-note").state, State::Current);

    // A folder that is gone is not the same as an empty one.
    fs::remove_dir_all(world.path("skills")).unwrap();
    let all = look(&world, "desk");
    let entry = of(&all, "format-note");
    assert_eq!(entry.state, State::Blocked);
    assert_eq!(entry.reason.as_ref(), all.folders[0].error.as_ref());
    assert!(entry.reason.is_some());
}

#[test]
fn what_a_skill_requires_is_there_too() {
    let world = World::new();
    let all = look(&world, "desk");
    let other = of(&all, "other");
    assert_eq!(other.state, State::Missing);
    assert!(other.profiles.is_empty());
    assert_eq!(other.required_by, [SKILL.parse().unwrap()]);
}

#[test]
fn a_difference_has_the_texts_of_what_changes_and_nothing_else() {
    let world = instructed();
    let shown = |text: &str| Contents::Text(text.into());
    let found = diff(&world, "desk", "codex", "alice/instructions");
    let new = shown("Be kind.\n\nOnly for codex.\n");
    assert_eq!(texts(&found), [("AGENTS.md", None, Some(&new))]);

    assert_eq!(sync(&world).0, Some(0));
    assert!(diff(&world, "desk", "codex", SKILL).files.is_empty());
    write_parts(&world, "Check first.");
    let found = diff(&world, "desk", "codex", "alice/instructions");
    let newer = shown("Check first.\n\nOnly for codex.\n");
    assert_eq!(found.state, State::Different);
    assert_eq!(texts(&found), [("AGENTS.md", Some(&new), Some(&newer))]);

    // One file is new, one goes, one changes, and the last one is no text.
    let source = world.path("src/format-note");
    fs::write(source.join("SKILL.md"), "\u{1b}[31mnewer\n").unwrap();
    fs::remove_dir_all(source.join("scripts")).unwrap();
    fs::write(source.join("image"), [0, 159, 146, 150]).unwrap();
    fs::write(source.join("large"), "x".repeat(60_000)).unwrap();
    let found = diff(&world, "desk", "codex", SKILL);
    let old = ["SKILL.md", "scripts/run.sh"].map(|p| shown(&format!("format-note 1.0.0 {p}\n")));
    assert_eq!(
        texts(&found),
        [
            ("SKILL.md", Some(&old[0]), Some(&shown("\u{1b}[31mnewer\n"))),
            ("image", None, Some(&Contents::Binary)),
            ("large", None, Some(&Contents::TooLarge)),
            ("scripts/run.sh", Some(&old[1]), None),
        ]
    );
    let args = ["inventory", "diff", "codex", SKILL, "--target", "desk"];
    let (text, _) = world.both(&args);
    assert!(text.contains("+ \\u{1b}[31mnewer\n"), "{text:?}");

    let args = [
        "inventory",
        "diff",
        "claude",
        SKILL,
        "--target",
        "desk",
        "--json",
    ];
    let out = world.fleet(&args);
    let Failure { error: e, .. } = decode(&out.stdout).unwrap();
    assert_eq!(e.code, ErrorCode::InvalidValue, "{e}");
}

#[test]
fn another_computer_answers_for_itself_and_changes_nothing() {
    let two = two();
    assert_eq!(sync(&two.desk).0, Some(0));
    // Not the log of the SSH server of this test.
    let kept = |world: &World| {
        let mut found = snapshot(&world.path("."));
        found.retain(|file| !file.contains("/ssh/"));
        found
    };
    let before = [&two.desk, &two.laptop].map(kept);
    let all = look(&two.desk, "laptop");
    assert_eq!(states(&all).len(), 2);
    assert!(
        all.items.iter().all(|e| e.state == State::Current),
        "{all:?}"
    );
    assert!(
        of(&all, "other")
            .path
            .starts_with(two.laptop.path("skills").to_str().unwrap())
    );
    let after = [&two.desk, &two.laptop].map(kept);
    assert_eq!(before, after);

    // The old text was sent from here, so it can be shown without asking for it there.
    fs::write(two.desk.path("src/other/SKILL.md"), "newer\n").unwrap();
    let found = diff(&two.desk, "laptop", "codex", "example/other");
    let old = Contents::Text("other 1.0.0 SKILL.md\n".into());
    let new = Contents::Text("newer\n".into());
    assert_eq!(texts(&found), [("SKILL.md", Some(&old), Some(&new))]);
    // Without that, it is not guessed.
    fs::remove_dir_all(two.desk.root().join("objects")).unwrap();
    let found = diff(&two.desk, "laptop", "codex", "example/other");
    assert_eq!(texts(&found)[0].1, Some(&Contents::Elsewhere));
}

#[test]
fn a_computer_without_a_pairing_gives_an_error_and_no_empty_list() {
    let two = Two::new();
    two.desk.pin_alone("1.0.0");
    let out = two
        .desk
        .fleet(&["inventory", "--target", "laptop", "--json"]);
    let Failure { error: e, .. } = decode(&out.stdout).unwrap();
    assert_eq!((e.code, out.status.code()), (ErrorCode::NotPaired, Some(4)));
}

/// The pairing decides which places are looked at, also if the configuration has more.
#[test]
fn a_file_that_the_pairing_does_not_have_is_blocked() {
    let two = Two::new();
    two.desk.pin_alone("1.0.0");
    write_parts(&two.desk, "Be kind.");
    let products = programs("laptop", &two.laptop);
    let config = fs::read_to_string(two.desk.path("fleet.toml")).unwrap();
    let start = config.find("profiles = [\"work\"]\n\n[targets").unwrap();
    let end = config.find("[profiles.work]").unwrap();
    let config = [&config[..start], &products, &config[end..]].concat();
    fs::write(two.desk.path("fleet.toml"), &config).unwrap();
    let elsewhere = two.laptop.path("home/AGENTS.md");
    let first = home(&two.laptop, 0);
    pair_for(&two, &[("claude", &first), ("codex", &elsewhere)]);
    let all = look(&two.desk, "laptop");
    assert_eq!(of(&all, "CLAUDE.md").state, State::Missing);
    for name in ["AGENTS.md", "GEMINI.md"] {
        let entry = of(&all, name);
        assert_eq!(entry.state, State::Blocked);
        assert_eq!(entry.reason.as_ref().unwrap().code, ErrorCode::NotPermitted);
    }
}

/// Whether nothing in this document has another name or form now.
fn is_as_promised<T: fleet::contract::Message>(promised: &[u8]) -> bool {
    let json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
    let all: T = decode(promised).unwrap();
    json(&encode(&all).unwrap()) == json(promised)
}

/// The names of the fields that a client can count on.
#[test]
fn clients_can_rely_on_these_documents() {
    use fleet::{operations::Operations, review::Review, syncs::Syncs};
    let operations = include_bytes!("../client/operations.json");
    assert!(is_as_promised::<Operations>(operations));
    assert!(is_as_promised::<Inventory>(include_bytes!(
        "../client/inventory.json"
    )));
    let diff = include_bytes!("../client/inventory-diff.json");
    assert!(is_as_promised::<Comparison>(diff));
    assert!(is_as_promised::<Review>(include_bytes!(
        "../client/sync-review.json"
    )));
    assert!(is_as_promised::<Syncs>(include_bytes!(
        "../client/syncs.json"
    )));
}

/// What counts is what a sync would do.
#[test]
fn the_same_files_of_another_publisher_are_right() {
    let world = one();
    assert_eq!(sync(&world).0, Some(0));
    for file in ["fleet.toml", "fleet.lock"] {
        let text = fs::read_to_string(world.path(file)).unwrap();
        assert!(text.contains("example/"));
        fs::write(world.path(file), text.replace("example/", "renamed/")).unwrap();
    }
    let all = look(&world, "desk");
    let entry = of(&all, "other");
    assert_eq!(entry.state, State::Current);
    let names = [
        &entry.skill,
        &entry.installed.as_ref().map(|r| r.skill.clone()),
    ];
    let names = names.map(|name| name.as_ref().unwrap().to_string());
    assert_eq!(names, ["renamed/other", "example/other"]);
    let (exit, done) = sync(&world);
    assert_eq!(exit, Some(0));
    let mut skills = done.computers.iter().flat_map(|c| &c.skills);
    assert!(skills.all(|s| s.outcome == Outcome::Unchanged), "{done:?}");
}

#[test]
fn a_difference_with_many_files_says_how_many_are_left_out() {
    let world = one();
    let folder = world
        .path("src/format-note")
        .join("a".repeat(110))
        .join("b".repeat(110));
    fs::create_dir_all(&folder).unwrap();
    // JSON needs six bytes for each of these.
    let text = "\u{1}".repeat(300);
    for number in 0..900 {
        fs::write(folder.join(number.to_string()), &text).unwrap();
    }
    let found = diff(&world, "desk", "codex", SKILL);
    assert!(found.omitted > 0 && !found.files.is_empty());
    assert_eq!(found.files.len() + found.omitted as usize, 902);
}

/// A Mac refuses such a name.
#[cfg(target_os = "linux")]
#[test]
fn a_skill_with_a_name_that_is_no_text_is_not_hidden() {
    use std::os::unix::ffi::OsStrExt as _;
    let world = one();
    let name = std::ffi::OsStr::from_bytes(b"own-\xff");
    let folder = world.path("skills").join(name);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("SKILL.md"), "mine").unwrap();
    let all = look(&world, "desk");
    assert_eq!(of(&all, "own-\u{fffd}").state, State::External);
}
