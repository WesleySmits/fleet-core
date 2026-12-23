//! Asks the database of the T3 Code app how many tasks each folder has. The app
//! owns that database and can change its form, so anything unknown is a failure.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::error::{Error, ErrorCode};
use crate::model::{CheckoutId, CheckoutTasks, Elsewhere, Listing, Millis, Problems, Tasks};
use crate::tool::{self, Told, Tool};

const SQLITE: &str = "/usr/bin/sqlite3";

/// Below the home folder. The app is not used here if this is not there.
const APP: &str = ".t3";
const FOLDER: &str = "userdata";
const DATABASE: &str = "statev2.sqlite";
/// What an older version of the app used.
const OLD_DATABASE: &str = "state.sqlite";

const LIMIT: Duration = Duration::from_secs(5);

/// The most folders with tasks.
pub const MAX_FOLDERS: usize = 5000;

/// The first line says how much there is that this query does not know. After that
/// there is one line for each folder. It asks for no title and no message.
///
/// The names of the tables, and the states of a run that are neither at work nor
/// at an end, are those of the app.
const QUERY: &str = "
select json_array(
  (select count(*) from orchestration_v2_projection_runs where status not in (
    'queued', 'preparing', 'starting', 'running', 'waiting',
    'completed', 'failed', 'interrupted', 'cancelled', 'rolled_back'))
  + (select count(*) from orchestration_v2_projection_runtime_requests where status not in (
    'pending', 'resolved', 'cancelled', 'expired'))
  + (select count(*) from orchestration_v2_projection_threads where
    case when json_valid(payload_json)
      then json_type(payload_json, '$.worktreePath') is null
        or json_type(payload_json, '$.lineage') is not 'object'
        or strftime('%s', updated_at) is null
      else 1 end));
select json_array(folder, sum(is_task), sum(is_running), sum(is_waiting), max(active))
from (
  select
    coalesce(json_extract(t.payload_json, '$.worktreePath'), p.workspace_root, '') as folder,
    json_extract(t.payload_json, '$.lineage.relationshipToParent') is not 'subagent'
      and t.archived_at is null as is_task,
    t.archived_at is null as is_kept,
    exists (select 1 from orchestration_v2_projection_runs r
      where r.thread_id = t.thread_id
        and r.status in ('queued', 'preparing', 'starting', 'running', 'waiting')) as is_running,
    exists (select 1 from orchestration_v2_projection_runtime_requests q
      where q.thread_id = t.thread_id and q.status = 'pending') as is_waiting,
    strftime('%s', t.updated_at) * 1000 as active
  from orchestration_v2_projection_threads t
  left join projection_projects p on p.project_id = t.project_id
  where t.deleted_at is null)
where is_kept or is_running or is_waiting
group by folder order by max(is_running or is_waiting) desc, max(active) desc limit 5001;";

/// One folder as the app wrote it, with the tasks in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: String,
    pub tasks: u32,
    pub running: u32,
    pub waiting: u32,
    pub last_active_ms: Millis,
}

/// All folders with tasks. The error is `not-installed` only if it is sure that the app
/// is not used here: a worktree without tasks can go.
pub fn read(home: Option<&Path>, stop: &AtomicBool) -> Result<Vec<Folder>, Error> {
    let unread = |message: &str| Error::new(ErrorCode::Unreadable, message);
    let home = home.ok_or_else(|| {
        unread("the home folder is not known, so nobody knows whether T3 Code is used here")
    })?;
    let app = home.join(APP);
    // Without the home folder itself this says nothing.
    match fs::metadata(home).and_then(|_| fs::symlink_metadata(&app)) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound && home.is_dir() => {
            let message = "T3 Code is not used here";
            return Err(Error::new(ErrorCode::NotInstalled, message));
        }
        Err(e) => return Err(unread(&format!("cannot look at {}: {e}", app.display()))),
    }
    let folder = app.join(FOLDER);
    let is_there = |name: &str| {
        let path = folder.join(name);
        path.try_exists().map_err(|e| {
            let message = format!("cannot look at {}: {e}", path.display());
            Error::new(ErrorCode::Unreadable, message)
        })
    };
    if !is_there(DATABASE)? {
        return match is_there(OLD_DATABASE)? {
            true => Err(unknown("is from a version that is too old")),
            false => {
                let message = "the folder of T3 Code is there, but not its database, so its \
                               tasks are not known";
                Err(unread(message))
            }
        };
    }
    // Without this it is not the app that is missing.
    tool::first(&[SQLITE]).map_err(|e| Error::new(ErrorCode::Unreadable, e.to_string()))?;
    let is_open = is_there(&format!("{DATABASE}-wal"))?;
    let told = Tool::new(SQLITE)
        .args(["-batch", "-init", "/dev/null", "-safe", "-readonly"])
        .args(["-noheader", "-list", "-bail", "-cmd", ".timeout 1000"])
        .args([&address(&folder.join(DATABASE), is_open), QUERY])
        .limit(LIMIT)
        .run_while(&mut || match stop.load(Ordering::Relaxed) {
            true => Err(Error::new(ErrorCode::Internal, "nobody waits for it")),
            false => Ok(()),
        })
        .map_err(|e| match e.code {
            // Gone in the meantime. That says nothing about the app.
            ErrorCode::NotInstalled => unread(&e.to_string()),
            _ => e,
        })?;
    folders(&success(told)?)
}

