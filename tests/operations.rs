//! What Fleet does besides installing skills: planned, approved, written down and
//! read back. These tests have hands of their own, for which a file stands for a
//! container that runs.

#[allow(dead_code)]
mod support;

use std::cell::Cell;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use fleet::contract::{Message, decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::model::*;
use fleet::operate::{After, Ask, Found, Hands, Ready, Tell, carry_out, propose, report, settle};
use fleet::operations::{Open, State, operations};
use fleet::store::Store;
use support::{code, empty_store};

const NOW: Millis = 1_767_225_600_000;

/// Containers are files in a folder next to the state folder. Each thing that is
/// done adds a line to a log.
struct Files {
    folder: PathBuf,
    /// Looking works, except after this many times.
    looks: Cell<u32>,
}

impl Files {
    fn new(root: &Path) -> Self {
        Self {
            folder: root.parent().unwrap().join("containers"),
            looks: Cell::new(u32::MAX),
        }
    }

    fn add(&self, name: &str) {
        fs::create_dir_all(&self.folder).unwrap();
        fs::write(self.folder.join(name), "").unwrap();
    }

    fn runs(&self, name: &str) -> bool {
        self.folder.join(name).exists()
    }

    fn log(&self) -> Vec<String> {
        let text = fs::read_to_string(self.folder.join("log")).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    fn look(&self, task: &Task) -> Result<bool, Error> {
        let Task::StopContainer(task) = task else {
            panic!()
        };
        let Some(left) = self.looks.get().checked_sub(1) else {
            return Err(Error::new(ErrorCode::TimedOut, "no answer"));
        };
        self.looks.set(left);
        Ok(self.runs(&task.name))
    }
}

impl Hands for Files {
    fn find(&self, wish: &Wish, _: &mut Ask<'_>) -> Result<Found, Error> {
        let Wish::StopContainers { containers } = wish else {
            panic!()
        };
        let mut found = Found::default();
        for name in containers {
            if self.runs(name) {
                found.steps.push(container(name));
            } else {
                let error = Error::new(ErrorCode::MissingFile, "there is no such container");
                let what = name.clone();
                found.refused.push(Refused { what, error });
            }
        }
        Ok(found)
    }

    fn check(&self, _: &RunId, task: &Task, _: &mut Tell<'_>) -> Result<Ready, Error> {
        let Task::StopContainer(container) = task else {
            panic!()
        };
        if container.name.starts_with("changed") {
            return Err(Error::new(ErrorCode::OutdatedPlan, "it is another one now"));
        }
        self.look(task).map(|runs| match runs {
            true => Ready::Yes,
            false => Ready::Already,
        })
    }

    fn carry_out(
        &self,
        run: &RunId,
        task: &Task,
        _: &mut Tell<'_>,
    ) -> Result<Option<String>, Error> {
        let Task::StopContainer(task) = task else {
            panic!()
        };
        let mut log = fs::File::options();
        let mut log = log
            .create(true)
            .append(true)
            .open(self.folder.join("log"))
            .unwrap();
        writeln!(log, "{run} {}", task.name).unwrap();
        if task.name.starts_with("slow") {
            return Err(Error::new(ErrorCode::TimedOut, "it takes long"));
        }
        if task.name.starts_with("stuck") {
            return Err(Error::new(ErrorCode::Internal, "it does not stop"));
        }
        fs::remove_file(self.folder.join(&task.name)).unwrap();
        Ok(None)
    }

    fn is_done(&self, _: &RunId, task: &Task, _: bool) -> Result<After, Error> {
        self.look(task).map(|runs| After::from(!runs))
    }
}

fn container(name: &str) -> Task {
    Task::StopContainer(ContainerTask {
        endpoint: "unix:///run/docker.sock".into(),
        engine: "engine".into(),
        id: format!(
            "{:064x}",
            name.bytes().fold(0u128, |id, b| id << 8 | u128::from(b))
        ),
        name: name.into(),
        image: "example/web:1".into(),
        is_removed: name.starts_with("temporary"),
        restart: "no".into(),
        patience_s: 10,
    })
}

fn wish(names: &[&str]) -> Wish {
    let containers = names.iter().map(|name| name.to_string()).collect();
    Wish::StopContainers { containers }
}

/// Runs all of these and plans to stop them.
fn planned(store: &Store, files: &Files, names: &[&str]) -> Operation {
    names.iter().for_each(|name| files.add(name));
    let proposal = propose(store, files, &wish(names), &|| NOW, &mut |_| Ok(())).unwrap();
    proposal.operation.unwrap()
}

fn approved(store: &Store, files: &Files, operation: &Operation) -> Result<OperationReport, Error> {
    let approval = Approval::confirmed(operation, NOW);
    carry_out(store, files, &approval, &|| NOW, &mut |_| ())
}

fn states(report: &OperationReport) -> Vec<StepState> {
    let steps = &report.course.as_ref().unwrap().steps;
    steps.iter().map(|step| step.state).collect()
}

/// Performs the job of this process, if another test started it.
#[test]
fn other_process() {
    let Some((job, store)) = support::job() else {
        return;
    };
    assert_eq!(job, "operate");
    let root = PathBuf::from(std::env::var_os("TEST_ROOT").unwrap());
    let files = Files::new(&root);
    ["one", "two"].iter().for_each(|name| files.add(name));
    let name = &store.list("operations/plans").unwrap()[0];
    let run = name.strip_suffix(".json").unwrap().parse().unwrap();
    let operation = report(&store, &run).unwrap().operation;
    let result = approved(&store, &files, &operation);
    // The code of the first error is not in one that says that it is unknown.
    if code_of(&result) == Some(ErrorCode::OutcomeUnknown) {
        eprintln!("reported: Internal");
    }
    assert_eq!(states(&result.unwrap()), [StepState::Done; 2]);
}

/// What `fleet operations` says about the operations of this computer.
fn listed(store: &Store) -> Vec<Open> {
    let all = operations(store, NOW).unwrap();
    assert!(all.older.is_empty() && all.omitted == 0);
    all.operations
}

fn edit<T: Message>(path: &Path, change: impl FnOnce(&mut T)) {
    let mut value: T = decode(&fs::read(path).unwrap()).unwrap();
    change(&mut value);
    fs::write(path, encode(&value).unwrap()).unwrap();
}

fn code_of<T>(result: &Result<T, Error>) -> Option<ErrorCode> {
    result.as_ref().err().map(|e| e.code)
}

#[test]
fn a_plan_changes_nothing_and_says_what_is_refused() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    files.add("web");
    let proposal = propose(
        &store,
        &files,
        &wish(&["web", "gone"]),
        &|| NOW,
        &mut |_| Ok(()),
    )
    .unwrap();
    assert_eq!(proposal.refused[0].what, "gone");
    let operation = proposal.operation.unwrap();
    assert_eq!(operation.body.steps, [container("web")]);
    assert!(files.runs("web") && files.log().is_empty());
    let known = report(&store, &operation.run).unwrap();
    assert_eq!((known.outcome, known.course), (Outcome::NotStarted, None));

    // Nothing to do is no plan.
    let before = store.list("operations/plans").unwrap();
    let nothing = propose(&store, &files, &wish(&["gone"]), &|| NOW, &mut |_| Ok(())).unwrap();
    assert_eq!((nothing.operation, nothing.refused.len()), (None, 1));
    assert_eq!(store.list("operations/plans").unwrap(), before);
}

#[test]
fn each_step_stands_alone_and_is_read_back() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let names = ["one", "changed", "stuck", "stopped", "last"];
    let operation = planned(&store, &files, &names);
    fs::remove_file(files.folder.join("stopped")).unwrap();
    let done = approved(&store, &files, &operation).unwrap();
    use StepState::*;
    assert_eq!(states(&done), [Done, Blocked, Unknown, Already, Done]);
    // What does not stop can still do so for a while.
    let later = NOW + container("stuck").goes_on_ms();
    let done = settle(&store, &files, &operation.run, &|| later).unwrap();
    assert_eq!(states(&done), [Done, Blocked, Failed, Already, Done]);
    assert_eq!(done.outcome, Outcome::Partly);
    assert_eq!(done.error().unwrap().code, ErrorCode::OutdatedPlan);
    let errors = &done.course.as_ref().unwrap().steps;
    assert_eq!(
        errors[2].error.as_ref().unwrap().to_string(),
        "it does not stop"
    );
    let run = &operation.run;
    let log = [
        format!("{run} one"),
        format!("{run} stuck"),
        format!("{run} last"),
    ];
    assert_eq!(files.log(), log);
    assert_eq!(report(&store, run).unwrap(), done);

    // Asking again only tells how it went, also if it is there again.
    files.add("one");
    assert_eq!(approved(&store, &files, &operation).unwrap(), done);
    assert_eq!(settle(&store, &files, run, &|| NOW).unwrap(), done);
    assert!(files.runs("one"));
    assert_eq!(files.log(), log);
}

