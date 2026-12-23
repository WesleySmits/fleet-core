//! The T3 Code app, as far as Fleet looks at it: something that keeps a database open.

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::SystemTime;

use crate::world::World;

/// The part of the database of the T3 Code app that Fleet reads, with a folder that
/// each task is in.
const APP: &str = "
    pragma journal_mode = wal;
    create table projection_projects (project_id text primary key, workspace_root text);
    create table orchestration_v2_projection_threads (thread_id text primary key,
        project_id text, title text, updated_at text, archived_at text, deleted_at text,
        payload_json text);
    create table orchestration_v2_projection_runs (thread_id text, status text);
    create table orchestration_v2_projection_runtime_requests (thread_id text, status text);";

/// The app, which keeps its database open.
pub struct App {
    process: Child,
    pub folder: PathBuf,
}

impl App {
    pub fn new(world: &World) -> Self {
        let folder = world.path("private/.t3/userdata");
        fs::create_dir_all(&folder).unwrap();
        let mut sqlite = Command::new("/usr/bin/sqlite3");
        sqlite.args(["-batch", "-init", "/dev/null", "-bail"]);
        sqlite.arg(folder.join("statev2.sqlite"));
        let process = sqlite.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut app = Self {
            process: process.stderr(Stdio::null()).spawn().unwrap(),
            folder,
        };
        app.does(APP);
        app
    }

    /// Waits until it is done.
    pub fn does(&mut self, sql: &str) {
        let input = self.process.stdin.as_mut().unwrap();
        writeln!(input, "{sql}\nselect 'done';").unwrap();
        let output = self.process.stdout.as_mut().unwrap();
        let mut said = Vec::new();
        while !said.ends_with(b"done\n") {
            let mut byte = [0];
            output.read_exact(&mut byte).expect("the app has ended");
            said.push(byte[0]);
        }
    }

    pub fn task(&mut self, id: &str, folder: Option<&Path>, relation: &str, archived: &str) {
        let folder = folder.map_or("null".into(), |folder| format!("{folder:?}"));
        self.does(&format!(
            "insert into orchestration_v2_projection_threads values ('{id}', 'p', 'private title',
             '2026-01-01T00:00:0{}.500Z', {archived}, null, '{{\"worktreePath\": {folder},
             \"lineage\": {{\"relationshipToParent\": {relation}}}}}');",
            id.len()
        ));
    }

    pub fn files(&self) -> Vec<(PathBuf, SystemTime, u64)> {
        let files = fs::read_dir(&self.folder).unwrap().map(|file| {
            let file = file.unwrap();
            let stat = file.metadata().unwrap();
            (file.path(), stat.modified().unwrap(), stat.len())
        });
        let mut files: Vec<_> = files.collect();
        files.sort();
        files
    }

    pub fn quit(mut self) {
        drop(self.process.stdin.take());
        assert!(self.process.wait().unwrap().success());
    }
}
