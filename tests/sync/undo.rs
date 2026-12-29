//! `fleet rollback --review` and `--yes`: what an undo would do, a yes to exactly that, and
//! what `fleet syncs` knows about it later.

use fleet::inspect::RunReport;
use fleet::rollback::review::{Computer, Outcome as Seen, Review, Thing};
use fleet::syncs::{Syncs, Undo};

use super::*;

/// What a review may not change on this computer: everything but its locks.
fn all_of(world: &World) -> Vec<String> {
    let mut found = snapshot(&world.path("skills"));
    for folder in ["plans", "sent", "syncs", "runs", "owners", "ended"] {
        let folder = world.root().join(folder);
        if folder.exists() {
            found.extend(snapshot(&folder));
        }
    }
    found
}

fn review(world: &World, id: &RunId) -> Review {
    let before = all_of(world);
    let out = world.fleet(&["rollback", id.as_str(), "--review", "--json"]);
    assert_eq!((out.status.code(), stderr(&out)), (Some(0), String::new()));
    assert_eq!(all_of(world), before);
    let shown: Review = decode(&out.stdout).unwrap();
    assert_eq!(shown.question.is_some(), shown.approval_code.is_some());
    shown
}

fn confirm(world: &World, shown: &Review) -> Output {
    let code = shown.approval_code.as_ref().expect("something to undo");
    world.fleet(&["rollback", shown.id.as_str(), "--yes", code, "--json"])
}

/// The old yes does nothing, and it is safe to try.
fn is_outdated(world: &World, shown: &Review) {
    let before = all_of(world);
    let out = confirm(world, shown);
    let failure: Failure = decode(&out.stdout).unwrap();
    assert_eq!(
        (failure.error.code, out.status.code()),
        (ErrorCode::NotApproved, Some(4))
    );
    let (began, can_repeat) = (Began::No, true);
    assert_eq!(failure.action, Some(Action { began, can_repeat }));
    assert_eq!(all_of(world), before);
}

fn seen(computer: &Computer) -> Vec<Seen> {
    computer.runs.iter().map(|run| run.outcome).collect()
}

/// What became of undoing each run of this sync.
fn undos(world: &World, id: &RunId) -> (Option<RunId>, Vec<Option<Undo>>) {
    let all: Syncs = decode(&world.fleet(&["syncs", "--json"]).stdout).unwrap();
    let mut all = all.syncs.into_iter();
    let one = all.find(|one| one.id == *id).unwrap();
    let undos = one.runs.into_iter().map(|run| run.undo);
    (one.undone_by, undos.collect())
}

fn ends(world: &World, id: &RunId) -> Vec<Option<Outcome>> {
    let (_, undos) = undos(world, id);
    let ends = undos.into_iter().map(|undo| undo.map(|undo| undo.outcome));
    ends.collect()
}

