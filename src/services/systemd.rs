//! `systemctl show`, with only the properties that are named here. The command line
//! and the environment of a service are others, and Fleet does not ask for them. For
//! timers there is also `systemctl list-timers`, which has only names and moments.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Deserializer};

use super::{
    FindTimers, Found, FoundTimers, Nobody, Origin, Service, ServiceState, Timer, TimerState,
};
use crate::error::{Error, ErrorCode};
use crate::model::Problems;
use crate::tool::{self, Tool};

const SYSTEMCTL: [&str; 2] = ["/usr/bin/systemctl", "/bin/systemctl"];
const PROPERTIES: &str = "--property=Id,LoadState,ActiveState,SubState,MainPID,\
                          ExecMainCode,ExecMainStatus";
const TIMER_PROPERTIES: &str = "--property=Id,LoadState,ActiveState,SubState,Unit";

/// How long it gets for all services, and for each of the two questions about timers.
pub const SERVICES: Duration = Duration::from_secs(5);
pub const TIMER: Duration = Duration::from_millis(1500);

pub const TIMERS: Option<FindTimers> = Some(FindTimers {
    system: system_timers,
    user: user_timers,
});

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
    is_manager()?;
    Ok(services(None))
}

pub fn user() -> Result<Found, Nobody> {
    let folder = session()?;
    Ok(services(Some(&folder)))
}

fn system_timers() -> Result<FoundTimers, Nobody> {
    is_manager()?;
    Ok(timers(None))
}

fn user_timers() -> Result<FoundTimers, Nobody> {
    let folder = session()?;
    Ok(timers(Some(&folder)))
}

fn is_manager() -> Result<(), Nobody> {
    if !Path::new("/run/systemd/system").exists() {
        let message = "systemd does not manage this computer";
        return Err(Nobody(Error::new(ErrorCode::NotInstalled, message)));
    }
    Ok(())
}

/// The folder of the session of this user.
fn session() -> Result<PathBuf, Nobody> {
    let uid = rustix::process::getuid().as_raw();
    super::session_folder(uid).ok_or_else(|| {
        let message = "this user has no session of systemd on this computer";
        Nobody(Error::new(ErrorCode::NotReachable, message))
    })
}

fn services(session: Option<&Path>) -> Found {
    parse(&ask(session, SERVICES, &["show", PROPERTIES, "*.service"])?)
}

/// `show` tells the moments of a timer in a form for people that differs between
/// versions, and `list-timers` does not tell the state. Without `--all`, `show` leaves
/// out what is not active, and says nothing about that.
fn timers(session: Option<&Path>) -> FoundTimers {
    let list = ["list-timers", "--all", "--output=json"];
    let moments = ask(session, TIMER, &list)?;
    let show = ["show", "--all", TIMER_PROPERTIES, "*.timer"];
    parse_timers(&ask(session, TIMER, &show)?, &moments)
}

/// Without a session it is about the system.
fn ask(session: Option<&Path>, limit: Duration, args: &[&str]) -> Result<String, Error> {
    let mut tool = Tool::new(tool::first(&SYSTEMCTL)?).limit(limit);
    if let Some(folder) = session {
        tool = tool.env("XDG_RUNTIME_DIR", folder).args(["--user"]);
    }
    let output = tool.args(args).run()?.success()?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

fn strange() -> Error {
    let message = "systemctl gave an answer that Fleet does not understand";
    Error::new(ErrorCode::Internal, message)
}

fn parse(text: &str) -> Found {
    units(text, service).ok_or_else(strange)
}

/// One block of lines for each unit, with an empty line in between. `read` gives
/// `Some(None)` for one to leave out, and `None` if it does not understand it.
fn units<T>(text: &str, read: fn(&Values<'_>) -> Option<Option<T>>) -> Option<Vec<T>> {
    let blocks = text.split("\n\n").filter(|block| !block.trim().is_empty());
    let units = blocks.map(|block| {
        let lines = block.lines().map(|line| line.split_once('='));
        read(&lines.collect::<Option<_>>()?)
    });
    let units: Option<Vec<_>> = units.collect();
    Some(units?.into_iter().flatten().collect())
}

type Values<'a> = BTreeMap<&'a str, &'a str>;

/// Another unit names it, but it is not here or may not start. Somebody can have
/// masked one that still runs.
fn is_nothing(load: &str, active: &str) -> bool {
    active == "inactive" && (load == "not-found" || load == "masked")
}

fn origin(id: &str) -> Origin {
    match OWN.iter().any(|own| id.starts_with(own)) {
        true => Origin::System,
        false => Origin::Other,
    }
}

fn service(values: &Values<'_>) -> Option<Option<Service>> {
    let value = |name| values.get(name).copied();
    let (id, load, active) = (value("Id")?, value("LoadState")?, value("ActiveState")?);
    let pid = value("MainPID")?.parse::<u32>().ok()?;
    let pid = Some(pid).filter(|pid| *pid > 0);
    if is_nothing(load, active) {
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
        origin: origin(id),
        pid,
        last_exit,
    }))
}

