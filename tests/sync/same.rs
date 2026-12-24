//! What Fleet did not make, but is exactly what it would place: `sync --same`.

use std::os::unix::fs::MetadataExt;

use rustix::fs::{XattrFlags, getxattr, setxattr};

use super::*;
use terminal::same_folder;

const SAME: [&str; 3] = ["sync", "--same", "--json"];
const NOTE: &str = "user.note";

fn same(world: &World) -> (Option<i32>, Synced) {
    read(&world.fleet(&SAME))
}

/// Everything about an item: also its identity and the note that `noted` makes. Only
/// the time at which its place changed is no part of it.
fn everything(path: &Path) -> (u64, Vec<String>, Vec<u8>) {
    let mut note = [0; 64];
    let size = getxattr(path, NOTE, &mut note).unwrap_or(0);
    let inode = fs::symlink_metadata(path).unwrap().ino();
    (inode, snapshot(path), note[..size].to_vec())
}

fn noted(path: &Path) {
    let done = setxattr(path, NOTE, b"from alice", XattrFlags::empty());
    // Not every disk of Linux can do this.
    assert!(done.is_ok() || !cfg!(target_os = "macos"), "{done:?}");
}

/// Where each thing went that a sync took over.
fn kept(synced: &Synced) -> Vec<PathBuf> {
    let skills = synced.computers.iter().flat_map(|c| &c.skills);
    let taken = skills.flat_map(|s| &s.taken_over).filter(|t| t.kept);
    taken.map(|t| PathBuf::from(&t.to)).collect()
}

fn reason(synced: &Synced, number: usize) -> &Error {
    synced.computers[0].skills[number].reason.as_ref().unwrap()
}

/// Whether Fleet keeps nothing any more, not even an empty folder.
fn keeps_nothing(world: &World) -> bool {
    let kept = world.root().join("kept");
    !kept.exists() || names(&kept).is_empty()
}

#[test]
fn the_same_folder_is_taken_over_when_asked_and_comes_back_as_it_was() {
    let world = one();
    let places = ["format-note", "other"].map(|name| world.skill(name));
    for (place, name) in places.iter().zip(["format-note", "other"]) {
        same_folder(&world, name);
        noted(place);
    }
    let (was, all) = (places.each_ref().map(|p| everything(p)), world.untouched());
    let said = places.each_ref().map(|path| path.to_str().unwrap());

    // Not without a question about it.
    let (exit, synced) = sync(&world);
    assert_eq!((exit, outcomes(&synced)), (Some(5), vec![Refused, Refused]));
    assert_eq!((taken(&synced), world.untouched()), (vec![], all.clone()));

    // Looking tells what would go and in which folder it would be kept.
    let (text, out) = world.both(&["sync", "--same", "--dry-run"]);
    let (exit, looked) = read(&out);
    assert_eq!((exit, outcomes(&looked)), (Some(0), vec![Planned, Planned]));
    let folder = world.root().join("kept");
    let to = folder.to_str().unwrap();
    assert_eq!(taken(&looked), [(said[0], to), (said[1], to)]);
    let line = format!(
        "    in the place of the same {:?}, kept in {to:?}\n",
        said[0]
    );
    assert!(text.contains(&line), "{text}");
    assert_eq!((world.untouched(), folder.exists()), (all.clone(), false));

    let (exit, synced) = same(&world);
    assert_eq!((exit, outcomes(&synced)), (Some(0), vec![Changed, Changed]));
    assert_eq!(versions(&world), all_at("1.0.0"));
    let there = kept(&synced);
    for (number, name) in ["format-note", "other"].into_iter().enumerate() {
        let run = synced.computers[0].skills[number].run.as_ref().unwrap();
        assert_eq!(there[number], folder.join(run.as_str()).join(name));
        assert_eq!(taken(&synced)[number].0, said[number]);
        assert_eq!(everything(&there[number]).0, was[number].0);
    }
    // There is nothing else in the folder that a program could find.
    let links = links(&world).into_iter().all(|link| link.is_some());
    assert_eq!((links, names(&world.path("skills")).len()), (true, 7));
    let (exit, again) = same(&world);
    assert_eq!((exit, again.id), (Some(0), None));

    let (exit, back) = undo(&world, &synced.id);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed, Changed]));
    assert_eq!(places.each_ref().map(|p| everything(p)), was);
    assert!(keeps_nothing(&world));
    // The undo can be undone, and that again.
    let (exit, forward) = undo(&world, &back.id);
    assert_eq!((exit, versions(&world)), (Some(0), all_at("1.0.0")));
    assert!(there.iter().all(|path| path.exists()));
    let (exit, _) = undo(&world, &forward.id);
    assert_eq!(exit, Some(0));
    assert_eq!(places.each_ref().map(|p| everything(p)), was);
}