#[test]
fn a_yes_undoes_what_was_shown_on_every_computer_and_only_once() {
    let two = two();
    let desk = &two.desk;
    let id = sync(desk).1.id.unwrap();
    assert_eq!(ends(desk, &id), [None, None, None, None]);
    let laptop = snapshot(&two.laptop.path("skills"));

    let shown = review(desk, &id);
    assert_eq!(snapshot(&two.laptop.path("skills")), laptop);
    assert_eq!((&shown.id, shown.undo_first.len()), (&id, 0));
    let [first, second] = &shown.computers[..] else {
        panic!("{shown:?}")
    };
    for (world, computer) in [(desk, first), (&two.laptop, second)] {
        assert_eq!(
            (seen(computer), &computer.error),
            (vec![Seen::Planned; 2], &None)
        );
        // The newest first, like the undo itself.
        assert_eq!(computer.runs[0].skill.as_str(), "example/other");
        let [change] = &computer.runs[0].changes[..] else {
            panic!("{computer:?}")
        };
        assert_eq!(change.path, world.skill("other").to_str().unwrap());
        let tree = desk.package("other").tree;
        let version = "1.0.0".into();
        assert_eq!(change.now, Thing::Release { version, tree });
        assert_eq!(change.then, Thing::Nothing);
    }
    let question = shown.question.as_ref().unwrap();
    let part = "laptop\n  undo: example/other for codex\n";
    assert!(question.contains(part), "{question}");

    // Looking does not wear it out.
    assert_eq!(review(desk, &id).approval_code, shown.approval_code);
    let (exit, done) = read(&confirm(desk, &shown));
    assert_eq!((exit, outcomes(&done)), (Some(0), vec![Changed; 4]));
    assert_eq!(
        [desk, &two.laptop].map(versions),
        [[None, None], [None, None]]
    );
    // The answer can have been lost.
    is_outdated(desk, &shown);
    let left = review(desk, &id);
    assert_eq!(seen(&left.computers[1]), [Seen::Unchanged; 2]);
    assert_eq!(left.approval_code, None);

    let back = done.id.unwrap();
    let (by, each) = undos(desk, &id);
    assert_eq!(by.as_ref(), Some(&back));
    assert_eq!(each.len(), 4);
    for undo in each {
        let undo = undo.unwrap();
        assert_eq!((undo.sync.as_ref(), undo.outcome), (Some(&back), Changed));
    }

    // Undoing the undo puts everything in place again. The first yes is not one to that.
    let again = review(desk, &back);
    assert_eq!(read(&confirm(desk, &again)).0, Some(0));
    assert_eq!(versions(&two.laptop), all_at("1.0.0"));
    assert_eq!(ends(desk, &id), [None, None, None, None]);
    assert_eq!(ends(desk, &back), [Some(Changed); 4]);
    is_outdated(desk, &shown);
    assert_ne!(review(desk, &id).approval_code, shown.approval_code);
}

#[test]
fn a_computer_that_is_away_is_left_out_and_can_be_seen_later() {
    let two = two();
    let desk = &two.desk;
    let id = sync(desk).1.id.unwrap();
    let all = review(desk, &id);
    let proxy = fs::read_to_string(two.ssh("proxy")).unwrap();
    two.script("proxy", "exit 1");
    // It was there when somebody said yes.
    is_outdated(desk, &all);

    let part = review(desk, &id);
    let laptop = &part.computers[1];
    assert_eq!(seen(laptop), [Seen::Unknown; 2]);
    assert_eq!(laptop.error.as_ref().unwrap().code, ErrorCode::NotReachable);
    assert_eq!(seen(&part.computers[0]), [Seen::Planned; 2]);
    // And here it was not.
    let away = fs::read(two.ssh("proxy")).unwrap();
    fs::write(two.ssh("proxy"), &proxy).unwrap();
    is_outdated(desk, &part);
    assert_eq!(versions(&two.laptop), all_at("1.0.0"));

    fs::write(two.ssh("proxy"), away).unwrap();
    let (exit, done) = read(&confirm(desk, &part));
    assert_eq!((exit, outcomes(&done)), (Some(5), vec![Changed; 2]));
    let [_, laptop] = &done.computers[..] else {
        panic!("{done:?}")
    };
    assert_eq!((laptop.target.as_str(), laptop.not_tried), ("laptop", 2));
    assert_eq!(laptop.error.as_ref().unwrap().code, ErrorCode::NotReachable);

    // All of it looks undone, and each run says that it is not.
    let (by, _) = undos(desk, &id);
    assert_eq!(by, done.id);
    let mut found = ends(desk, &id);
    found.sort_by_key(Option::is_some);
    assert_eq!(found, [None, None, Some(Changed), Some(Changed)]);

    fs::write(two.ssh("proxy"), proxy).unwrap();
    let rest = review(desk, &id);
    assert_eq!(seen(&rest.computers[0]), [Seen::Unchanged; 2]);
    assert_eq!(seen(&rest.computers[1]), [Seen::Planned; 2]);
    let (exit, done) = read(&confirm(desk, &rest));
    assert_eq!(exit, Some(0));
    assert_eq!(outcomes(&done), [Unchanged, Unchanged, Changed, Changed]);
    assert_eq!(ends(desk, &id), [Some(Changed); 4]);
}