/// One line of `list-timers`. The others that it has are for people.
#[derive(Deserialize)]
struct Moments {
    unit: String,
    #[serde(deserialize_with = "moment")]
    next: Option<u64>,
    #[serde(deserialize_with = "moment")]
    last: Option<u64>,
}

/// In milliseconds. `systemd` counts in microseconds, and writes 0 or `null` for
/// never. A field that is not there is an error.
fn moment<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u64>, D::Error> {
    let at = Option::<u64>::deserialize(input)?;
    Ok(at.filter(|at| *at > 0).map(|at| at / 1000))
}

/// Both answers name the same timers. One that is only in one of them mostly came or
/// went between the two questions, and that is a problem to tell about.
fn parse_timers(shown: &str, listed: &str) -> FoundTimers {
    let shown = units(shown, timer).ok_or_else(strange)?;
    let listed: Vec<Moments> = serde_json::from_str(listed).map_err(|_| strange())?;
    let listed = listed.into_iter().map(|one| (one.unit.clone(), one));
    let mut listed: BTreeMap<_, _> = listed.collect();
    let (mut timers, mut problems) = (Vec::new(), Problems::default());
    let mut lacks = |what| {
        let message = format!("systemctl does not say {what} of a timer");
        problems.add(Error::new(ErrorCode::Internal, message));
    };
    for (id, timer) in shown {
        let moments = listed.remove(&id);
        let Some(mut timer) = timer else { continue };
        match moments {
            Some(one) => (timer.next_ms, timer.last_ms) = (one.next, one.last),
            None => lacks("the moments"),
        }
        timers.push(timer);
    }
    listed.iter().for_each(|_| lacks("the state"));
    Ok((timers, problems))
}