/// SQLite makes files next to a database that it reads, also with `-readonly`. With
/// the first setting it uses those of the app, and with the second it needs none. The
/// second would miss what the app has only written to such a file.
fn address(database: &Path, is_open: bool) -> String {
    let mut address = String::from("file:");
    for byte in database.as_os_str().as_encoded_bytes() {
        match byte {
            b'/' | b'.' | b'-' | b'_' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => {
                address.push(char::from(*byte));
            }
            _ => {
                let _ = write!(address, "%{byte:02X}");
            }
        }
    }
    let how = if is_open {
        "?mode=ro&readonly_shm=1"
    } else {
        "?immutable=1"
    };
    address + how
}

fn unknown(what: &str) -> Error {
    let message = format!("the database of T3 Code {what}, so its tasks are not known");
    Error::new(ErrorCode::UnsupportedVersion, message)
}

/// The output, or what the error means. The text of the error can quote the
/// database, so it is not passed on.
fn success(told: Told) -> Result<Vec<u8>, Error> {
    if told.code == Some(0) && told.errors.trim().is_empty() {
        return Ok(told.output);
    }
    let says = |text: &str| told.errors.contains(text);
    if says("locked") {
        let message = "the database of T3 Code is in use; try again";
        return Err(Error::new(ErrorCode::Busy, message));
    }
    if says("unable to open") || says("authorization denied") {
        let message = "the database of T3 Code cannot be opened";
        return Err(Error::new(ErrorCode::Unreadable, message));
    }
    Err(unknown("has a form that this Fleet does not know"))
}

fn folders(output: &[u8]) -> Result<Vec<Folder>, Error> {
    let wrong = || unknown("has a form that this Fleet does not know");
    let text = std::str::from_utf8(output).map_err(|_| wrong())?;
    let mut lines = text.lines();
    let first: Option<[u64; 1]> = lines
        .next()
        .and_then(|line| serde_json::from_str(line).ok());
    if first != Some([0]) {
        return Err(wrong());
    }
    lines
        .map(|line| {
            let (path, tasks, running, waiting, last_active_ms) =
                serde_json::from_str(line).map_err(|_| wrong())?;
            Ok(Folder {
                path,
                tasks,
                running,
                waiting,
                last_active_ms,
            })
        })
        .collect()
}

/// Gives each folder to the checkout that it is, or is in.
pub fn link(folders: Vec<Folder>, listing: &Listing, problems: &mut Problems) -> Tasks {
    if folders.len() > MAX_FOLDERS {
        let message = format!(
            "only {MAX_FOLDERS} folders with tasks were read: first those where one is at work, \
             and then the newest"
        );
        problems.add(Error::new(ErrorCode::MessageTooLarge, message));
    }
    let checkouts = listing.projects.iter().flat_map(|p| &p.checkouts);
    let checkouts: BTreeMap<_, _> = checkouts.map(|c| (Path::new(&c.path), &c.id)).collect();
    let mut linked: BTreeMap<CheckoutId, CheckoutTasks> = BTreeMap::new();
    let mut elsewhere = Elsewhere::default();
    for folder in folders.into_iter().take(MAX_FOLDERS) {
        let path = real(Path::new(&folder.path));
        let Some(id) = path.ancestors().find_map(|path| checkouts.get(path)) else {
            elsewhere.add(folder.tasks, folder.running, folder.waiting);
            continue;
        };
        let found = CheckoutTasks {
            checkout: (*id).clone(),
            tasks: folder.tasks,
            running: folder.running,
            waiting: folder.waiting,
            last_active_ms: folder.last_active_ms,
        };
        linked
            .entry((*id).clone())
            .and_modify(|known| known.add(&found))
            .or_insert(found);
    }
    Tasks {
        checkouts: linked.into_values().collect(),
        elsewhere,
    }
}