/// Each run is looked at while all of them are still there, but not undone like that.
#[test]
fn what_an_earlier_step_solves_is_not_in_the_way() {
    let two = two();
    let desk = &two.desk;
    let source = desk.path("src/zebra");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("SKILL.md"), "zebra 1.0.0").unwrap();
    // Both need `other`, which comes with the first of them.
    desk.pin("1.0.0");
    let lock = fs::read_to_string(desk.path("fleet.lock")).unwrap();
    let zebra = format!(
        "\n[[package]]\nname = \"example/zebra\"\nkind = \"skill\"\nversion = \"1.0.0\"\n\
         license = \"MIT\"\nsource = \"src/zebra\"\nrequires = [\"example/other\"]\n\
         [[package.files]]\npath = \"SKILL.md\"\nsha256 = \"{}\"\nsize = 11\nexecutable = false\n",
        Digest::of(b"zebra 1.0.0").hex()
    );
    fs::write(desk.path("fleet.lock"), lock + &zebra).unwrap();
    let config = fs::read_to_string(desk.path("fleet.toml")).unwrap();
    let config = config.replace("note\", \"example/other\"", "note\", \"example/zebra\"");
    fs::write(desk.path("fleet.toml"), config).unwrap();
    let (exit, done) = sync(desk);
    assert_eq!(
        (exit, outcomes(&done)),
        (Some(0), vec![Changed; 4]),
        "{done:?}"
    );

    let there = |world: &World| names(&world.path("skills"));
    let all = there(&two.laptop);
    assert!(
        ["format-note", "other", "zebra"]
            .iter()
            .all(|n| all.contains(&(*n).into()))
    );
    let mut id = done.id.unwrap();
    for _ in 0..2 {
        let shown = review(desk, &id);
        for computer in &shown.computers {
            assert_eq!(seen(computer), [Seen::Planned; 2], "{shown:?}");
        }
        let (exit, done) = read(&confirm(desk, &shown));
        assert_eq!(
            (exit, outcomes(&done)),
            (Some(0), vec![Changed; 4]),
            "{done:?}"
        );
        id = done.id.unwrap();
    }
    assert_eq!(there(&two.laptop), all);

    // If the first step cannot be done, what it would solve is still in the way.
    fs::write(source.join("SKILL.md"), "zebra 2.0.0").unwrap();
    let later = sync(desk).1.id.unwrap();
    let shown = review(desk, &id);
    assert_eq!(shown.undo_first, [later]);
    for computer in &shown.computers {
        assert_eq!(seen(computer), [Seen::Refused; 2], "{shown:?}");
        let reason = computer.runs[1].reason.as_ref().unwrap();
        assert_eq!(reason.code, ErrorCode::StillRequired);
    }
}

#[test]
fn one_run_can_be_reviewed_and_undone_like_a_sync() {
    let two = two();
    let desk = &two.desk;
    let (_, done) = sync(desk);
    let id = done.id.unwrap();
    for (number, world) in [desk, &two.laptop].into_iter().enumerate() {
        let run = done.computers[number].skills[1].run.as_ref().unwrap();
        let shown = review(desk, run);
        assert_eq!((&shown.id, shown.computers.len()), (run, 1));
        assert_eq!(seen(&shown.computers[0]), [Seen::Planned]);
        assert_eq!(versions(world), all_at("1.0.0"));
        let out = confirm(desk, &shown);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let report: RunReport = decode(&out.stdout).unwrap();
        let reverses = run.clone();
        assert_eq!(report.action, PlanAction::Rollback { reverses });
        assert_eq!(versions(world), [Some("1.0.0".into()), None]);
        is_outdated(desk, &shown);

        let (by, each) = undos(desk, &id);
        let undone: Vec<_> = each.into_iter().flatten().collect();
        assert_eq!((by, undone.len()), (None, number + 1));
        let (run, sync, outcome) = (report.run, None, Changed);
        assert!(undone.contains(&Undo { run, sync, outcome }), "{undone:?}");
    }

    // Without a yes for a plan that nobody carried out.
    let plan = desk.path("fleet.lock");
    assert!(plan.exists());
    desk.pin_alone("2.0.0");
    let plan = desk.planned();
    let shown = review(desk, &plan.run);
    let run = &shown.computers[0].runs[0];
    let code = run.reason.as_ref().unwrap().code;
    assert_eq!(
        (run.outcome, code),
        (Seen::Refused, ErrorCode::NothingToRollBack)
    );
    assert_eq!(shown.approval_code, None);
}