type Change = fn(&Path);

#[test]
fn a_folder_that_differs_in_anything_stays() {
    let world = one();
    let place = world.skill("other");
    let cases: [(&str, Change); 14] = [
        ("notes.md does not belong there", |p| {
            fs::write(p.join("notes.md"), "").unwrap()
        }),
        (".hidden does not belong there", |p| {
            fs::write(p.join(".hidden"), "").unwrap()
        }),
        ("empty does not belong there", |p| {
            fs::create_dir(p.join("empty")).unwrap()
        }),
        (".git does not belong there", |p| {
            fs::create_dir(p.join(".git")).unwrap()
        }),
        (".DS_Store does not belong there", |p| {
            fs::remove_file(p.join(".DS_Store")).unwrap();
            fs::create_dir(p.join(".DS_Store")).unwrap();
        }),
        ("a-link does not belong there", |p| {
            symlink("SKILL.md", p.join("a-link")).unwrap()
        }),
        ("SKILL.md has other contents", |p| {
            // As long as before.
            let text = fs::read_to_string(p.join("SKILL.md")).unwrap();
            fs::write(p.join("SKILL.md"), text.to_uppercase()).unwrap();
        }),
        ("SKILL.md has other contents", |p| {
            fs::write(p.join("SKILL.md"), "more than that\n".repeat(9)).unwrap()
        }),
        ("SKILL.md is missing", |p| {
            fs::remove_file(p.join("SKILL.md")).unwrap()
        }),
        ("SKILL.md has other permissions", |p| {
            chmod(&p.join("SKILL.md"), 0o700)
        }),
        ("scripts/run.sh has other permissions", |p| {
            chmod(&p.join("scripts/run.sh"), 0o600)
        }),
        ("SKILL.md is a link", |p| {
            // Behind it is exactly the right text.
            fs::rename(p.join("SKILL.md"), p.parent().unwrap().join("text")).unwrap();
            symlink("../text", p.join("SKILL.md")).unwrap();
        }),
        ("scripts is a link", |p| {
            fs::rename(p.join("scripts"), p.parent().unwrap().join("scripts")).unwrap();
            symlink("../scripts", p.join("scripts")).unwrap();
        }),
        ("it cannot be compared: ", |p| {
            chmod(&p.join("SKILL.md"), 0o000)
        }),
    ];
    for (expected, change) in cases {
        for rest in ["text", "scripts"] {
            let path = world.skill(rest);
            let _ = fs::remove_file(&path).or_else(|_| fs::remove_dir_all(&path));
        }
        let _ = fs::remove_dir_all(&place);
        same_folder(&world, "other");
        change(&place);
        let was = snapshot(&world.path("skills"));
        for way in ["--same", "--take-over"] {
            let (_, synced) = read(&world.fleet(&["sync", way, "--json"]));
            let why = reason(&synced, 1).to_string();
            assert!(why.contains(expected), "{expected}: {why}");
            assert!(why.contains("a folder that Fleet did not make"), "{why}");
            assert_eq!(outcomes(&synced)[1], Refused, "{expected}");
            // The other skill is there now.
            let mut now = snapshot(&world.path("skills"));
            now.retain(|line| was.contains(line));
            assert!(was.len() - now.len() <= 1, "{expected}: {was:?} {now:?}");
            assert_eq!(taken(&synced), []);
        }
    }
    assert!(keeps_nothing(&world));
}

