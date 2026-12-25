mod support;

use std::fs;
use std::io::Read;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use fleet::error::{Error, ErrorCode};
use fleet::model::{
    Actor, ActorKind, ChangeState, Digest, Direction, Event, History, InstanceId, LeftAlone,
    Prepared, Run, RunId, RunState, StateChange, Step, Target,
};
use fleet::store::{Journal, STORE_LOCK, Store};
use support::{code, empty_store, snapshot};

const RACES: u8 = 30;

fn id(n: u8) -> RunId {
    RunId::from_random([n; 16])
}

fn run(n: u8, actor: &str) -> Run {
    Run {
        id: id(n),
        plan: Digest::of(b"plan"),
        owner: "alice".parse().unwrap(),
        target: Target {
            id: "desk".parse().unwrap(),
            instance: InstanceId::from_random([1; 16]),
        },
        actor: Actor {
            kind: ActorKind::Human,
            id: actor.parse().unwrap(),
        },
        state: RunState::Authorized,
        changed_at_ms: 100,
    }
}

fn state(state: RunState) -> Event {
    Event::State(StateChange::to(state))
}

/// For this many changes. The first replaces a link of run 9.
fn prepared(changes: usize) -> Event {
    let mut previous = vec![None; changes];
    previous[0] = Some(id(9));
    Event::State(StateChange {
        prepared: Some(Prepared { previous }),
        ..StateChange::to(RunState::Prepared)
    })
}

fn step(change: u32, direction: Direction) -> [Event; 2] {
    let step = Step { change, direction };
    [Event::Intent(step), Event::Done(step)]
}

/// The change is made and the run succeeds.
fn success() -> Vec<Event> {
    let mut events = vec![prepared(1), state(RunState::Switching)];
    events.extend(step(1, Direction::Forward));
    events.extend([state(RunState::Verifying), state(RunState::Committed)]);
    events
}

/// The second change stops halfway, and both are undone.
fn undone() -> Vec<Event> {
    let mut events = success();
    events.truncate(4);
    events[0] = prepared(2);
    events.push(step(2, Direction::Forward)[0].clone());
    events.extend(step(2, Direction::Back));
    events.extend(step(1, Direction::Back));
    events.push(state(RunState::RolledBack));
    events
}

fn never_started() -> Vec<Event> {
    vec![state(RunState::Abandoned)]
}

fn events_of(job: &str) -> Vec<Event> {
    match job {
        "success" => success(),
        "undone" => undone(),
        "never started" => never_started(),
        _ => panic!("unknown job {job}"),
    }
}

fn start<'a>(store: &'a Store, lock: &'a fleet::store::Lock, n: u8) -> Journal<'a> {
    Journal::start(store, lock, run(n, "alice")).unwrap()
}

fn perform(store: &Store, n: u8, events: Vec<Event>) {
    let lock = store.lock(STORE_LOCK).unwrap();
    let mut journal = start(store, &lock, n);
    for event in events {
        journal.append(event, 200).unwrap();
    }
}

fn open_file(n: u8) -> Vec<u8> {
    let id = id(n);
    format!(
        r#"{{"data":{{"run":"{id}"}},"schema":"fleet.open-run","version":{{"major":1,"minor":0}}}}"#
    )
    .into_bytes()
}

fn read(store: &Store, n: u8) -> History {
    store.read_run(&id(n)).unwrap().expect("a journal")
}