/// Its whole name, and the timer without its moments if it is one. `systemd` has no
/// other states for a timer than these.
fn timer(values: &Values<'_>) -> Option<Option<(String, Option<Timer>)>> {
    let value = |name| values.get(name).copied();
    let (id, load, active) = (value("Id")?, value("LoadState")?, value("ActiveState")?);
    let (state, starts) = (value("SubState")?, value("Unit")?);
    if is_nothing(load, active) {
        return Some(Some((id.to_owned(), None)));
    }
    let state = match (active, state) {
        ("active", "running") => TimerState::Running,
        ("active", "waiting") => TimerState::Waiting,
        ("failed", "failed") => TimerState::Failed,
        ("active", "elapsed") => TimerState::Elapsed,
        ("inactive", "dead") => TimerState::Idle,
        _ => return None,
    };
    let timer = Timer {
        name: id.strip_suffix(".timer")?.to_owned(),
        state,
        origin: origin(id),
        starts: Some(starts.to_owned()).filter(|starts| !starts.is_empty()),
        next_ms: None,
        last_ms: None,
    };
    Some(Some((id.to_owned(), Some(timer))))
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

    fn shown(id: &str, load: &str, state: &str, starts: &str) -> String {
        let (active, sub) = state.split_once('/').unwrap();
        format!(
            "Unit={starts}\nId={id}.timer\nLoadState={load}\nActiveState={active}\n\
             SubState={sub}\n"
        )
    }

    fn listed(id: &str, next: &str, last: &str) -> String {
        format!(
            "{{\"next\":{next},\"left\":{next},\"last\":{last},\"passed\":1,\
             \"unit\":\"{id}.timer\",\"activates\":null}}"
        )
    }

    fn found(shown: &[String], listed: &[String]) -> FoundTimers {
        parse_timers(&shown.join("\n"), &format!("[{}]\n", listed.join(",")))
    }

    #[test]
    fn it_reads_the_state_and_the_moments_of_each_timer() {
        let shown = [
            shown("backup", "loaded", "active/waiting", "backup.service"),
            shown("sync", "loaded", "active/running", "other.target"),
            // Nothing says when, such as for one that waits until the clock is changed.
            shown("clock", "loaded", "active/waiting", "clock.service"),
            shown("once", "loaded", "active/elapsed", "once.service"),
            shown("lost", "loaded", "failed/failed", "lost.service"),
            shown("systemd-tmpfiles-clean", "loaded", "inactive/dead", ""),
            shown(r"a\x2db", "loaded", "active/waiting", "b.service"),
            shown("gone", "not-found", "inactive/dead", ""),
            shown("off", "masked", "inactive/dead", ""),
            shown("still", "masked", "active/waiting", "still.service"),
        ];
        let listed = [
            listed("backup", "1767229200000999", "1767142800000000"),
            listed("sync", "null", "1767142800000000"),
            listed("clock", "null", "0"),
            listed("once", "null", "1767142800000000"),
            listed("lost", "null", "null"),
            listed("systemd-tmpfiles-clean", "null", "0"),
            listed(r"a\\x2db", "1767229200000000", "0"),
            listed("still", "1767229200000000", "0"),
            listed("gone", "null", "0"),
            listed("off", "null", "0"),
        ];
        let (timers, problems) = found(&shown, &listed).unwrap();
        assert!(problems.is_empty());
        let short: Vec<_> = timers
            .iter()
            .map(|t| (&*t.name, t.state, t.starts.as_deref(), t.next_ms, t.last_ms))
            .collect();
        let (next, last) = (Some(1_767_229_200_000), Some(1_767_142_800_000));
        use TimerState::*;
        assert_eq!(
            short,
            [
                ("backup", Waiting, Some("backup.service"), next, last),
                ("sync", Running, Some("other.target"), None, last),
                ("clock", Waiting, Some("clock.service"), None, None),
                ("once", Elapsed, Some("once.service"), None, last),
                ("lost", Failed, Some("lost.service"), None, None),
                ("systemd-tmpfiles-clean", Idle, None, None, None),
                (r"a\x2db", Waiting, Some("b.service"), next, None),
                ("still", Waiting, Some("still.service"), next, None),
            ]
        );
        let system = timers.iter().filter(|t| t.origin == Origin::System);
        assert_eq!(system.count(), 1);
        assert_eq!(found(&[], &[]).unwrap(), (vec![], Problems::default()));
    }

    #[test]
    fn a_timer_that_only_one_of_the_answers_has_is_a_problem() {
        let shown = [shown("new", "loaded", "active/waiting", "new.service")];
        let (timers, problems) = found(&shown, &[]).unwrap();
        assert_eq!((timers.len(), timers[0].next_ms), (1, None));
        assert!(!problems.is_empty());
        // So an answer that leaves some out is never all that there is.
        let (timers, problems) = found(&[], &[listed("old", "null", "0")]).unwrap();
        assert!(timers.is_empty() && !problems.is_empty());
    }

    #[test]
    fn timers_in_another_form_are_no_empty_list() {
        let good = shown("a", "loaded", "active/waiting", "a.service");
        let row = listed("a", "1", "0");
        assert!(found(std::slice::from_ref(&good), std::slice::from_ref(&row)).is_ok());
        for listed in [
            // An older version, and one with nothing to say.
            "NEXT LEFT LAST PASSED UNIT ACTIVATES\n\n0 timers listed.\n".to_owned(),
            String::new(),
            "{}".into(),
            format!("[{}]", row.replace("\"next\"", "\"then\"")),
            format!("[{}]", row.replace("\"last\":0", "\"last\":\"never\"")),
            format!("[{}]", row.replace("\"unit\"", "\"name\"")),
        ] {
            let error = parse_timers(&good, &listed).unwrap_err();
            assert_eq!(error.code, ErrorCode::Internal, "{listed}");
        }
        for shown in [
            "nothing".to_owned(),
            good.replace("Unit=", "Starts="),
            good.replace("waiting", "sleeping"),
            good.replace("a.timer", "a.service"),
        ] {
            let error = found(std::slice::from_ref(&shown), &[]).unwrap_err();
            assert_eq!(error.code, ErrorCode::Internal, "{shown}");
        }
    }
}