/// A second place is the same folder as the first one, or in it, or around it.
#[test]
fn a_source_of_the_configuration_stays() {
    type Setup = fn(&World) -> PathBuf;
    let cases: [(&str, Setup); 5] = [
        ("the source", |w| w.path("src")),
        ("a link above it", |w| {
            symlink(w.path(""), w.path("elsewhere")).unwrap();
            w.path("elsewhere/src")
        }),
        ("another spelling", |w| {
            // Where the disk does not have it, this is the first case again.
            let other = w.path("SRC");
            if other.exists() { other } else { w.path("src") }
        }),
        ("a source around it", |w| {
            let below = w.path("src/format-note/below");
            fs::create_dir(&below).unwrap();
            fs::rename(w.skill("other"), below.join("other")).unwrap();
            below
        }),
        ("a source in it", |w| {
            for to in [w.path("src/other/inner"), w.skill("other/inner")] {
                fs::create_dir(&to).unwrap();
                fs::write(to.join("SKILL.md"), "inner").unwrap();
            }
            let lock = fs::read_to_string(w.path("fleet.lock")).unwrap();
            let lock = lock.replace("\"src/format-note\"", "\"skills/other/inner\"");
            fs::write(w.path("fleet.lock"), lock).unwrap();
            w.path("skills")
        }),
    ];
    for (what, setup) in cases {
        let world = World::new();
        world.pin_alone("1.0.0");
        same_folder(&world, "other");
        let skills = setup(&world);
        let from = world.path("skills");
        world.configure(&[
            ("example/format-note", "example/other"),
            (from.to_str().unwrap(), skills.to_str().unwrap()),
        ]);
        let place = skills.join("other");
        let was = everything(&place);
        for way in ["--same", "--take-over"] {
            let (exit, synced) = read(&world.fleet(&["sync", way, "--json"]));
            assert_eq!(
                (exit, outcomes(&synced)),
                (Some(5), vec![Refused]),
                "{what}"
            );
            let why = reason(&synced, 0);
            assert_eq!(why.code, ErrorCode::NotManaged);
            assert!(
                why.to_string().contains("source of your config"),
                "{what}: {why}"
            );
            assert_eq!(everything(&place), was, "{what}");
        }
        assert!(keeps_nothing(&world));
        let (exit, synced) = sync(&world);
        assert_eq!(
            (exit, outcomes(&synced)),
            (Some(5), vec![Refused]),
            "{what}"
        );
        let why = reason(&synced, 0).to_string();
        assert!(
            why.ends_with("a folder that Fleet did not make is in the way"),
            "{why}"
        );
        let checked = world.fleet(&["config", "check"]);
        assert_eq!(checked.status.code(), Some(0), "{what}: {checked:?}");
    }

    // Of a link that leads there, only the link goes.
    let world = one();
    symlink("../src/other", world.skill("other")).unwrap();
    let was = everything(&world.path("src/other"));
    let (exit, synced) = same(&world);
    assert_eq!((exit, outcomes(&synced)), (Some(0), vec![Changed, Changed]));
    assert_eq!(everything(&world.path("src/other")), was);
}

#[test]
fn a_part_of_the_instructions_stays() {
    let world = instructed();
    let place = home(&world, 1);
    fs::write(&place, "Be kind.\n").unwrap();
    let config = fs::read_to_string(world.path("fleet.toml")).unwrap();
    let parts = "[\"texts/general.md\", \"texts/codex.md\"]";
    assert!(config.contains(parts));
    let config = config.replace(parts, "[\"home/codex/AGENTS.md\"]");
    fs::write(world.path("fleet.toml"), config).unwrap();
    let was = everything(&place);
    for way in ["--same", "--take-over"] {
        let (exit, synced) = read(&world.fleet(&["sync", way, "--json"]));
        assert_eq!(
            (exit, outcomes(&synced)[2]),
            (Some(5), Refused),
            "{synced:?}"
        );
        let why = reason(&synced, 2).to_string();
        assert!(why.contains("source of your config"), "{why}");
        assert_eq!(everything(&place), was);
    }
    assert!(keeps_nothing(&world));
    assert_eq!(outcomes(&sync(&world).1)[2], Refused);
}