#[test]
fn other_process() {
    let Some((job, store)) = support::job() else {
        return;
    };
    match job.as_str() {
        "same run" => {
            support::ready();
            let me = format!("p{}", std::process::id());
            for n in 0..RACES {
                let lock = store.lock(STORE_LOCK).unwrap();
                match Journal::start(&store, &lock, run(n, &me)) {
                    Ok(mut journal) => {
                        journal.append(state(RunState::Abandoned), 200).unwrap();
                        println!("\nwon {n}");
                    }
                    Err(e) => assert_eq!(e.code, ErrorCode::RunExists, "{e}"),
                }
            }
        }
        "other run" => {
            support::ready();
            let run = Run {
                id: RunId::from_random(u128::from(std::process::id()).to_be_bytes()),
                ..run(0, "alice")
            };
            let lock = store.lock(STORE_LOCK).unwrap();
            match Journal::start(&store, &lock, run.clone()) {
                Ok(_) => println!("\nwon {}", run.id),
                Err(e) => println!("\nrefused {} {e}", e.code),
            }
        }
        "resume" => {
            let lock = store.lock(STORE_LOCK).unwrap();
            Journal::resume(&store, &lock, &id(1)).unwrap();
        }
        // For the interruptions. It says how far it certainly came.
        _ => {
            let lock = store.lock(STORE_LOCK).unwrap();
            let mut journal = Journal::start(&store, &lock, run(1, "alice")).unwrap();
            println!("\nwritten 1");
            for (i, event) in events_of(&job).into_iter().enumerate() {
                if let Err(e) = journal.append(event, 200) {
                    // Also after an error, what it believes is what is there.
                    assert_eq!(*journal.history(), read(&store, 1));
                    panic!("{e:?}");
                }
                println!("\nwritten {}", i + 2);
            }
        }
    }
}

#[test]
fn a_finished_run_can_be_read_back_and_makes_room_for_the_next() {
    let (_scratch, _, store) = empty_store();
    assert!(store.read_run(&id(1)).unwrap().is_none());
    {
        let lock = store.lock(STORE_LOCK).unwrap();
        let mut journal = start(&store, &lock, 1);
        assert_eq!(store.unsettled_run().unwrap(), Some(id(1)));
        for event in success() {
            assert_eq!(store.unsettled_run().unwrap(), Some(id(1)));
            journal.append(event, 200).unwrap();
            assert_eq!(*journal.history(), read(&store, 1));
        }
        assert_eq!(store.read("open.json").unwrap(), None);
    }
    let history = read(&store, 1);
    assert_eq!(history.run().state, RunState::Committed);
    assert_eq!(history.run().changed_at_ms, 200);
    assert_eq!(history.changes(), [ChangeState::Done]);
    assert_eq!(store.unsettled_run().unwrap(), None);
    perform(&store, 2, undone());
    assert_eq!(read(&store, 2).changes(), [ChangeState::Undone; 2]);
}

