//! What runs on this computer, and how much of the processor and memory it uses.
//! Fleet never reads the arguments or the environment of a process, because those can
//! hold secrets. The name is the one that the system keeps for the program, and not
//! what the process writes in its own arguments.

use serde::{Deserialize, Serialize};

use crate::contract::{Message, Room};
use crate::error::{Error, ErrorCode};
use crate::look::{Here, Progress};
use crate::model::{Millis, Problems, Source};

#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]
mod linux;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "macos")]
use macos as system;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Processes {
    pub now_ms: Millis,
    pub processes: Source<List>,
}

impl Message for Processes {
    const SCHEMA: &'static str = "fleet.processes";
}

/// The one that uses the processor most comes first, and then the one with the most
/// memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct List {
    pub processes: Vec<Process>,
    /// How many did not fit in the document.
    pub processes_left_out: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    pub uid: u32,
    /// The name of that user, if the computer has one for it.
    pub user: Option<String>,
    /// The system keeps no more than about 15 characters.
    pub name: String,
    /// Lately, in thousandths of one core. So it can be more than 1000.
    pub cpu_permille: Option<u32>,
    /// What it has in memory at this moment. What it shares counts for each one.
    pub memory_bytes: u64,
    pub started_at_ms: Option<Millis>,
}

pub fn read(
    here: &Here<'_>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Processes, Error> {
    tell(Progress::default())?;
    let at = (here.clock)();
    let mut problems = Problems::default();
    let found = system::processes(at, &mut problems);
    Ok(Processes {
        processes: source(at, found, problems)?,
        now_ms: (here.clock)(),
    })
}

fn source(
    at: Millis,
    found: Result<Vec<Process>, Error>,
    mut problems: Problems,
) -> Result<Source<List>, Error> {
    let list = match found {
        Ok(processes) => sorted(processes)?,
        // Every computer has processes, so this is never `absent`.
        Err(e) => return Ok(Source::failed(at, e)),
    };
    if list.processes_left_out > 0 {
        let left_out = list.processes_left_out;
        let message = format!("there are {left_out} more than fit in one answer");
        problems.add(Error::new(ErrorCode::MessageTooLarge, message));
    }
    Ok(Source::new(at, list, problems))
}

fn sorted(mut processes: Vec<Process>) -> Result<List, Error> {
    processes.sort_by_key(|p| std::cmp::Reverse((p.cpu_permille, p.memory_bytes, p.pid)));
    let processes_left_out = Room::default().fit(&mut processes)?;
    Ok(List {
        processes,
        processes_left_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SourceState;

    #[test]
    fn what_may_not_be_read_is_no_empty_list() {
        for code in [ErrorCode::Unreadable, ErrorCode::NotInstalled] {
            let error = Error::new(code, "example");
            let source = source(1, Err(error), Problems::default()).unwrap();
            assert_eq!(source.state(), SourceState::Failed);
            assert_eq!(source.data(), None);
        }
        let mut hidden = Problems::default();
        hidden.add(Error::new(ErrorCode::Unreadable, "example"));
        let source = source(1, Ok(Vec::new()), hidden).unwrap();
        assert_eq!(source.state(), SourceState::Partial);
    }

    #[test]
    fn the_busiest_come_first_and_what_does_not_fit_is_counted() {
        let process = |pid, cpu_permille, memory_bytes| Process {
            pid,
            parent: 1,
            uid: 501,
            user: Some("alice".into()),
            name: "example".into(),
            cpu_permille,
            memory_bytes,
            started_at_ms: None,
        };
        let all = vec![
            process(1, Some(0), 5),
            process(2, None, 90),
            process(3, Some(0), 7),
            process(4, Some(1200), 1),
        ];
        let list = sorted(all).unwrap();
        let order: Vec<_> = list.processes.iter().map(|p| p.pid).collect();
        assert_eq!((order, list.processes_left_out), (vec![4, 3, 1, 2], 0));

        let many = (0..50_000).map(|pid| process(pid, Some(pid), 1)).collect();
        let list = sorted(many).unwrap();
        let kept = list.processes.len();
        assert_eq!(list.processes[0].pid, 49_999);
        assert_eq!(kept + list.processes_left_out as usize, 50_000);
        assert!(kept > 3_000, "{kept}");
    }
}
