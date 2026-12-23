//! What Fleet does besides installing skills: planned, approved, written down and
//! read back. These tests have hands of their own, for which a file stands for a
//! container that runs.

#[allow(dead_code)]
mod support;

use std::cell::Cell;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use fleet::error::{Error, ErrorCode};
use fleet::model::*;
use fleet::operate::{At, Found, Hands, Ready, Tell, carry_out, propose, report, settle};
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
        let Task::StopContainer(task) = task;
        let Some(left) = self.looks.get().checked_sub(1) else {
            return Err(Error::new(ErrorCode::TimedOut, "no answer"));
        };
        self.looks.set(left);
        Ok(self.runs(&task.name))
    }
}

impl Hands for Files {
    fn find(&self, wish: &Wish) -> Result<Found, Error> {
        let Wish::StopContainers { containers } = wish;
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

    fn check(&self, _: At<'_>, task: &Task) -> Result<Ready, Error> {
        let Task::StopContainer(container) = task;
        if container.name.starts_with("changed") {
            return Err(Error::new(ErrorCode::OutdatedPlan, "it is another one now"));
        }
        self.look(task).map(|runs| match runs {
            true => Ready::Yes,
            false => Ready::Already,
        })
    }

    fn carry_out(&self, at: At<'_>, task: &Task, _: &mut Tell<'_>) -> Result<(), Error> {
        let Task::StopContainer(task) = task;
        let mut log = fs::File::options();
        let mut log = log
            .create(true)
            .append(true)
            .open(self.folder.join("log"))
            .unwrap();
        writeln!(log, "{} {} {}", at.run, at.number, task.name).unwrap();
        if task.name.starts_with("stuck") {
            return Err(Error::new(ErrorCode::Internal, "it does not stop"));
        }
        fs::remove_file(self.folder.join(&task.name)).unwrap();
        Ok(())
    }

    fn is_done(&self, _: At<'_>, task: &Task) -> Result<bool, Error> {
        self.look(task).map(|runs| !runs)
    }
}

fn container(name: &str) -> Task {
    Task::StopContainer(ContainerTask {
        endpoint: "unix:///run/docker.sock".into(),
        engine: "engine".into(),
        id: "a".repeat(64),
        name: name.into(),
        image: "example/web:1".into(),
        is_removed: name.starts_with("temporary"),
        comes_back: false,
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
    let proposal = propose(store, files, &wish(names), &|| NOW).unwrap();
    proposal.operation.unwrap()
}

fn approved(store: &Store, files: &Files, operation: &Operation) -> Result<OperationReport, Error> {
    let approval = Approval::new(operation, true, NOW);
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

fn code_of<T>(result: &Result<T, Error>) -> Option<ErrorCode> {
    result.as_ref().err().map(|e| e.code)
}

#[test]
fn a_plan_changes_nothing_and_says_what_is_refused() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    files.add("web");
    let proposal = propose(&store, &files, &wish(&["web", "gone"]), &|| NOW).unwrap();
    assert_eq!(proposal.refused[0].what, "gone");
    let operation = proposal.operation.unwrap();
    assert_eq!(operation.body.steps, [container("web")]);
    assert!(files.runs("web") && files.log().is_empty());
    let known = report(&store, &operation.run).unwrap();
    assert_eq!((known.outcome, known.course), (Outcome::NotStarted, None));

    // Nothing to do is no plan.
    let before = store.list("operations/plans").unwrap();
    let nothing = propose(&store, &files, &wish(&["gone"]), &|| NOW).unwrap();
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
        format!("{run} 1 one"),
        format!("{run} 3 stuck"),
        format!("{run} 5 last"),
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
    let mut wrong = Approval::new(&operation, true, NOW);
    wrong.operation = other.digest.clone();
    let late = NOW + OPERATION_MS;
    for (approval, now, expected) in [
        (
            Approval::new(&operation, false, NOW),
            NOW,
            ErrorCode::ApprovalRequired,
        ),
        (wrong, NOW, ErrorCode::NotPermitted),
        (
            Approval::new(&operation, true, late),
            late,
            ErrorCode::ExpiredPlan,
        ),
    ] {
        let result = carry_out(&store, &files, &approval, &|| now, &mut |_| ());
        assert_eq!(code(result), expected);
    }
    let mut unknown = Approval::new(&operation, true, NOW);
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
}

#[test]
fn old_plans_that_nobody_carried_out_do_not_pile_up() {
    let (_scratch, root, store) = empty_store();
    let files = Files::new(&root);
    let [old, done] = [["old"], ["done"]].map(|names| planned(&store, &files, &names));
    approved(&store, &files, &done).unwrap();
    let later = NOW + 2 * OPERATION_MS + 1;
    files.add("new");
    propose(&store, &files, &wish(&["new"]), &|| later).unwrap();
    assert_eq!(code(report(&store, &old.run)), ErrorCode::UnknownRun);
    assert_eq!(report(&store, &done.run).unwrap().outcome, Outcome::Done);
    assert_eq!(store.list("operations/plans").unwrap().len(), 2);
}

/// Killed at every point, and with every flush that can fail.
#[cfg(feature = "crash-test")]
#[test]
fn an_operation_that_is_stopped_anywhere_is_never_repeated_and_never_lies() {
    support::interrupt_at_every_point(
        "operate",
        20,
        24,
        1,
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
                    StepState::Failed | StepState::Waiting => assert!(runs),
                    other => panic!("{other:?}"),
                }
            }
            // Asking again changes nothing any more.
            assert_eq!(settle(store, &files, &run, &|| NOW).unwrap(), known);
            assert_eq!(approved(store, &files, &known.operation).unwrap(), known);
            assert_eq!([files.runs("one"), files.runs("two")], left);
            assert_eq!(files.log().len(), before.len() + 1);
            assert!(before.len() <= 2);
        },
    );
}