/// A plan for this skill on `target` that nobody carries out.
fn planned(desk: &World, target: &str, skill: &str) -> Plan {
    let select = format!("skill:{skill}");
    let args = ["plan", "--target", target, "--select", &select, "--json"];
    let answer: Answer = decode(&desk.fleet(&args).stdout).unwrap();
    match answer.outcome {
        plan::Outcome::Planned(plan) => *plan,
        _ => panic!("{answer:?}"),
    }
}

/// As if this sync stopped on both computers right before it started one of its runs.
fn never_started(desk: &World, done: &Synced, at: usize, skill: &str) -> [Plan; 2] {
    let id = done.id.as_ref().unwrap();
    let record = desk.root().join(format!("syncs/{id}.json"));
    [0, 1].map(|number| {
        let computer = &done.computers[number];
        let plan = planned(desk, computer.target.as_str(), skill);
        let old = computer.skills[at].run.as_ref().unwrap();
        let text = fs::read_to_string(&record).unwrap();
        fs::write(&record, text.replace(old.as_str(), plan.run.as_str())).unwrap();
        plan
    })
}

#[test]
fn a_run_that_never_started_is_only_taken_back_after_a_yes() {
    let two = two();
    let desk = &two.desk;
    let (_, done) = sync(desk);
    let id = done.id.clone().unwrap();
    assert_eq!(undo(desk, &done.id).0, Some(0));
    never_started(desk, &done, 0, SKILL);
    let started = || [desk, &two.laptop].map(|world| world.store().runs().unwrap().len());
    let before = started();
    let shown = review(desk, &id);
    assert_eq!(started(), before);
    for computer in &shown.computers {
        assert_eq!(seen(computer), [Seen::Unchanged, Seen::NotStarted]);
        assert!(computer.runs[1].changes.is_empty());
    }
    let (exit, back) = read(&confirm(desk, &shown));
    assert_eq!((exit, outcomes(&back)), (Some(0), vec![Unchanged; 4]));
    assert_eq!(started(), before.map(|count| count + 1));
    is_outdated(desk, &shown);
    assert_eq!(review(desk, &id).approval_code, None);
}

/// The yes was to keep it from starting, not to undo it.
#[test]
fn a_run_that_starts_after_the_yes_is_not_undone() {
    let two = two();
    let desk = &two.desk;
    let (_, done) = sync(desk);
    assert_eq!(undo(desk, &done.id).0, Some(0));
    let [_, plan] = never_started(desk, &done, 0, SKILL);
    let shown = review(desk, done.id.as_ref().unwrap());

    // The first connection looks again. The second one is there for the work.
    let args = ["apply", plan.run.as_str()];
    let asked = stderr(&two.laptop.fleet(&args));
    let code = asked.split("--yes ").nth(1).expect(&asked);
    let code: String = code.chars().take_while(char::is_ascii_hexdigit).collect();
    let apply = two.laptop.command(&[&args[..], &["--yes", &code]].concat());
    let vars = apply
        .get_envs()
        .map(|(name, value)| format!("{}='{}'", name.display(), value.unwrap().display()));
    let words = [apply.get_program()].into_iter().chain(apply.get_args());
    let words = words.map(|word| format!("'{}'", word.display()));
    let apply: Vec<_> = vars.chain(words).collect();
    let mark = two.ssh("looked");
    let mark = mark.display();
    let proxy = fs::read_to_string(two.ssh("proxy")).unwrap();
    let line = format!(
        "if [ -e {mark} ]; then {} </dev/null; fi\ntouch {mark}\n{}",
        apply.join(" "),
        proxy.lines().last().unwrap()
    );
    two.script("proxy", &line);
    let (exit, back) = read(&confirm(desk, &shown));
    assert_eq!(versions(&two.laptop), [Some("1.0.0".into()), None]);
    let expected = vec![Unchanged, Unchanged, Unchanged, Refused];
    let mut found = outcomes(&back);
    found.sort_by_key(|end| *end == Refused);
    assert_eq!((exit, found), (Some(5), expected), "{back:?}");
    let mut reasons = back.computers[1]
        .skills
        .iter()
        .filter_map(|s| s.reason.as_ref());
    assert_eq!(reasons.next().unwrap().code, ErrorCode::NotApproved);

    // The same on this computer.
    let world = one();
    let id = sync(&world).1.id.unwrap();
    let made = || fleet::sync::made(&world.store(), &id).unwrap().unwrap();
    let all = review(&world, &id).runs(|_| true);
    let before = all_of(&world);
    let undo = |not_started| {
        let (root, store) = (world.path(""), world.store());
        fleet::sync::undo(&root, &store, &id, made(), not_started, &|_| {}).unwrap()
    };
    let refused = undo(&all);
    assert_eq!(outcomes(&refused), [Refused; 2]);
    for skill in &refused.computers[0].skills {
        assert_eq!(skill.reason.as_ref().unwrap().code, ErrorCode::NotApproved);
    }
    assert_eq!(all_of(&world), before);
}

