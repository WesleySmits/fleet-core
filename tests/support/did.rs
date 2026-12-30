//! Operations that are written down as if Fleet carried them out, for what reads that.

use std::path::Path;

use fleet::contract::encode;
use fleet::disk::Category;
use fleet::model::{
    Approval, CheckoutId, Course, Digest, FolderTask, Millis, Operation, OperationBody, RunId,
    StepRecord, StepState, Task, WorktreeTask,
};
use fleet::store::Store;

/// The step ended like this at that moment.
pub fn did(store: &Store, task: Task, state: StepState, at_ms: Millis) -> RunId {
    let number = store.list("operations/courses").unwrap().len() as u8;
    let run = RunId::from_random([number + 1; 16]);
    let operation = Operation::new(run.clone(), OperationBody::new(at_ms, vec![task])).unwrap();
    let mut course = Course::new(&operation, &Approval::new(&operation, at_ms), at_ms);
    course.steps[0] = StepRecord::new(state, at_ms, None);
    course.ended_at_ms = (state != StepState::Started).then_some(at_ms);
    for (folder, bytes) in [("plans", encode(&operation)), ("courses", encode(&course))] {
        let path = format!("operations/{folder}/{run}.json");
        store.create(&path, &bytes.unwrap()).unwrap();
    }
    run
}

pub fn clean(path: &Path) -> Task {
    let path = path.to_str().unwrap();
    Task::CleanFolder(FolderTask {
        asked: path.into(),
        path: path.into(),
        category: Category::RustTarget,
        way_back: Category::RustTarget.way_back(),
        volume: "disk".into(),
        device: 1,
        inode: 1,
        files: 1,
        folders: 1,
        disk_bytes: 1,
        at_least_freed_bytes: None,
        snapshots: None,
        changed_at_ms: 1,
        contents: Digest::of(b"contents"),
    })
}

pub fn remove(path: &Path) -> Task {
    let path = path.to_str().unwrap();
    Task::RemoveWorktree(WorktreeTask {
        worktree: CheckoutId::of(path),
        path: path.into(),
        project_name: "shop".into(),
        branch: None,
        head: "a".repeat(40),
        git_dir: "/srv/shop/.git".into(),
        own_dir: "/srv/shop/.git/worktrees/side".into(),
        own_inode: 1,
        git_changed_at_ms: 1,
        volume: "disk".into(),
        device: 1,
        inode: 1,
        files: 1,
        folders: 1,
        disk_bytes: 1,
        at_least_freed_bytes: None,
        snapshots: None,
        last_change_ms: 1,
        contents: Digest::of(b"contents"),
        has_other_users: false,
        pull_request: None,
    })
}
