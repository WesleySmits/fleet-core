//! `launchctl print`. macOS has no other way to ask for all services of a domain.
//! What it prints is for people and can change, so an answer without the list is an
//! error and never an empty list.

use std::time::Duration;

use super::{FindTimers, Found, Nobody, Origin, Service, ServiceState};
use crate::error::{Error, ErrorCode};
use crate::tool::Tool;

const LAUNCHCTL: &str = "/bin/launchctl";

/// What starts at a moment is a service here.
pub const TIMERS: Option<FindTimers> = None;

pub fn system() -> Result<Found, Nobody> {
    print("system")
}

/// The session with windows of this user, and what runs for the user without one.
pub fn user() -> Result<Found, Nobody> {
    let uid = rustix::process::getuid().as_raw();
    let [windows, always] = ["gui", "user"].map(|domain| print(&format!("{domain}/{uid}")));
    match (windows, always) {
        (Ok(windows), Ok(always)) => Ok(windows.and_then(|first| Ok(joined(first, always?)))),
        (Ok(found), Err(_)) | (Err(_), Ok(found)) => Ok(found),
        (Err(nobody), Err(_)) => Err(nobody),
    }
}

/// One that is in both counts once: as it runs, or else as it went wrong.
fn joined(mut services: Vec<Service>, others: Vec<Service>) -> Vec<Service> {
    for other in others {
        match services.iter_mut().find(|known| known.name == other.name) {
            Some(known) if other.state < known.state => *known = other,
            Some(_) => {}
            None => services.push(other),
        }
    }
    services
}

fn print(domain: &str) -> Result<Found, Nobody> {
    let tool = Tool::new(LAUNCHCTL).args(["print", domain]);
    let told = match tool.limit(Duration::from_secs(5)).run() {
        Ok(told) => told,
        Err(e) => return Ok(Err(e)),
    };
    if told.code != Some(0) && told.errors.contains("Could not find domain") {
        let message = "this user is not logged in on this computer, so there is \
                       no session with services";
        return Err(Nobody(Error::new(ErrorCode::NotReachable, message)));
    }
    Ok(told
        .success()
        .and_then(|output| parse(&String::from_utf8_lossy(&output))))
}

/// The lines between `services = {` and its end: a process, how it ended the last
/// time, and the name. There is much more around it, also the environment.
fn parse(text: &str) -> Found {
    let strange = || {
        let message = "launchctl gave an answer that Fleet does not understand";
        Error::new(ErrorCode::Internal, message)
    };
    let mut lines = text.lines();
    lines
        .find(|line| *line == "\tservices = {")
        .ok_or_else(strange)?;
    let mut services = Vec::new();
    for line in lines {
        if line == "\t}" {
            return Ok(services);
        }
        services.push(service(line).ok_or_else(strange)?);
    }
    Err(strange())
}

fn service(line: &str) -> Option<Service> {
    let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
    let (ended, name) = rest.trim_start().split_once(char::is_whitespace)?;
    let (pid, name) = (pid.parse::<u32>().ok()?, name.trim());
    let pid = Some(pid).filter(|pid| *pid > 0);
    // `-` if it never ended, and `(pe)` if macOS decides when it starts.
    let last_exit = ended.parse().ok();
    let state = match (pid, last_exit) {
        (Some(_), _) => ServiceState::Running,
        (None, None | Some(0)) => ServiceState::Idle,
        (None, Some(_)) => ServiceState::Failed,
    };
    let origin = if name.starts_with("application.") {
        Origin::App
    } else if ["com.apple.", "com.openssh."]
        .iter()
        .any(|own| name.starts_with(own))
    {
        Origin::System
    } else {
        Origin::Other
    };
    (!name.is_empty()).then(|| Service {
        name: name.to_owned(),
        state,
        origin,
        pid,
        last_exit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_service_of_both_sessions_counts_once() {
        let service = |name: &str, pid: Option<u32>| Service {
            name: name.into(),
            state: match pid {
                Some(_) => ServiceState::Running,
                None => ServiceState::Idle,
            },
            origin: Origin::Other,
            pid,
            last_exit: None,
        };
        let failed = || Service {
            state: ServiceState::Failed,
            ..service("d", None)
        };
        let windows = vec![
            service("a", None),
            service("b", Some(1)),
            service("d", None),
        ];
        let always = vec![
            service("a", Some(2)),
            service("b", None),
            service("c", None),
            failed(),
        ];
        let all = [
            service("a", Some(2)),
            service("b", Some(1)),
            failed(),
            service("c", None),
        ];
        assert_eq!(joined(windows, always), all);
    }

    const PRINTED: &str = "gui/501 = {\n\ttype = login\n\tenvironment = {\n\t\tKEY => value\n\t}\n\n\
        \tservices = {\n\
        \t\t   98658      - \tapplication.com.example.Editor.1152.1153\n\
        \t\t     561     -9 \tcom.example.sync\n\
        \t\t       0   (pe) \tcom.apple.example\n\
        \t\t       0      0 \tcom.example.nightly\n\
        \t\t       0    126 \tcom.example.with a space\n\
        \t}\n\n\tunmanaged processes = {\n\t\tcom.apple.other = {\n\t\t}\n\t}\n}\n";

    #[test]
    fn it_reads_the_services_and_nothing_around_them() {
        let services = parse(PRINTED).unwrap();
        let short: Vec<_> = services
            .iter()
            .map(|s| (&*s.name, s.state, s.origin, s.pid, s.last_exit))
            .collect();
        use ServiceState::*;
        let app = "application.com.example.Editor.1152.1153";
        assert_eq!(
            short,
            [
                (app, Running, Origin::App, Some(98658), None),
                (
                    "com.example.sync",
                    Running,
                    Origin::Other,
                    Some(561),
                    Some(-9)
                ),
                ("com.apple.example", Idle, Origin::System, None, None),
                ("com.example.nightly", Idle, Origin::Other, None, Some(0)),
                (
                    "com.example.with a space",
                    Failed,
                    Origin::Other,
                    None,
                    Some(126)
                ),
            ]
        );
    }

    #[test]
    fn an_answer_in_another_form_is_no_empty_list() {
        for text in [
            "",
            "gui/501 = {\n}\n",
            "\tservices = {\n\t\t   561      - \tcom.example.sync\n",
            "\tservices = {\n\t\tcom.example.sync running\n\t}\n",
        ] {
            assert_eq!(parse(text).unwrap_err().code, ErrorCode::Internal, "{text}");
        }
        assert_eq!(parse("\tservices = {\n\t}\n").unwrap(), []);
    }
}
