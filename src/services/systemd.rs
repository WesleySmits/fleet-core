//! `systemctl show`, with only the properties that are named here. The command line
//! and the environment of a service are others, and Fleet does not ask for them.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use super::{Found, Nobody, Origin, Service, ServiceState};
use crate::error::{Error, ErrorCode};
use crate::tool::{self, Tool};

const SYSTEMCTL: [&str; 2] = ["/usr/bin/systemctl", "/bin/systemctl"];
const PROPERTIES: &str = "--property=Id,LoadState,ActiveState,SubState,MainPID,\
                          ExecMainCode,ExecMainStatus";

/// What the system itself brings, going by the name.
const OWN: [&str; 14] = [
    "systemd-",
    "dbus",
    "user@",
    "user-runtime-dir@",
    "getty@",
    "serial-getty@",
    "console-getty",
    "container-getty@",
    "autovt@",
    "modprobe@",
    "initrd-",
    "emergency.",
    "rescue.",
    "polkit",
];

pub fn system() -> Result<Found, Nobody> {
    if !Path::new("/run/systemd/system").exists() {
        let message = "systemd does not manage this computer";
        return Err(Nobody(Error::new(ErrorCode::NotInstalled, message)));
    }
    Ok(show(None))
}

pub fn user() -> Result<Found, Nobody> {
    let uid = rustix::process::getuid().as_raw();
    match super::session_folder(uid) {
        Some(folder) => Ok(show(Some(&folder))),
        None => {
            let message = "this user has no session with services on this computer";
            Err(Nobody(Error::new(ErrorCode::NotReachable, message)))
        }
    }
}

/// Without a session it is about the system.
fn show(session: Option<&Path>) -> Found {
    let mut tool = Tool::new(tool::first(&SYSTEMCTL)?).limit(Duration::from_secs(5));
    if let Some(folder) = session {
        tool = tool.env("XDG_RUNTIME_DIR", folder).args(["--user"]);
    }
    let output = tool.args(["show", PROPERTIES, "*.service"]).run()?;
    parse(&String::from_utf8_lossy(&output.success()?))
}

/// One block of lines for each service, with an empty line in between.
fn parse(text: &str) -> Found {
    let blocks = text.split("\n\n").filter(|block| !block.trim().is_empty());
    let services = blocks.map(|block| service(block).ok_or(block));
    let services: Result<Vec<_>, _> = services.collect();
    let services = services.map_err(|_| {
        let message = "systemctl gave an answer that Fleet does not understand";
        Error::new(ErrorCode::Internal, message)
    })?;
    Ok(services.into_iter().flatten().collect())
}

/// `Some(None)` for one that another service names, but that is not here or may not
/// start.
fn service(block: &str) -> Option<Option<Service>> {
    let lines = block.lines().map(|line| line.split_once('='));
    let values: BTreeMap<_, _> = lines.collect::<Option<_>>()?;
    let value = |name| values.get(name).copied();
    let (id, load, active) = (value("Id")?, value("LoadState")?, value("ActiveState")?);
    let pid = value("MainPID")?.parse::<u32>().ok()?;
    let pid = Some(pid).filter(|pid| *pid > 0);
    // Somebody can have masked one that still runs.
    if active == "inactive" && (load == "not-found" || load == "masked") {
        return Some(None);
    }
    let state = match (active, value("SubState")?, pid) {
        ("failed", ..) => ServiceState::Failed,
        // It ended with an error, and is started again after a while.
        (_, "auto-restart" | "auto-restart-queued", _) => ServiceState::Failed,
        // Not every service says which process is its main one.
        (_, "running", _) | (_, _, Some(_)) => ServiceState::Running,
        _ => ServiceState::Idle,
    };
    let name = id.strip_suffix(".service").unwrap_or(id);
    let is_own = OWN.iter().any(|own| id.starts_with(own));
    let status: i32 = value("ExecMainStatus")?.parse().ok()?;
    let last_exit = match value("ExecMainCode")? {
        // It never ended.
        "0" => None,
        "1" => Some(status),
        // By a signal.
        _ => Some(-status),
    };
    Some(Some(Service {
        name: name.to_owned(),
        state,
        origin: if is_own {
            Origin::System
        } else {
            Origin::Other
        },
        pid,
        last_exit,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(id: &str, load: &str, state: &str, pid: u32, code: u8, status: i32) -> String {
        let (active, sub) = state.split_once('/').unwrap();
        format!(
            "MainPID={pid}\nExecMainCode={code}\nExecMainStatus={status}\nId={id}.service\n\
             LoadState={load}\nActiveState={active}\nSubState={sub}\n"
        )
    }

    #[test]
    fn it_reads_one_service_for_each_block() {
        let text = [
            block("web", "loaded", "active/running", 812, 0, 0),
            block("systemd-journald", "loaded", "active/running", 90, 0, 0),
            block("backup", "loaded", "failed/failed", 0, 1, 3),
            block("killed", "loaded", "failed/failed", 0, 2, 9),
            block("again", "loaded", "activating/auto-restart", 0, 1, 1),
            block("old", "loaded", "active/running", 0, 0, 0),
            block("once", "loaded", "active/exited", 0, 1, 0),
            block("never", "loaded", "inactive/dead", 0, 0, 0),
            block("connman", "not-found", "inactive/dead", 0, 0, 0),
            block("off", "masked", "inactive/dead", 0, 0, 0),
            block("still", "masked", "active/running", 70, 0, 0),
        ];
        let services = parse(&text.join("\n")).unwrap();
        let short: Vec<_> = services
            .iter()
            .map(|s| (&*s.name, s.state, s.origin, s.pid, s.last_exit))
            .collect();
        use ServiceState::*;
        assert_eq!(
            short,
            [
                ("web", Running, Origin::Other, Some(812), None),
                ("systemd-journald", Running, Origin::System, Some(90), None),
                ("backup", Failed, Origin::Other, None, Some(3)),
                ("killed", Failed, Origin::Other, None, Some(-9)),
                ("again", Failed, Origin::Other, None, Some(1)),
                ("old", Running, Origin::Other, None, None),
                ("once", Idle, Origin::Other, None, Some(0)),
                ("never", Idle, Origin::Other, None, None),
                ("still", Running, Origin::Other, Some(70), None),
            ]
        );
    }

    #[test]
    fn an_answer_in_another_form_is_no_empty_list() {
        for text in ["nothing", "Id=web.service\n", "MainPID=x\nId=a\n"] {
            assert_eq!(parse(text).unwrap_err().code, ErrorCode::Internal, "{text}");
        }
        assert_eq!(parse("").unwrap(), []);
    }
}