/// Taking such a run back has to wait for the unfinished one too.
#[test]
fn an_unfinished_run_also_hides_what_never_started() {
    let two = two();
    let desk = &two.desk;
    let (_, done) = sync(desk);
    desk.pin_alone("2.0.0");
    never_started(desk, &done, 1, "example/other");
    for (world, target) in [(desk, "desk"), (&two.laptop, "laptop")] {
        claimed(world, &planned(desk, target, SKILL));
    }
    let shown = review(desk, done.id.as_ref().unwrap());
    for computer in &shown.computers {
        assert_eq!(seen(computer), [Seen::Unknown; 2], "{shown:?}");
        let error = computer.error.as_ref().unwrap();
        assert_eq!(error.code, ErrorCode::UnsettledRun);
    }
    assert_eq!(shown.approval_code, None);
}

/// There is no question then, so there is no code that anybody can have been given.
#[test]
fn a_yes_to_nothing_does_nothing_and_gets_no_code() {
    let two = two();
    let desk = &two.desk;
    let (_, done) = sync(desk);
    assert_eq!(undo(desk, &done.id).0, Some(0));
    let mut ids = vec![done.id.clone().unwrap()];
    let last = |at: usize| done.computers[at].skills[1].run.clone().unwrap();
    ids.extend([last(0), last(1)]);
    for id in ids {
        let shown = review(desk, &id);
        assert_eq!((shown.question, shown.approval_code), (None, None));
        let before = all_of(desk);
        let out = desk.fleet(&["rollback", id.as_str(), "--yes", "1a2b3c4d", "--json"]);
        let failure: Failure = decode(&out.stdout).unwrap();
        assert_eq!(failure.error.code, ErrorCode::NotApproved);
        assert!(!format!("{} {}", failure.error, stderr(&out)).contains("--yes"));
        assert_eq!((out.status.code(), all_of(desk)), (Some(4), before));
    }
}

#[test]
fn what_nobody_tried_is_no_success() {
    let mut done = sync(&one()).1;
    assert_eq!(done.exit_code(), 0);
    done.computers[0].not_tried = 1;
    assert_eq!(done.exit_code(), 5);
}