#[test]
fn nothing_begins_without_a_fresh_approval_of_exactly_this() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let operation = planned(&store, &files, &["web", "temporary"]);
    let other = planned(&store, &files, &["other"]);
    let mut wrong = Approval::confirmed(&operation, NOW);
    wrong.operation = other.digest.clone();
    let late = NOW + OPERATION_MS;
    for (approval, now, expected) in [
        (
            Approval::new(&operation, NOW),
            NOW,
            ErrorCode::ApprovalRequired,
        ),
        (wrong, NOW, ErrorCode::NotPermitted),
        (
            Approval::confirmed(&operation, late),
            late,
            ErrorCode::ExpiredPlan,
        ),
    ] {
        let result = carry_out(&store, &files, &approval, &|| now, &mut |_| ());
        assert_eq!(code(result), expected);
    }
    let mut unknown = Approval::confirmed(&operation, NOW);
    unknown.run = RunId::from_random([9; 16]);
    let result = carry_out(&store, &files, &unknown, &|| NOW, &mut |_| ());
    assert_eq!(code(result), ErrorCode::UnknownRun);
    assert!(files.log().is_empty());
    let known = report(&store, &operation.run).unwrap();
    assert_eq!(known.outcome, Outcome::NotStarted);
}

#[test]
fn a_plan_that_was_edited_is_not_carried_out() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let operation = planned(&store, &files, &["web"]);
    files.add("other");
    let path = root.join(format!("operations/plans/{}.json", operation.run));
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace("\"web\"", "\"other\"")).unwrap();
    assert_eq!(
        code(approved(&store, &files, &operation)),
        ErrorCode::DamagedPlan
    );
    assert!(files.log().is_empty() && files.runs("other"));
}