/// The system does not move a folder that nobody may write in.
#[test]
fn a_read_only_folder_stays() {
    let world = one();
    same_folder(&world, "other");
    let place = world.skill("other");
    chmod(&place, 0o555);
    let was = everything(&place);
    let (exit, synced) = same(&world);
    assert_eq!((exit, outcomes(&synced)), (Some(5), vec![Changed, Refused]));
    assert_eq!(reason(&synced, 1).code, ErrorCode::NotPermitted);
    // It was not even tried.
    assert_eq!(synced.computers[0].skills[1].run, None);
    assert_eq!(everything(&place), was);
    chmod(&place, 0o755);
}

#[test]
fn a_link_is_only_the_same_if_what_it_leads_to_is() {
    let world = one();
    same_folder(&world, "other");
    let (place, own) = (world.skill("other"), world.path("own"));
    fs::rename(&place, &own).unwrap();
    for (text, is_same) in [
        ("../own", true),
        ("own-skill", false),
        ("nowhere", false),
        ("notes.txt", false),
        ("other", false),
    ] {
        let _ = fs::remove_file(&place);
        symlink(text, &place).unwrap();
        let was = (snapshot(&own), snapshot(&world.skill("own-skill")));
        let (_, synced) = same(&world);
        if is_same {
            assert_eq!(outcomes(&synced)[1], Changed, "{synced:?}");
            assert_eq!(taken(&synced), [(place.to_str().unwrap(), text)]);
            assert!(kept(&synced).is_empty());
            assert_eq!(undo(&world, &synced.id).0, Some(0));
        } else {
            assert_eq!(outcomes(&synced)[1], Refused, "{text}");
            let why = reason(&synced, 1).to_string();
            assert!(why.contains("'fleet sync --take-over'"), "{why}");
        }
        assert_eq!(links(&world)[1].as_deref(), Some(text));
        let now = (snapshot(&own), snapshot(&world.skill("own-skill")));
        assert_eq!(now, was);
    }
    // The other way still takes any of them, and no longer than that is asked.
    let (exit, synced) = read(&world.fleet(&["sync", "--same", "--take-over", "--json"]));
    assert_eq!((exit, taken(&synced).len()), (Some(0), 1));
}

/// Everything of `--same` is a part of `--take-over`.
#[test]
fn a_take_over_also_takes_what_is_the_same() {
    let world = one();
    same_folder(&world, "format-note");
    symlink("nowhere", world.skill("other")).unwrap();
    let was = everything(&world.skill("format-note"));
    for order in [["--same", "--take-over"], ["--take-over", "--same"]] {
        let args = [&["sync"], &order[..], &["--json"]].concat();
        let (exit, synced) = read(&world.fleet(&args));
        assert_eq!((exit, outcomes(&synced)), (Some(0), vec![Changed, Changed]));
        assert_eq!((kept(&synced).len(), taken(&synced).len()), (1, 2));
        assert_eq!(undo(&world, &synced.id).0, Some(0));
        assert_eq!(everything(&world.skill("format-note")), was);
        assert_eq!(links(&world)[1].as_deref(), Some("nowhere"));
    }
}

#[test]
fn the_same_instructions_are_taken_over_and_come_back() {
    let world = instructed();
    let texts = all_say("Be kind.").map(Option::unwrap);
    let places = [0, 1, 2].map(|program| home(&world, program));
    fs::write(&places[0], &texts[0]).unwrap();
    fs::write(&places[1], texts[1].replace("kind", "mean")).unwrap();
    fs::create_dir(&places[2]).unwrap();
    noted(&places[0]);
    let was = places.each_ref().map(|path| everything(path));
    let (exit, synced) = same(&world);
    let expected = vec![Changed, Changed, Refused, Refused];
    assert_eq!((exit, outcomes(&synced)), (Some(5), expected), "{synced:?}");
    assert!(reason(&synced, 2).to_string().contains("not the same"));
    assert_eq!(everything(&kept(&synced)[0]).0, was[0].0);
    assert!(places[0].is_symlink());
    // One that can be executed, or is no plain file, is something else too.
    fs::write(&places[1], &texts[1]).unwrap();
    chmod(&places[1], 0o755);
    fs::remove_dir(&places[2]).unwrap();
    fs::write(world.path("home/text"), &texts[2]).unwrap();
    symlink("../text", &places[2]).unwrap();
    let (_, second) = same(&world);
    let expected = [Unchanged, Unchanged, Refused, Changed];
    assert_eq!(outcomes(&second), expected);
    assert_eq!(undo(&world, &second.id).0, Some(0));
    assert_eq!(terminal::link_text(&places[2]).as_deref(), Some("../text"));

    assert_eq!(undo(&world, &synced.id).0, Some(0));
    assert_eq!(everything(&places[0]), was[0]);
    assert!(keeps_nothing(&world));
}