#[test]
fn a_journal_that_is_gone_is_not_taken_for_a_run_that_never_started() {
    let two = two();
    let (_, done) = sync(&two.desk);
    for (world, computer) in [&two.desk, &two.laptop].iter().zip(&done.computers) {
        let run = computer.skills[0].run.as_ref().unwrap();
        fs::rename(world.root().join(format!("runs/{run}")), world.path("away")).unwrap();
    }
    let shown = review(&two.desk, &done.id.unwrap());
    let codes = [ErrorCode::DamagedJournal, ErrorCode::NothingToRollBack];
    for (computer, code) in shown.computers.iter().zip(codes) {
        assert_eq!(seen(computer), [Seen::Planned, Seen::Refused]);
        assert_eq!(computer.runs[1].reason.as_ref().unwrap().code, code);
    }

    // The record of who placed it can be gone too. The link still says enough.
    let world = one();
    let (_, done) = sync(&world);
    let run = done.computers[0].skills[0].run.as_ref().unwrap();
    for (from, to) in [(format!("runs/{run}"), "run"), ("owners".into(), "owners")] {
        fs::rename(world.root().join(from), world.path(to)).unwrap();
    }
    let shown = review(&world, &done.id.unwrap());
    let run = &shown.computers[0].runs[1];
    assert_eq!(run.outcome, Seen::Refused);
    assert_eq!(run.reason.as_ref().unwrap().code, ErrorCode::DamagedJournal);
}

#[test]
fn an_undo_without_its_journal_is_not_called_not_started() {
    let world = one();
    let (_, done) = sync(&world);
    let back = undo(&world, &done.id).1;
    let run = back.computers[0].skills[0].run.as_ref().unwrap();
    fs::rename(world.root().join(format!("runs/{run}")), world.path("away")).unwrap();
    let shown = review(&world, &back.id.unwrap());
    let runs = &shown.computers[0].runs;
    let lost = runs.iter().find(|one| one.run == *run).unwrap();
    assert_eq!(lost.outcome, Seen::Refused);
    assert_eq!(
        lost.reason.as_ref().unwrap().code,
        ErrorCode::DamagedJournal
    );
}

/// Then nobody can say whether they left something.
#[test]
fn runs_without_a_journal_in_a_folder_that_cannot_be_read_are_not_called_not_started() {
    let two = two();
    let (_, done) = sync(&two.desk);
    for world in [&two.desk, &two.laptop] {
        for name in ["runs", "owners"] {
            fs::rename(world.root().join(name), world.path(name)).unwrap();
        }
        chmod(world.skill("other").parent().unwrap(), 0);
    }
    let shown = review(&two.desk, &done.id.unwrap());
    for world in [&two.desk, &two.laptop] {
        chmod(world.skill("other").parent().unwrap(), 0o755);
    }
    assert_eq!((shown.question, shown.approval_code), (None, None));
    for computer in &shown.computers {
        assert_eq!(seen(computer), [Seen::Refused; 2]);
        for run in &computer.runs {
            assert_eq!(run.reason.as_ref().unwrap().code, ErrorCode::Unreadable);
        }
    }
}

/// Its plan still says what it was for.
#[test]
fn an_undo_with_a_damaged_journal_is_unknown_and_not_left_out() {
    let world = one();
    let (_, done) = sync(&world);
    let back = undo(&world, &done.id).1;
    for skill in &back.computers[0].skills {
        let run = skill.run.as_ref().unwrap();
        let folder = world.root().join(format!("runs/{run}"));
        for file in fs::read_dir(folder).unwrap() {
            fs::write(file.unwrap().path(), "{").unwrap();
        }
    }
    let unknown = Some(Outcome::Unknown);
    assert_eq!(ends(&world, &done.id.unwrap()), [unknown, unknown]);
}

/// The sync says that it was about to start, so the earlier undo may not count any more.
#[test]
fn an_undo_whose_journal_is_gone_is_unknown_and_an_earlier_one_does_not_count() {
    let world = one();
    let (_, done) = sync(&world);
    let first = undo(&world, &done.id).1;
    let back = undo(&world, &first.id).1;
    assert_eq!(
        versions(&world),
        [Some("1.0.0".into()), Some("1.0.0".into())]
    );
    let id = done.id.unwrap();
    assert_eq!(ends(&world, &id), [None, None]);
    for skill in &back.computers[0].skills {
        let run = skill.run.as_ref().unwrap();
        fs::remove_dir_all(world.root().join(format!("runs/{run}"))).unwrap();
    }
    assert_eq!(ends(&world, &id), [Some(Outcome::Unknown); 2]);
}