#[test]
fn only_one_operation_goes_on_at_a_time_and_anybody_can_see_how_far_it_is() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let operation = planned(&store, &files, &["web"]);
    let lock = store.try_lock("operations").unwrap();
    assert_eq!(code(approved(&store, &files, &operation)), ErrorCode::Busy);
    let result = settle(&store, &files, &operation.run, &|| NOW);
    assert_eq!(code(result), ErrorCode::Busy);
    report(&store, &operation.run).unwrap();
    drop(lock);
    approved(&store, &files, &operation).unwrap();
}

/// The work was done or not, and nobody can look.
#[test]
fn what_cannot_be_read_back_is_unknown_and_not_done() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let operation = planned(&store, &files, &["web"]);
    files.looks.set(1);
    let done = approved(&store, &files, &operation).unwrap();
    assert_eq!(
        (done.outcome, states(&done)),
        (Outcome::Unknown, vec![StepState::Unknown])
    );
    assert_eq!(done.error().unwrap().code, ErrorCode::TimedOut);
    let open = listed(&store).remove(0);
    let state = open.steps[0].state;
    assert_eq!((open.run, open.state), (done.operation.run, State::Unknown));
    assert_eq!((open.at_ms, state), (Some(NOW), Some(StepState::Unknown)));
    // Later somebody can, and that changes no more than what is written down.
    files.looks.set(u32::MAX);
    let known = settle(&store, &files, &operation.run, &|| NOW).unwrap();
    assert_eq!((known.outcome, files.log().len()), (Outcome::Done, 1));
    assert_eq!(listed(&store), []);
}