/// A new version, and the way back to the first one, are about links only.
#[test]
fn what_is_kept_outlives_updates_and_a_removal() {
    let world = one();
    same_folder(&world, "other");
    let place = world.skill("other");
    let was = everything(&place);
    let (_, first) = same(&world);
    let there = kept(&first).remove(0);
    let in_state = everything(&there);

    world.pin_alone("2.0.0");
    let (exit, second) = sync(&world);
    assert_eq!((exit, taken(&second)), (Some(0), vec![]));
    assert_eq!(everything(&there), in_state);
    assert_eq!(undo(&world, &second.id).0, Some(0));
    assert_eq!(versions(&world), all_at("1.0.0"));
    assert_eq!(everything(&there), in_state);

    // Nobody asks for it any more. What was there before Fleet stays where it is.
    world.configure(&[]);
    let path = there.to_str().unwrap();
    let line = format!("    what was there before Fleet stays in {path:?}\n");
    let (text, out) = world.both(&["remove", "example/other", "--dry-run"]);
    assert_eq!(read(&out).1.computers[0].skills[0].still_kept, [path]);
    assert!(text.contains(&line), "{text}");
    let (exit, gone) = remove(&world, "example/other");
    assert_eq!((exit, outcomes(&gone)), (Some(0), vec![Changed]));
    assert_eq!(gone.computers[0].skills[0].still_kept, [path]);
    assert_eq!((place.exists(), everything(&there)), (false, in_state));

    // The way back is the same as always, from the last to the first.
    let (exit, refused) = undo(&world, &first.id);
    assert_eq!(exit, Some(5));
    let why = refused.computers[0].skills[0].reason.as_ref().unwrap();
    assert!(why.to_string().contains(path), "{why}");
    assert_eq!(undo(&world, &gone.id).0, Some(0));
    let (_, last) = undo(&world, &first.id);
    assert_eq!(outcomes(&last)[0], Changed, "{last:?}");
    assert_eq!(everything(&place), was);
    // Then there is nothing to say about it.
    world.configure(&[BOTH]);
    assert_eq!(sync(&world).0, Some(5));
}

/// What is kept can have another inode after a backup, and its plan can be gone.
#[test]
fn a_removal_names_what_is_kept_whatever_happened_to_it() {
    let world = one();
    let second = world.path("second");
    fs::create_dir(&second).unwrap();
    let product = format!("[targets.desk.products.second]\nskills = {second:?}\n");
    let product = ("[profiles.work]", &*(product + "\n[profiles.work]"));
    world.configure(&[BOTH, product]);
    same_folder(&world, "other");
    let copy = |from: &Path, to: &Path| {
        let copied = Command::new("/bin/cp").arg("-Rp").args([from, to]).status();
        assert!(copied.unwrap().success());
    };
    copy(&world.skill("other"), &second.join("other"));
    let (exit, synced) = same(&world);
    assert_eq!((exit, kept(&synced).len()), (Some(0), 2));
    let there = kept(&synced);
    let away = world.path("away");
    for path in &there {
        fs::rename(path, &away).unwrap();
        copy(&away, path);
        fs::remove_dir_all(&away).unwrap();
    }
    world.configure(&[product, NONE]);
    let named = || {
        let (exit, looked) =
            read(&world.fleet(&["remove", "example/other", "--dry-run", "--json"]));
        assert_eq!(exit, Some(0));
        let skills = looked.computers[0].skills.iter();
        skills.map(|s| s.still_kept.clone()).collect::<Vec<_>>()
    };
    let [first, other] = [0, 1].map(|n| there[n].to_str().unwrap().to_owned());
    // Each names its own.
    assert_eq!(named(), [vec![first.clone()], vec![other.clone()]]);
    // Without the plan nobody knows of which one it was.
    let run = there[0].parent().unwrap().file_name().unwrap().to_str();
    fs::remove_file(world.root().join(format!("plans/{}.json", run.unwrap()))).unwrap();
    let mut both = vec![first.clone(), other];
    both.sort();
    assert_eq!(named(), [vec![first.clone()], both.clone()]);
    // A link is only something of Fleet that stayed behind.
    fs::remove_dir_all(&there[1]).unwrap();
    symlink("nowhere", &there[1]).unwrap();
    assert_eq!(named(), [vec![first.clone()], vec![first]]);
}