#[test]
fn a_later_sync_is_named_and_the_rest_can_be_undone() {
    let world = one();
    let first = sync(&world).1.id.unwrap();
    let all = review(&world, &first);
    fs::write(world.path("src/other/SKILL.md"), "newer").unwrap();
    let later = sync(&world).1.id.unwrap();
    is_outdated(&world, &all);

    let shown = review(&world, &first);
    assert_eq!(shown.undo_first, std::slice::from_ref(&later));
    let runs = &shown.computers[0].runs;
    assert_eq!(seen(&shown.computers[0]), [Seen::Refused, Seen::Planned]);
    assert_eq!(
        runs[0].reason.as_ref().unwrap().code,
        ErrorCode::OutdatedPlan
    );
    let line = format!(
        "First undo the later sync: fleet rollback {}",
        &later.as_str()[..8]
    );
    assert!(shown.question.as_ref().unwrap().contains(&line));
    let (exit, done) = read(&confirm(&world, &shown));
    assert_eq!((exit, outcomes(&done)), (Some(5), vec![Changed, Refused]));
    assert_eq!(done.undo_first, [later]);
    assert!(world.skill("other").exists() && !world.skill("format-note").exists());
    assert_eq!(ends(&world, &first), [Some(Changed), None]);
}

#[test]
fn nobody_can_say_yes_to_what_an_unfinished_run_hides() {
    let world = one();
    let id = sync(&world).1.id.unwrap();
    world.pin_alone("2.0.0");
    let plan = world.planned();
    claimed(&world, &plan);
    let shown = review(&world, &id);
    let desk = &shown.computers[0];
    assert_eq!(seen(desk), [Seen::Unknown; 2]);
    assert_eq!(desk.error.as_ref().unwrap().code, ErrorCode::UnsettledRun);
    assert_eq!((shown.question, shown.approval_code), (None, None));
}