/// Whatever went wrong first, also if nobody could look at that moment.
#[test]
fn what_failed_can_turn_out_to_be_done() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let operation = planned(&store, &files, &["stuck"]);
    files.looks.set(1);
    let done = approved(&store, &files, &operation).unwrap();
    assert_eq!(states(&done), [StepState::Unknown]);
    files.looks.set(u32::MAX);
    let later = NOW + container("stuck").goes_on_ms();
    let known = settle(&store, &files, &operation.run, &|| later).unwrap();
    assert_eq!(states(&known), [StepState::Failed]);
    assert_ne!(known.error().unwrap().code, ErrorCode::Interrupted);
    fs::remove_file(files.folder.join("stuck")).unwrap();
    let known = settle(&store, &files, &operation.run, &|| later).unwrap();
    assert_eq!((known.outcome, files.log().len()), (Outcome::Done, 1));
}

/// Docker can still be at it when nobody waits for it any more.
#[test]
fn what_can_still_go_on_has_not_failed_yet() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let [first, second] = [["slow-1"], ["slow-2"]].map(|names| planned(&store, &files, &names));
    for operation in [&first, &second] {
        let done = approved(&store, &files, operation).unwrap();
        assert_eq!(states(&done), [StepState::Unknown]);
        assert_eq!(done.error().unwrap().code, ErrorCode::TimedOut);
    }
    let later = |operation: &Operation, passed| {
        let known = settle(&store, &files, &operation.run, &|| NOW + passed);
        states(&known.unwrap())[0]
    };
    let most = container("slow").goes_on_ms();
    assert_eq!(later(&first, most / 2), StepState::Unknown);
    fs::remove_file(files.folder.join("slow-1")).unwrap();
    assert_eq!(later(&first, most), StepState::Done);
    assert_eq!(later(&second, most - 1), StepState::Unknown);
    assert_eq!(later(&second, most), StepState::Failed);
    let known = report(&store, &second.run).unwrap();
    assert_eq!(known.error().unwrap().code, ErrorCode::TimedOut);
    assert_eq!(later(&second, 2 * most), StepState::Failed);
    assert_eq!(report(&store, &second.run).unwrap(), known);
    // Later than anybody expected.
    fs::remove_file(files.folder.join("slow-2")).unwrap();
    assert_eq!(later(&second, 3 * most), StepState::Done);
}

#[test]
fn a_plan_that_was_taken_back_never_begins() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let operation = planned(&store, &files, &["web"]);
    let known = settle(&store, &files, &operation.run, &|| NOW).unwrap();
    assert_eq!(known.outcome, Outcome::NotDone);
    assert_eq!(known.error().unwrap().code, ErrorCode::Withdrawn);
    // An approval that was still on its way.
    assert_eq!(approved(&store, &files, &operation).unwrap(), known);
    assert!(files.runs("web") && files.log().is_empty());
}

/// The last operation was stopped halfway, and then its files were damaged.
#[test]
fn what_cannot_be_read_does_not_hold_up_the_next_and_is_never_told_as_not_begun() {
    for damaged in ["open.json", "plans", "courses"] {
        let (_scratch, root, store) = empty_store();
        let files = Files::new(&root);
        let first = planned(&store, &files, &["one"]);
        approved(&store, &files, &first).unwrap();
        let course = format!("operations/courses/{}.json", first.run);
        edit::<Course>(&root.join(&course), |course| {
            course.ended_at_ms = None;
            course.steps[0].state = StepState::Started;
        });
        let path = match damaged {
            "open.json" => root.join("operations/open.json"),
            folder => root.join(format!("operations/{folder}/{}.json", first.run)),
        };
        fs::write(path, "{}").unwrap();
        let next = planned(&store, &files, &["next"]);
        let done = approved(&store, &files, &next).unwrap();
        assert_eq!(done.outcome, Outcome::Done, "{damaged}");
        let unsettled = done.course.unwrap().unsettled.unwrap();
        let named = (damaged != "open.json").then(|| first.run.clone());
        assert_eq!(unsettled.run, named);
        assert_eq!(unsettled.error.code, ErrorCode::DamagedJournal);
        let again = approved(&store, &files, &first);
        match damaged {
            "open.json" => assert_eq!(again.unwrap().outcome, Outcome::Done),
            _ => assert_eq!(code(again), ErrorCode::OutcomeUnknown),
        }
        assert_eq!(files.log().len(), 2);
        if damaged != "open.json" {
            let [open] = &listed(&store)[..] else {
                panic!("{damaged}")
            };
            assert_eq!((&open.run, open.state), (&first.run, State::Unreadable));
            assert!(open.error.is_some() && open.steps.is_empty());
        }
    }
}