/// Later versions of Fleet have to read these files.
#[test]
fn the_files_keep_their_form() {
    let (_scratch, _, store) = empty_store();
    let lock = store.lock(STORE_LOCK).unwrap();
    let mut journal = start(&store, &lock, 1);
    let text = |path: &str| String::from_utf8(store.read(path).unwrap().unwrap()).unwrap();
    let id = "01".repeat(16);
    assert_eq!(text("open.json").as_bytes(), open_file(1));
    let record = |number: u32, at_ms: u32, event: &str| {
        let expected = format!(
            r#"{{"data":{{"at_ms":{at_ms},"event":{event},"number":{number},"run":"{id}"}},"schema":"fleet.run-record","version":{{"major":1,"minor":0}}}}"#
        );
        assert_eq!(text(&format!("runs/{id}/{number:06}.json")), expected);
    };
    let plan = Digest::of(b"plan");
    record(
        1,
        100,
        &format!(
            r#"{{"started":{{"actor":{{"id":"alice","kind":"human"}},"changed_at_ms":100,"id":"{id}","owner":"alice","plan":"{plan}","state":"authorized","target":{{"id":"desk","instance":"{id}"}}}}}}"#
        ),
    );
    for event in success().into_iter().take(4) {
        journal.append(event, 200).unwrap();
    }
    let empty = r#"{"omitted":0,"paths":[]}"#;
    record(
        2,
        200,
        &format!(
            r#"{{"state":{{"left_alone":{empty},"prepared":{{"previous":["{}"]}},"reason":null,"state":"prepared"}}}}"#,
            self::id(9)
        ),
    );
    record(4, 200, r#"{"intent":{"change":1,"direction":"forward"}}"#);
    record(5, 200, r#"{"done":{"change":1,"direction":"forward"}}"#);
    journal
        .append(
            Event::State(StateChange {
                reason: Some(Error::new(ErrorCode::Busy, "why")),
                left_alone: LeftAlone::new(["/Users/example/a".to_owned()]),
                ..StateChange::to(RunState::Conflict)
            }),
            300,
        )
        .unwrap();
    record(
        6,
        300,
        r#"{"state":{"left_alone":{"omitted":0,"paths":["/Users/example/a"]},"prepared":null,"reason":{"code":"busy","message":"why"},"state":"conflict"}}"#,
    );
}

#[test]
fn a_run_starts_only_once() {
    let (_scratch, root, store) = empty_store();
    perform(&store, 1, never_started());
    let before = snapshot(&root);
    let lock = store.lock(STORE_LOCK).unwrap();
    let again = Journal::start(&store, &lock, run(1, "bob"));
    assert_eq!(code(again), ErrorCode::RunExists);
    assert_eq!(snapshot(&root), before);

    // The same answer while it is open, and when its journal is damaged.
    let mut journal = start(&store, &lock, 2);
    let again = Journal::start(&store, &lock, run(2, "alice"));
    assert_eq!(code(again), ErrorCode::RunExists);
    journal.append(prepared(1), 200).unwrap();
    fs::remove_file(root.join(format!("runs/{}/000001.json", id(2)))).unwrap();
    let again = Journal::start(&store, &lock, run(2, "alice"));
    assert_eq!(code(again), ErrorCode::RunExists);
}

#[test]
fn a_second_run_waits_until_the_first_is_settled() {
    let (_scratch, root, store) = empty_store();
    let lock = store.lock(STORE_LOCK).unwrap();
    let mut first = start(&store, &lock, 1);
    let refused = || {
        let before = snapshot(&root);
        let error = Journal::start(&store, &lock, run(2, "alice"))
            .err()
            .unwrap();
        assert_eq!(error.code, ErrorCode::UnsettledRun);
        assert!(error.to_string().contains(id(1).as_str()), "{error}");
        assert_eq!(snapshot(&root), before);
    };
    refused();
    for event in undone() {
        refused();
        first.append(event, 200).unwrap();
    }
    start(&store, &lock, 2);
}

#[test]
fn only_an_open_run_that_is_settled_or_was_never_claimed_is_forgotten() {
    let (_scratch, root, store) = empty_store();
    let open = root.join("open.json");
    let lock = store.lock(STORE_LOCK).unwrap();
    let mut journal = start(&store, &lock, 1);
    let names_one = fs::read(&open).unwrap();
    journal.append(state(RunState::Abandoned), 200).unwrap();
    assert!(!open.exists());

    // Left by a process that was killed after its final record.
    fs::write(&open, &names_one).unwrap();
    assert_eq!(store.unsettled_run().unwrap(), None);
    start(&store, &lock, 2);

    // Left by one that was killed before its claim.
    fs::remove_dir_all(root.join("runs")).unwrap();
    assert_eq!(store.unsettled_run().unwrap(), None);
    start(&store, &lock, 3);

    // A journal that cannot be read may belong to a run that changed something.
    fs::write(root.join(format!("runs/{}/000001.json", id(3))), "{").unwrap();
    assert_eq!(store.unsettled_run().unwrap(), Some(id(3)));
    assert_eq!(
        code(Journal::start(&store, &lock, run(4, "alice"))),
        ErrorCode::UnsettledRun
    );
    fs::write(&open, "{").unwrap();
    assert_eq!(code(store.unsettled_run()), ErrorCode::DamagedJournal);
    assert_eq!(
        code(Journal::start(&store, &lock, run(4, "alice"))),
        ErrorCode::DamagedJournal
    );
    assert_eq!(fs::read(&open).unwrap(), b"{");
}

#[test]
fn an_unsettled_run_gets_its_name_back_before_it_continues() {
    let (_scratch, root, store) = empty_store();
    let open = root.join("open.json");
    let lock = store.lock(STORE_LOCK).unwrap();
    drop(start(&store, &lock, 1));
    fs::remove_file(&open).unwrap();
    let mut first = Journal::resume(&store, &lock, &id(1)).unwrap();
    assert_eq!(fs::read(&open).unwrap(), open_file(1));

    // Two runs can only be open if somebody removed the name.
    fs::remove_file(&open).unwrap();
    drop(start(&store, &lock, 2));
    let error = Journal::resume(&store, &lock, &id(1)).err().unwrap();
    assert_eq!(error.code, ErrorCode::UnsettledRun);
    assert!(error.to_string().contains(id(2).as_str()), "{error}");
    assert_eq!(fs::read(&open).unwrap(), open_file(2));

    // A settled run can be opened at any time and changes nothing.
    first.append(state(RunState::Abandoned), 200).unwrap();
    assert_eq!(fs::read(&open).unwrap(), open_file(2), "not its own name");
    for name in [Some(open_file(2)), None] {
        match &name {
            Some(bytes) => fs::write(&open, bytes).unwrap(),
            None => fs::remove_file(&open).unwrap(),
        }
        Journal::resume(&store, &lock, &id(1)).unwrap();
        assert_eq!(fs::read(&open).ok(), name);
    }
}

#[test]
fn the_records_of_another_run_do_not_settle_this_one() {
    let (_scratch, root, store) = empty_store();
    perform(&store, 1, never_started());
    let lock = store.lock(STORE_LOCK).unwrap();
    drop(start(&store, &lock, 2));
    let folder = |n| root.join(format!("runs/{}", id(n)));
    for name in ["000001.json", "000002.json"] {
        fs::copy(folder(1).join(name), folder(2).join(name)).unwrap();
    }
    let broken = *store.read_run(&id(2)).unwrap_err();
    assert_eq!((broken.number, broken.before), (1, None));
    assert_eq!(broken.error.code, ErrorCode::DamagedJournal);
    assert_eq!(store.unsettled_run().unwrap(), Some(id(2)));
    let other = Journal::start(&store, &lock, run(3, "alice"));
    assert_eq!(code(other), ErrorCode::UnsettledRun);
}

#[test]
fn writing_needs_the_right_lock() {
    let (_scratch, _, store) = empty_store();
    let (_other_scratch, _, other) = empty_store();
    for lock in [
        store.lock("another").unwrap(),
        other.lock(STORE_LOCK).unwrap(),
    ] {
        for result in [
            Journal::start(&store, &lock, run(1, "alice")),
            Journal::resume(&store, &lock, &id(1)),
        ] {
            assert_eq!(code(result), ErrorCode::Internal);
        }
    }
    assert!(store.list("runs").unwrap().is_empty());
}

#[test]
fn an_event_that_cannot_follow_leaves_no_trace() {
    let (_scratch, root, store) = empty_store();
    let lock = store.lock(STORE_LOCK).unwrap();
    let mut authorized = run(1, "alice");
    authorized.state = RunState::Prepared;
    let result = Journal::start(&store, &lock, authorized);
    assert_eq!(code(result), ErrorCode::InvalidTransition);
    assert!(!root.join("open.json").exists());

    let mut journal = start(&store, &lock, 1);
    let before = snapshot(&root);
    for event in [state(RunState::Committed), Event::Started(run(1, "alice"))] {
        let result = journal.append(event, 200);
        assert_eq!(code(result), ErrorCode::InvalidTransition);
    }
    assert_eq!(snapshot(&root), before);
    journal.append(prepared(1), 200).unwrap();
}

/// Nobody should write without the lock. If it happens anyway, the journal
/// keeps the first record and never holds a mix.
#[test]
fn a_record_that_somebody_else_wrote_is_not_replaced() {
    let (_scratch, root, store) = empty_store();
    let lock = store.lock(STORE_LOCK).unwrap();
    let mut journal = start(&store, &lock, 1);
    let mut intruder = Journal::resume(&store, &lock, &id(1)).unwrap();
    intruder.append(state(RunState::Abandoned), 300).unwrap();
    let before = snapshot(&root);
    for _ in 0..2 {
        let result = journal.append(prepared(1), 200);
        assert_eq!(code(result), ErrorCode::AlreadyExists);
        assert_eq!(journal.history().run().state, RunState::Authorized);
    }
    assert_eq!(snapshot(&root), before);
    assert_eq!(read(&store, 1).run().state, RunState::Abandoned);
}

#[test]
fn a_record_that_cannot_be_right_is_named_and_the_ones_before_it_are_given() {
    type Damage = fn(&Path);
    /// Copies a record to a place where it does not belong.
    fn copy(folder: &Path, from: &str, to: &str) {
        fs::copy(folder.join(from), folder.join(to)).unwrap();
    }
    fn edit(folder: &Path, name: &str, from: &str, to: &str) {
        let text = fs::read_to_string(folder.join(name)).unwrap();
        assert!(text.contains(from), "{text}");
        fs::write(folder.join(name), text.replace(from, to)).unwrap();
    }
    let damaged = ErrorCode::DamagedJournal;
    let cases: [(Damage, u32, ErrorCode); 16] = [
        (
            |f| fs::remove_file(f.join("000001.json")).unwrap(),
            1,
            damaged,
        ),
        (
            |f| fs::remove_file(f.join("000004.json")).unwrap(),
            4,
            damaged,
        ),
        (
            |f| fs::write(f.join("000005.json"), "").unwrap(),
            5,
            damaged,
        ),
        (
            |f| {
                let bytes = fs::read(f.join("000003.json")).unwrap();
                fs::write(f.join("000003.json"), &bytes[..bytes.len() - 1]).unwrap();
            },
            3,
            damaged,
        ),
        // A record that was written, but at another moment.
        (|f| copy(f, "000004.json", "000005.json"), 5, damaged),
        (|f| copy(f, "000001.json", "000002.json"), 2, damaged),
        (|f| copy(f, "000002.json", "000008.json"), 8, damaged),
        (
            |f| edit(f, "000006.json", &"01".repeat(16), &"02".repeat(16)),
            6,
            damaged,
        ),
        (
            |f| edit(f, "000004.json", "\"change\":1", "\"change\":2"),
            4,
            damaged,
        ),
        (
            |f| edit(f, "000007.json", "committed", "abandoned"),
            7,
            damaged,
        ),
        (
            |f| edit(f, "000006.json", "null", "null,\"extra\":1"),
            6,
            damaged,
        ),
        (
            |f| edit(f, "000001.json", "authorized", "prepared"),
            1,
            damaged,
        ),
        // Even though the link leads to the right record.
        (
            |f| {
                fs::rename(f.join("000003.json"), f.join("copy")).unwrap();
                symlink(f.join("copy"), f.join("000003.json")).unwrap();
            },
            3,
            damaged,
        ),
        (
            |f| {
                fs::remove_file(f.join("000003.json")).unwrap();
                fs::create_dir(f.join("000003.json")).unwrap();
            },
            3,
            damaged,
        ),
        // It may be fine and only out of reach for now.
        (
            |f| {
                fs::set_permissions(f.join("000003.json"), fs::Permissions::from_mode(0o000))
                    .unwrap()
            },
            3,
            ErrorCode::Internal,
        ),
        // Written by a later version of Fleet: not damaged, but not usable.
        (
            |f| edit(f, "000002.json", "\"major\":1", "\"major\":2"),
            2,
            ErrorCode::UnsupportedVersion,
        ),
    ];
    for (i, (damage, number, expected)) in cases.into_iter().enumerate() {
        let (_scratch, root, store) = empty_store();
        perform(&store, 1, success());
        damage(&root.join(format!("runs/{}", id(1))));

        let broken = *store.read_run(&id(1)).unwrap_err();
        assert_eq!(broken.number, number, "case {i}: {}", broken.error);
        assert_eq!(broken.error.code, expected, "case {i}");
        let text = broken.error.to_string();
        assert!(text.contains(&format!("{number:06}")), "{text}");

        let mut before = expected_histories(success());
        before.truncate(number as usize - 1);
        assert_eq!(broken.before, before.pop(), "case {i}");

        let lock = store.lock(STORE_LOCK).unwrap();
        let resumed = Journal::resume(&store, &lock, &id(1));
        assert_eq!(code(resumed), expected, "case {i}");
    }
}

/// What a journal says after its first record, after its second, and so on.
fn expected_histories(events: Vec<Event>) -> Vec<History> {
    let first = fleet::model::Record {
        number: 1,
        run: id(1),
        at_ms: 100,
        event: Event::Started(run(1, "alice")),
    };
    let mut all = vec![History::new(first).unwrap()];
    for event in events {
        let mut next = all.last().unwrap().clone();
        next.add(next.next(event, 200)).unwrap();
        all.push(next);
    }
    all
}

#[test]
fn files_that_are_no_records_are_ignored() {
    let (_scratch, root, store) = empty_store();
    perform(&store, 1, success());
    let before = read(&store, 1);
    let folder = root.join(format!("runs/{}", id(1)));
    for name in [
        ".tmp-1-0",
        ".DS_Store",
        "000010 copy.json",
        "notes",
        "10.json",
    ] {
        fs::write(folder.join(name), "{").unwrap();
    }
    fs::write(root.join("runs/notes"), "").unwrap();
    assert_eq!(read(&store, 1), before);
    assert_eq!(store.runs().unwrap(), [id(1)]);
}

#[test]
fn a_run_is_found_by_the_start_of_its_id() {
    let (_scratch, root, store) = empty_store();
    assert!(store.runs().unwrap().is_empty());
    let ids: Vec<RunId> = ["aaaa1", "aaaa2", "bbbb1"]
        .iter()
        .map(|start| format!("{start:0<32}").parse().unwrap())
        .collect();
    let lock = store.lock(STORE_LOCK).unwrap();
    for id in &ids {
        let run = Run {
            id: id.clone(),
            ..run(1, "alice")
        };
        let mut journal = Journal::start(&store, &lock, run).unwrap();
        journal.append(state(RunState::Abandoned), 200).unwrap();
    }
    // Left by a process that was killed before its claim.
    fs::create_dir(root.join("runs").join(format!("{:0<32}", "bbbb2"))).unwrap();

    assert_eq!(store.runs().unwrap(), ids);
    assert_eq!(store.find_run("aaaa2").unwrap(), ids[1]);
    assert_eq!(store.find_run(ids[0].as_str()).unwrap(), ids[0]);
    assert_eq!(store.find_run("bbbb").unwrap(), ids[2]);
    // A plan that was not carried out yet, and one that was.
    let planned: RunId = format!("{:0<32}", "cccc").parse().unwrap();
    for id in [&planned, &ids[2]] {
        store.create(&format!("plans/{id}.json"), b"{}").unwrap();
    }
    assert_eq!(store.find_run("cccc").unwrap(), planned);
    assert_eq!(store.find_run("bbbb").unwrap(), ids[2]);
    let error = store.find_run("aaaa").unwrap_err();
    assert_eq!(error.code, ErrorCode::AmbiguousRun);
    assert!(error.to_string().contains(ids[1].as_str()), "{error}");
    let longer = format!("{}0", ids[0]);
    for unknown in ["dddd", "AAAA", "aaaa3", "../..", &longer] {
        assert_eq!(code(store.find_run(unknown)), ErrorCode::UnknownRun);
    }
    for short in ["", "aaa", "bbb"] {
        assert_eq!(code(store.find_run(short)), ErrorCode::InvalidValue);
    }
    let missing = Journal::resume(&store, &lock, &id(9));
    assert_eq!(code(missing), ErrorCode::UnknownRun);
}

#[test]
fn reading_works_while_another_process_writes() {
    let (_scratch, root, store) = empty_store();
    let expected = expected_histories(success());
    let done = AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            for _ in 0..15 {
                perform(&store, 1, success());
                // Moved away in one step, so a reader sees all of it or nothing.
                let old = root.join("old");
                let _ = fs::remove_dir_all(&old);
                fs::rename(root.join("runs"), old).unwrap();
            }
            done.store(true, Ordering::Release);
        });
        let mut seen = 0;
        while !done.load(Ordering::Acquire) {
            match store.read_run(&id(1)) {
                Ok(None) => {}
                Ok(Some(history)) => {
                    assert!(expected.contains(&history), "{history:?}");
                    seen += 1;
                }
                // Only because the test moves the folder while it is read.
                Err(broken) => assert!(broken.error.to_string().contains("missing"), "{broken:?}"),
            }
        }
        assert!(seen > 0);
    });
}