/// Some editors save a file by putting a new one in its place.
#[test]
fn a_kept_file_that_was_replaced_is_for_the_user_to_put_back() {
    let world = instructed();
    let place = home(&world, 0);
    fs::write(&place, all_say("Be kind.")[0].as_ref().unwrap()).unwrap();
    let (_, synced) = same(&world);
    let there = kept(&synced).remove(0);
    let new = there.with_extension("new");
    fs::write(&new, "edited").unwrap();
    fs::rename(&new, &there).unwrap();
    let (exit, back) = undo(&world, &synced.id);
    assert_eq!(exit, Some(5));
    let skills = &back.computers[0].skills;
    let why = skills
        .iter()
        .find_map(|s| s.reason.as_ref())
        .unwrap()
        .to_string();
    assert!(why.contains(there.to_str().unwrap()), "{why}");
    assert!(
        why.contains("another file or folder") && why.contains("yourself"),
        "{why}"
    );
    assert_eq!(fs::read_to_string(&there).unwrap(), "edited");
    assert!(place.is_symlink());
}

/// Something new has the name, or what was kept is gone.
#[test]
fn an_undo_overwrites_nothing_and_says_where_the_folder_is() {
    let world = one();
    same_folder(&world, "other");
    let place = world.skill("other");
    let was = everything(&place);
    let (_, synced) = same(&world);
    let there = kept(&synced).remove(0);
    let link = terminal::link_text(&place).unwrap();
    let is_refused = |part: &str| {
        let (exit, back) = undo(&world, &synced.id);
        assert_eq!((exit, outcomes(&back)[0]), (Some(5), Refused));
        let why = reason(&back, 0).to_string();
        assert!(why.contains(part), "{why}");
        assert!(why.contains(there.to_str().unwrap()), "{why}");
    };
    fs::remove_file(&place).unwrap();
    fs::write(&place, "new").unwrap();
    is_refused("stays in");
    assert_eq!(fs::read_to_string(&place).unwrap(), "new");
    assert_eq!(everything(&there).0, was.0);
    fs::remove_file(&place).unwrap();
    symlink(&link, &place).unwrap();

    // Another folder with the same files is not the one of the user.
    let away = world.path("away");
    fs::rename(&there, &away).unwrap();
    is_refused("not in");
    fs::create_dir(&there).unwrap();
    is_refused("another file or folder");
    assert_eq!(terminal::link_text(&place), Some(link));
    fs::remove_dir(&there).unwrap();
    fs::rename(&away, &there).unwrap();
    assert_eq!(undo(&world, &synced.id).0, Some(0));
    assert_eq!(everything(&place), was);
}

/// What the user changes in the kept folder is theirs, and comes back with it.
#[test]
fn an_edit_in_the_kept_folder_comes_back_too() {
    let world = one();
    same_folder(&world, "other");
    let (_, synced) = same(&world);
    fs::write(kept(&synced)[0].join("SKILL.md"), "edited").unwrap();
    assert_eq!(undo(&world, &synced.id).0, Some(0));
    let text = fs::read_to_string(world.skill("other/SKILL.md")).unwrap();
    assert_eq!(text, "edited");
}