/// The path without links, as far as it exists. A checkout can be gone while its
/// tasks are still there.
pub fn real(path: &Path) -> PathBuf {
    for around in path.ancestors() {
        if let (Ok(real), Ok(rest)) = (around.canonicalize(), path.strip_prefix(around)) {
            // Joining nothing would add a slash.
            return match rest.as_os_str().is_empty() {
                true => real,
                false => real.join(rest),
            };
        }
    }
    path.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Found, Project, ProjectId, invented_checkout as checkout};

    #[test]
    fn an_address_holds_any_path_and_says_how_to_read() {
        let odd = Path::new("/home/é x/a?b#c%/s.sqlite");
        let address = address(odd, true);
        let path = "file:/home/%C3%A9%20x/a%3Fb%23c%25/s.sqlite";
        assert_eq!(address, format!("{path}?mode=ro&readonly_shm=1"));
        let closed = super::address(Path::new("/a"), false);
        assert_eq!(closed, "file:/a?immutable=1");
    }

    #[test]
    fn only_an_answer_of_the_known_form_is_used() {
        let read = |text: &str| folders(text.as_bytes());
        assert_eq!(read("[0]\n").unwrap(), []);
        let one = read("[0]\n[\"/a \\\"b\",3,1,0,1700000000000]\n").unwrap();
        assert_eq!((&*one[0].path, one[0].tasks), ("/a \"b", 3));
        for wrong in [
            "",
            "[1]\n",
            "[null]\n",
            "[0]\n[\"/a\",3,1,0,null]\n",
            "[0]\n[\"/a\",3,1,0]\n",
            "[0]\nhello\n",
        ] {
            let error = read(wrong).unwrap_err();
            assert_eq!(error.code, ErrorCode::UnsupportedVersion, "{wrong}");
        }
    }

    fn folder(path: &str, tasks: u32, last_active_ms: Millis) -> Folder {
        Folder {
            path: path.into(),
            tasks,
            running: 1,
            waiting: 0,
            last_active_ms,
        }
    }

    #[test]
    fn a_folder_belongs_to_the_nearest_checkout_around_it() {
        let project = Project {
            id: ProjectId::of("/nowhere/shop/.git"),
            name: "shop".into(),
            git_dir: "/nowhere/shop/.git".into(),
            remote: None,
            checkouts: vec![checkout("/nowhere/shop"), checkout("/nowhere/shop/in/side")],
            checkouts_left_out: 0,
            is_seen: true,
            last_seen_ms: 5,
            problems: Vec::new(),
        };
        let found = Found {
            projects: vec![project],
            ..Found::default()
        };
        let listing = found.join(Listing::default());
        let folders = vec![
            folder("/nowhere/shop/", 1, 7),
            folder("/nowhere/shop/docs", 2, 9),
            folder("/nowhere/shop/in/side", 4, 8),
            folder("/nowhere/shopping", 8, 8),
            folder("", 16, 8),
        ];
        let mut problems = Problems::default();
        let tasks = link(folders, &listing, &mut problems);
        assert!(problems.is_empty());
        let elsewhere = tasks.elsewhere;
        assert_eq!((elsewhere.tasks, elsewhere.running), (24, 2));
        let of = |path: &str| {
            let id = CheckoutId::of(path);
            let mut all = tasks.checkouts.iter();
            all.find(|t| t.checkout == id).unwrap().clone()
        };
        let main = of("/nowhere/shop");
        assert_eq!((main.tasks, main.running, main.last_active_ms), (3, 2, 9));
        assert_eq!(of("/nowhere/shop/in/side").tasks, 4);

        let many = (0..=MAX_FOLDERS).map(|n| folder(&format!("/nowhere/{n}"), 1, 1));
        let tasks = link(many.collect(), &listing, &mut problems);
        assert!(!problems.is_empty());
        assert_eq!(tasks.elsewhere.tasks as usize, MAX_FOLDERS);
    }
}