/// Links and folders that Fleet did not make come back too, and the review says so.
#[test]
fn what_was_there_before_fleet_is_shown() {
    let world = one();
    symlink("own-skill", world.skill("format-note")).unwrap();
    terminal::same_folder(&world, "other");
    let taken = read(&world.fleet(&["sync", "--take-over", "--json"])).1;
    let shown = review(&world, &taken.id.unwrap());
    let then = shown.computers[0]
        .runs
        .iter()
        .map(|run| &run.changes[0].then);
    let kept = &taken.computers[0].skills[1].taken_over[0].to;
    let expected = [
        Thing::Kept { r#in: kept.clone() },
        Thing::Link {
            to: "own-skill".into(),
        },
    ];
    assert!(then.eq(&expected), "{shown:?}");

    // After the undo it is in its own place again.
    let back = read(&confirm(&world, &shown)).1;
    let question = review(&world, &back.id.unwrap()).question.unwrap();
    assert!(
        question.contains(": what you have there becomes "),
        "{question}"
    );
}

/// An earlier Fleet did not write down what it heard.
#[test]
fn what_nobody_wrote_down_is_unknown_until_somebody_asks() {
    let two = two();
    let desk = &two.desk;
    let (_, done) = sync(desk);
    let id = done.id.clone().unwrap();
    let back = undo(desk, &done.id).1;
    fs::remove_dir_all(desk.root().join("ended")).unwrap();
    let unknown = Some(Outcome::Unknown);
    let mut found = ends(desk, &id);
    found.sort_by_key(|end| *end == unknown);
    assert_eq!(found, [Some(Changed), Some(Changed), unknown, unknown]);
    let text = stdout(&desk.fleet(&["syncs"]));
    let line = "for codex on laptop, nobody here knows if it was undone\n";
    assert_eq!(text.matches(line).count(), 2, "{text}");
    for skill in &back.computers[1].skills {
        let run = skill.run.as_ref().unwrap();
        assert_eq!(
            desk.fleet(&["reconcile", run.as_str()]).status.code(),
            Some(0)
        );
    }
    assert_eq!(ends(desk, &id), [Some(Changed); 4]);
}

#[test]
fn options_that_make_no_sense_change_nothing() {
    let world = one();
    let id = sync(&world).1.id.unwrap();
    let before = all_of(&world);
    for more in [
        &["--review", "--yes", "1a2b3c4d"][..],
        &["--yes"],
        &["--yes", "yes"],
        &["--yes", "1a2b3c4d", "--yes", "1a2b3c4d"],
        &["--only", "desk/codex/example/other"],
        &["another"],
    ] {
        let args = [&["rollback", id.as_str()], more].concat();
        assert_eq!(world.error(&args), (ErrorCode::Usage, Some(2)), "{more:?}");
    }
    let args = ["rollback", id.as_str(), "--yes", "1a2b3c4d"];
    assert_eq!(world.error(&args), (ErrorCode::NotApproved, Some(4)));
    assert_eq!(all_of(&world), before);

    // A person can look too, and gets the command for the yes.
    let text = stdout(&world.fleet(&["rollback", id.as_str(), "--review"]));
    let code = review(&world, &id).approval_code.unwrap();
    let end = format!(
        "To undo this: fleet rollback {} --yes {code}\n",
        &id.as_str()[..8]
    );
    assert!(text.ends_with(&end), "{text}");
}

#[test]
fn clients_can_rely_on_this_review() {
    let promised = include_bytes!("../client/rollback-review.json");
    let json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
    let all: Review = decode(promised).unwrap();
    assert_eq!(
        json(&fleet::contract::encode(&all).unwrap()),
        json(promised)
    );
    // An answer of a Fleet that did not say what became of each run.
    let older = include_str!("../client/syncs.json");
    let mut older: serde_json::Value = serde_json::from_str(older).unwrap();
    older["version"]["minor"] = 0.into();
    for sync in older["data"]["syncs"].as_array_mut().unwrap() {
        for run in sync["runs"].as_array_mut().unwrap() {
            run.as_object_mut().unwrap().remove("undo");
        }
    }
    let older: Syncs = decode(older.to_string().as_bytes()).unwrap();
    assert!(
        older
            .syncs
            .iter()
            .flat_map(|s| &s.runs)
            .all(|r| r.undo.is_none())
    );
}

/// Kills an undo with a yes at every step. The same command then does the work if nothing
/// had begun, and otherwise nothing. A new review always leads to the end.
#[cfg(feature = "crash-test")]
#[test]
fn crash_test_of_a_yes_that_is_given_again() {
    fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
    let start = || {
        let world = one();
        let id = sync(&world).1.id.unwrap();
        let code = review(&world, &id).approval_code.unwrap();
        (world, id, code)
    };
    let (probe, id, code) = start();
    let args = ["rollback", id.as_str(), "--yes", &code, "--json"];
    let steps = pause_points(probe.command(&args), &probe.path(""));
    terminal::each(&steps, |&at| {
        let (world, id, code) = start();
        let args = ["rollback", id.as_str(), "--yes", &code, "--json"];
        let mut command = world.command(&args);
        command.env("FLEET_CRASH_AT", at.to_string());
        let out = command.env("FLEET_NO_FLUSH", "1").output().unwrap();
        assert!(!out.status.success(), "{at}: {out:?}");
        let has_begun = world.store().runs().unwrap().len() > 2;
        let was = world.untouched();
        let out = world.fleet(&args);
        match out.status.code() {
            Some(0) => assert!(!has_begun, "{at}: {out:?}"),
            exit => assert_eq!((exit, world.untouched()), (Some(4), was), "{at}: {out:?}"),
        }
        if let Some(run) = world.store().unsettled_run().unwrap() {
            world.fleet(&["reconcile", run.as_str()]);
        }
        let shown = review(&world, &id);
        if shown.approval_code.is_some() {
            assert_eq!(read(&confirm(&world, &shown)).0, Some(0), "{at}");
        }
        assert_eq!(versions(&world), [None, None], "{at}");
        assert_eq!(ends(&world, &id), [Some(Changed); 2], "{at}");
    });
    assert!(steps.len() > 10, "{steps:?}");
}