#[test]
fn only_what_began_and_has_no_known_end_is_listed() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let [one, two, done] =
        [["one"], ["two"], ["done"]].map(|names| planned(&store, &files, &names));
    planned(&store, &files, &["waits"]);
    for operation in [&one, &two, &done] {
        approved(&store, &files, operation).unwrap();
    }
    for (operation, at_ms) in [(&one, NOW), (&two, NOW + 1)] {
        let course = format!("operations/courses/{}.json", operation.run);
        edit::<Course>(&root.join(course), |course| {
            course.started_at_ms = at_ms;
            course.ended_at_ms = None;
            course.steps[0].state = StepState::Started;
        });
    }
    let before = support::snapshot(&root);
    let all = listed(&store);
    let runs: Vec<_> = all.iter().map(|open| (&open.run, open.state)).collect();
    // The newest first.
    assert_eq!(
        runs,
        [(&two.run, State::Unfinished), (&one.run, State::Unfinished)]
    );
    assert_eq!(all[0].steps[0].task, container("two"));
    // Without its plan nobody may think that it never began.
    fs::remove_file(root.join(format!("operations/plans/{}.json", one.run))).unwrap();
    assert_eq!(code(report(&store, &one.run)), ErrorCode::DamagedPlan);
    let open = listed(&store).remove(1);
    assert_eq!((open.run, open.state), (one.run.clone(), State::Unreadable));
    assert_eq!(open.error.unwrap().code, ErrorCode::DamagedPlan);
    let found = store.find_run_or_operation(one.run.as_str());
    assert_eq!(found.unwrap(), one.run);
    // Reading changed nothing.
    let after = support::snapshot(&root);
    let is_plan = |line: &&String| !line.contains("operations/plans");
    assert!(
        before
            .iter()
            .filter(is_plan)
            .eq(after.iter().filter(is_plan))
    );
}

/// Without its ID nobody can ask about one.
#[test]
fn steps_make_room_for_every_id() {
    let (_scratch, _root, store) = empty_store();
    let large = |n: usize| {
        let step = |at| container(&format!("{}-{n}-{at}", "x".repeat(3000)));
        let run = RunId::from_random([n as u8; 16]);
        Operation::new(run, OperationBody::new(NOW, (0..100).map(step).collect())).unwrap()
    };
    for operation in (1..=5).map(large) {
        let run = &operation.run;
        let mut course = Course::new(&operation, &Approval::confirmed(&operation, NOW), NOW);
        course.steps[0].state = StepState::Started;
        for (path, bytes) in [
            (format!("operations/plans/{run}.json"), encode(&operation)),
            (format!("operations/courses/{run}.json"), encode(&course)),
        ] {
            store.create(&path, &bytes.unwrap()).unwrap();
        }
    }
    let all = operations(&store, NOW).unwrap();
    assert_eq!((all.operations.len(), all.omitted), (5, 0));
    let shown = |open: &Open| open.steps.len() + open.omitted_steps as usize == 100;
    assert!(all.operations.iter().all(shown));
    assert!(all.operations[0].omitted_steps == 0 && all.operations[4].steps.is_empty());
    encode(&all).unwrap();
}

#[test]
fn what_does_not_fit_is_counted() {
    let (_scratch, root, store) = empty_store();
    let folders = ["sent", "answers"].map(|name| root.join("operations").join(name));
    folders
        .iter()
        .for_each(|one| fs::create_dir_all(one).unwrap());
    const ALL: u32 = 6000;
    for n in 0..ALL {
        let run = format!("{n:032x}");
        let name = format!("{run}.json");
        fs::write(folders[0].join(&name), "").unwrap();
        // The rest is of an older Fleet, and comes last.
        if n < 5000 {
            fs::write(folders[1].join(&name), "").unwrap();
        }
    }
    let all = operations(&store, NOW).unwrap();
    let shown = all.operations.len() + all.older.len();
    assert!(all.omitted > 0 && !all.operations.is_empty());
    assert_eq!(shown as u32 + all.omitted, ALL);
    encode(&all).unwrap();
}