/// One has a folder of its own and the other a link to that folder, or both have one.
#[test]
fn two_products_with_the_same_skill_get_back_what_each_had() {
    for is_linked in [true, false] {
        let world = one();
        let second = world.path("second");
        fs::create_dir(&second).unwrap();
        let product = format!("[targets.desk.products.second]\nskills = {second:?}\n");
        world.configure(&[BOTH, ("[profiles.work]", &(product + "\n[profiles.work]"))]);
        same_folder(&world, "other");
        let places = [world.skill("other"), second.join("other")];
        match is_linked {
            true => symlink(&places[0], &places[1]).unwrap(),
            false => {
                let copied = Command::new("/bin/cp").arg("-Rp").args(&places).status();
                assert!(copied.unwrap().success());
            }
        }
        let was = places.each_ref().map(|path| everything(path));
        let (exit, synced) = same(&world);
        assert_eq!((exit, outcomes(&synced)), (Some(0), vec![Changed; 4]));
        let count = if is_linked { 1 } else { 2 };
        assert_eq!((taken(&synced).len(), kept(&synced).len()), (2, count));
        for place in &places {
            let release = place.canonicalize().unwrap();
            assert!(terminal::link_text(place).unwrap().contains("/releases/"));
            assert!(release.starts_with(world.root().join("releases")));
        }
        assert_eq!(undo(&world, &synced.id).0, Some(0));
        assert_eq!(everything(&places[0]), was[0]);
        match is_linked {
            // A link is made again, as always.
            true => assert_eq!(fs::read_link(&places[1]).unwrap(), places[0]),
            false => assert_eq!(everything(&places[1]), was[1]),
        }
        assert!(keeps_nothing(&world));
    }
}

#[test]
fn it_works_the_same_on_another_computer() {
    let two = two();
    same_folder(&two.laptop, "other");
    let place = two.laptop.skill("other");
    let was = everything(&place);
    let (exit, looked) = read(&two.desk.fleet(&["sync", "--same", "--dry-run", "--json"]));
    assert_eq!((exit, outcomes(&looked)), (Some(0), vec![Planned; 4]));
    let folder = two.laptop.root().join("kept");
    let expected = [(place.to_str().unwrap(), folder.to_str().unwrap())];
    assert_eq!((taken(&looked), everything(&place)), (expected.into(), was));

    let was = everything(&place);
    let (exit, synced) = same(&two.desk);
    assert_eq!((exit, outcomes(&synced)), (Some(0), vec![Changed; 4]));
    let there = kept(&synced).remove(0);
    assert_eq!(everything(&there).0, was.0);
    assert!(there.starts_with(&folder));
    assert_eq!(versions(&two.laptop), all_at("1.0.0"));
    let (exit, back) = undo(&two.desk, &synced.id);
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Changed; 4]));
    assert_eq!(everything(&place), was);

    // Only that computer knows what differs, and it says so.
    fs::write(place.join("SKILL.md"), "mine").unwrap();
    let was = everything(&place);
    let (exit, refused) = same(&two.desk);
    assert_eq!((exit, outcomes(&refused)[3]), (Some(5), Refused));
    let why = refused.computers[1].skills[1].reason.as_ref().unwrap();
    assert!(why.to_string().contains("SKILL.md"), "{why}");
    assert_eq!(everything(&place), was);
}

/// The skills folder is on another disk than the state folder.
#[cfg(target_os = "macos")]
#[test]
fn a_folder_on_another_disk_stays() {
    let world = one();
    let at = world.path("disk");
    fs::create_dir(&at).unwrap();
    let _image = crate::image::Image::new(&world, &at);
    same_folder(&world, "other");
    let (from, place) = (world.skill("other"), at.join("other"));
    let copied = Command::new("/bin/cp")
        .arg("-Rp")
        .args([&from, &place])
        .status();
    assert!(copied.unwrap().success());
    let skills = world.path("skills");
    world.configure(&[BOTH, (skills.to_str().unwrap(), at.to_str().unwrap())]);
    let was = everything(&place);
    for way in ["--same", "--take-over"] {
        let (exit, synced) = read(&world.fleet(&["sync", way, "--json"]));
        assert_eq!((exit, outcomes(&synced)[1]), (Some(5), Refused));
        let why = reason(&synced, 1);
        assert_eq!(why.code, ErrorCode::UnsafeStorage);
        assert!(why.to_string().contains("another disk"), "{why}");
        // It was not even tried.
        assert_eq!(synced.computers[0].skills[1].run, None);
        assert_eq!(everything(&place), was);
    }
    assert!(keeps_nothing(&world));
}