#[test]
fn of_two_processes_exactly_one_starts_each_run() {
    let (_scratch, root, store) = empty_store();
    let mut racers = [
        support::start("same run", &root),
        support::start("same run", &root),
    ];
    for (child, _) in &mut racers {
        drop(child.stdin.take());
    }
    let mut winners = vec![None; RACES as usize];
    for (mut child, mut out) in racers {
        let mut text = String::new();
        out.read_to_string(&mut text).unwrap();
        assert!(child.wait().unwrap().success(), "{text}");
        for n in text.lines().filter_map(|line| line.strip_prefix("won ")) {
            let winner = &mut winners[n.parse::<usize>().unwrap()];
            assert_eq!(winner.replace(format!("p{}", child.id())), None);
        }
    }
    for (n, winner) in winners.into_iter().enumerate() {
        let history = read(&store, n as u8);
        assert_eq!(history.run().actor.id.as_str(), winner.expect("one wins"));
        assert_eq!(history.run().state, RunState::Abandoned);
    }
}

#[test]
fn of_two_processes_with_different_runs_the_second_hears_about_the_first() {
    for _ in 0..10 {
        let (_scratch, root, store) = empty_store();
        let mut racers = [
            support::start("other run", &root),
            support::start("other run", &root),
        ];
        for (child, _) in &mut racers {
            drop(child.stdin.take());
        }
        let mut text = String::new();
        for (mut child, mut out) in racers {
            out.read_to_string(&mut text).unwrap();
            assert!(child.wait().unwrap().success(), "{text}");
        }
        let started = store.runs().unwrap();
        assert_eq!(started.len(), 1);
        let winner = &started[0];
        assert!(text.contains(&format!("won {winner}\n")), "{text}");
        let refusal = format!("refused unsettled-run run {winner} ");
        assert!(text.contains(&refusal), "{text}");
    }
}