/// It was approved in time, and the next plan is made before it is written down that it began.
#[test]
fn a_plan_that_is_about_to_begin_stays() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let old = planned(&store, &files, &["old"]);
    let later = NOW + 2 * OPERATION_MS + 1;
    let next = || propose(&store, &files, &wish(&["old"]), &|| later, &mut |_| Ok(()));
    let begins = store.try_lock("operations").unwrap();
    next().unwrap();
    assert!(report(&store, &old.run).is_ok());
    drop(begins);
    next().unwrap();
    assert_eq!(code(report(&store, &old.run)), ErrorCode::UnknownRun);
}

#[test]
fn old_plans_that_nobody_carried_out_do_not_pile_up() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let [old, done] = [["old"], ["done"]].map(|names| planned(&store, &files, &names));
    approved(&store, &files, &done).unwrap();
    let later = NOW + 2 * OPERATION_MS + 1;
    files.add("new");
    // One that cannot be read is in nobody's way.
    let broken = format!("{}.json", "0".repeat(32));
    fs::write(root.join("operations/plans").join(&broken), "{}").unwrap();
    propose(&store, &files, &wish(&["new"]), &|| later, &mut |_| Ok(())).unwrap();
    assert_eq!(code(report(&store, &old.run)), ErrorCode::UnknownRun);
    assert_eq!(report(&store, &done.run).unwrap().outcome, Outcome::Done);
    let left = store.list("operations/plans").unwrap();
    assert!(left.len() == 3 && left.contains(&broken), "{left:?}");
}

/// Killed at every point, and with every flush that can fail.
#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    #[test]
    fn an_operation_that_is_stopped_anywhere_is_never_repeated_and_never_lies() {
        support::interrupt_at_every_point(
            "operate",
            20,
            23,
            0,
            |store| {
                // The process makes its own containers.
                let other = tempfile::tempdir().unwrap();
                planned(
                    store,
                    &Files::new(&other.path().join("fleet")),
                    &["one", "two"],
                );
            },
            |root, store, _| {
                let files = Files::new(root);
                let name = &store.list("operations/plans").unwrap()[0];
                let run: RunId = name.strip_suffix(".json").unwrap().parse().unwrap();
                let left = [files.runs("one"), files.runs("two")];
                let before = files.log();
                // It is listed exactly if it began, also if Fleet could not say so any more.
                let begun = report(store, &run).unwrap().course;
                let is_open = begun.is_some_and(|course| course.ended_at_ms.is_none());
                let open: Vec<_> = listed(store).into_iter().map(|open| open.run).collect();
                assert_eq!(open, Vec::from_iter(is_open.then(|| run.clone())));

                // The next operation is not held up, and settles this one first.
                let next = planned(store, &files, &["next"]);
                assert_eq!(
                    approved(store, &files, &next).unwrap().outcome,
                    Outcome::Done
                );
                let known = report(store, &run).unwrap();
                let Some(course) = &known.course else {
                    assert!(before.is_empty() && known.outcome == Outcome::NotStarted);
                    return;
                };
                assert!(course.ended_at_ms.is_some());
                for (step, runs) in course.steps.iter().zip(left) {
                    match step.state {
                        StepState::Done => assert!(!runs),
                        StepState::Unknown | StepState::Waiting => assert!(runs),
                        other => panic!("{other:?}"),
                    }
                }
                assert_eq!(settle(store, &files, &run, &|| NOW).unwrap(), known);
                // Docker had its time, so what is not done now never will be.
                let later = NOW + known.operation.body.steps[0].goes_on_ms();
                let known = settle(store, &files, &run, &|| later).unwrap();
                assert_ne!(known.outcome, Outcome::Unknown);
                assert_eq!(listed(store), []);
                // Asking again changes nothing any more.
                assert_eq!(settle(store, &files, &run, &|| NOW).unwrap(), known);
                assert_eq!(approved(store, &files, &known.operation).unwrap(), known);
                assert_eq!([files.runs("one"), files.runs("two")], left);
                assert_eq!(files.log().len(), before.len() + 1);
                assert!(before.len() <= 2);
            },
        );
    }
}