/// Whatever moment a process is stopped at, its journal holds what it said was
/// written, at most one record more, and another process can go on from there.
#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    fn interrupt(job: &str, kills: usize, flushes: usize) {
        let expected = expected_histories(events_of(job));
        support::interrupt_at_every_point(
            job,
            kills,
            flushes,
            1,
            // A leftover of an earlier run, so that cleaning up is interrupted too.
            |store| {
                perform(store, 9, never_started());
                store.create("open.json", &open_file(9)).unwrap();
            },
            |_, store, out| {
                let written = out.lines().filter(|l| l.starts_with("written ")).count();
                let history = store.read_run(&id(1)).unwrap();
                let there = history.as_ref().map_or(0, |history| {
                    1 + expected.iter().position(|h| h == history).unwrap()
                });
                assert!(
                    there == written || there == written + 1,
                    "{written} {there}"
                );
                let settled = there == 0 || there == expected.len();
                let unsettled = store.unsettled_run().unwrap();
                assert_eq!(unsettled, (!settled).then(|| id(1)));

                // The next process finishes the run, or starts it if it never did.
                let lock = store.try_lock(STORE_LOCK).unwrap();
                let mut journal = match there {
                    0 => start(store, &lock, 1),
                    _ => {
                        if !settled {
                            let other = Journal::start(store, &lock, run(2, "alice"));
                            assert_eq!(code(other), ErrorCode::UnsettledRun);
                        }
                        Journal::resume(store, &lock, &id(1)).unwrap()
                    }
                };
                for event in events_of(job).into_iter().skip(there.max(1) - 1) {
                    journal.append(event, 200).unwrap();
                }
                assert_eq!(Some(&read(store, 1)), expected.last());
                start(store, &lock, 2);
            },
        );
    }

    #[test]
    fn an_interrupted_run_can_be_continued_and_committed() {
        interrupt("success", 50, 27);
    }

    #[test]
    fn an_interrupted_undo_can_be_continued() {
        interrupt("undone", 60, 39);
    }

    /// A run that will never start is claimed and closed at once.
    #[test]
    fn an_interrupted_claim_that_nothing_happened_can_be_finished() {
        interrupt("never started", 20, 12);
    }

    /// The process before it can have been killed before its last flush, and the
    /// name of the open run can be another one that is settled.
    #[test]
    fn a_run_is_only_continued_when_what_was_written_is_durable() {
        support::interrupt_at_every_point(
            "resume",
            5,
            5,
            0,
            |store| {
                perform(store, 9, never_started());
                drop(start(store, &store.lock(STORE_LOCK).unwrap(), 1));
                store.replace("open.json", &open_file(9)).unwrap();
            },
            |_, store, _| {
                let lock = store.lock(STORE_LOCK).unwrap();
                Journal::resume(store, &lock, &id(1)).unwrap();
                assert_eq!(store.unsettled_run().unwrap(), Some(id(1)));
            },
        );
    }
}
