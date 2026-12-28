//! A timer of this user and the service that it starts. Its time stands still while the
//! computer sleeps, and it does not wake it.

use std::path::{Path, PathBuf};

use super::{Command, EVERY_S};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::services::session_folder;
use crate::tool::{self, Tool};

const TIMER: &str = "fleet-monitor.timer";
const SERVICE: &str = "fleet-monitor.service";
const FOLDER: &str = ".config/systemd/user";
const SYSTEMCTL: [&str; 2] = ["/usr/bin/systemctl", "/bin/systemctl"];
const LOGINCTL: [&str; 2] = ["/usr/bin/loginctl", "/bin/loginctl"];

pub const COMMENT: (&str, &str) = ("#", "");

/// The service comes first, so that there is never a timer without one.
pub fn places(home: &Path) -> Vec<PathBuf> {
    let folder = home.join(FOLDER);
    vec![folder.join(SERVICE), folder.join(TIMER)]
}

/// `systemctl enable` makes it. Only `systemctl disable` removes it, and that needs a
/// session.
pub fn links(home: &Path) -> Vec<PathBuf> {
    let folder = home.join(FOLDER).join("timers.target.wants");
    vec![folder.join(TIMER)]
}

/// A line in the journal for each start would be more than 4000 a day, so only
/// what goes wrong is there.
pub fn bodies(command: &Command<'_>) -> Vec<String> {
    let program = command.program;
    let root = command.root.map_or(String::new(), |root| {
        format!("Environment=\"FLEET_HOME={root}\"\n")
    });
    let service = format!(
        "[Unit]\n\
         Description=Measure this computer once for Fleet\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart=\"{program}\" monitor once\n\
         {root}\
         StandardOutput=null\n\
         LogLevelMax=notice\n\
         Nice=10\n\
         TimeoutStartSec=30\n"
    );
    let timer = format!(
        "[Unit]\n\
         Description=Measure this computer now and then for Fleet\n\
         \n\
         [Timer]\n\
         OnActiveSec=0\n\
         OnUnitActiveSec={EVERY_S}\n\
         AccuracySec=5\n\
         \n\
         [Install]\n\
         WantedBy=timers.target\n"
    );
    vec![service, timer]
}

pub fn program(body: &str) -> Option<String> {
    let line = body
        .lines()
        .find_map(|line| line.strip_prefix("ExecStart=\""))?;
    Some(line.split_once('"')?.0.to_owned())
}

/// Not if this user may have services without a login, which is called lingering.
pub fn needs_login() -> Option<bool> {
    let uid = rustix::process::getuid().as_raw().to_string();
    let loginctl = tool::first(&LOGINCTL.map(crash::stand_in)).ok()?.to_owned();
    let told = Tool::new(loginctl)
        .args(["show-user", &uid, "--property=Linger"])
        .run();
    let output = told.and_then(|told| told.success()).ok()?;
    match String::from_utf8_lossy(&output).trim() {
        "Linger=yes" => Some(false),
        "Linger=no" => Some(true),
        _ => None,
    }
}

fn ask(args: &[&str]) -> Result<String, Error> {
    let uid = rustix::process::getuid().as_raw();
    let session = crash::stand_ins().or_else(|| session_folder(uid));
    let session = session.ok_or_else(|| {
        let message = "this user has no session of systemd on this computer";
        Error::new(ErrorCode::NotReachable, message)
    })?;
    let output = Tool::new(tool::first(&SYSTEMCTL.map(crash::stand_in))?)
        .env("XDG_RUNTIME_DIR", session)
        .args(["--user"])
        .args(args)
        .run()?
        .success()?;
    Ok(String::from_utf8_lossy(&output).into_owned())
}

/// Whether the timer waits now and will do so after the next start of the computer.
/// One without the other is not on, and [`is_scheduled`] says so for both.
fn timer() -> Result<(bool, bool), Error> {
    let shown = ask(&["show", "--property=ActiveState,UnitFileState", TIMER])?;
    let value = |name: &str| {
        let mut lines = shown.lines().filter_map(|line| line.split_once('='));
        lines.find(|(key, _)| *key == name).map(|(_, value)| value)
    };
    let active = value("ActiveState").ok_or_else(|| {
        let message = "systemctl gave an answer that Fleet does not understand";
        Error::new(ErrorCode::Internal, message)
    })?;
    Ok((
        active == "active",
        value("UnitFileState") == Some("enabled"),
    ))
}

pub fn is_scheduled() -> Result<bool, Error> {
    let (is_active, is_enabled) = timer()?;
    Ok(is_active && is_enabled)
}

pub fn schedule(_home: &Path) -> Result<(), Error> {
    ask(&["daemon-reload"])?;
    crash::point("before systemd gets the timer");
    ask(&["enable", "--now", TIMER])?;
    crash::point("after systemd got the timer");
    Ok(())
}

/// One that is not there is fine.
pub fn unschedule() -> Result<(), Error> {
    let (is_active, is_enabled) = timer()?;
    crash::point("before systemd stops the timer");
    if is_enabled {
        ask(&["disable", TIMER])?;
    }
    if is_active {
        ask(&["stop", TIMER, SERVICE])?;
    }
    crash::point("after systemd stopped the timer");
    Ok(())
}

/// Has it forget the files that are gone. Without a session there is nobody who knows
/// them.
pub fn cleared() -> Result<(), Error> {
    match ask(&["daemon-reload"]) {
        Err(e) if !super::is_absent(&e) => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_comes_back_from_the_file_as_it_was() {
        let command = Command {
            program: "/home/example/a b/fleet",
            root: Some("/srv/x y"),
        };
        let bodies = bodies(&command);
        assert_eq!(program(&bodies[0]).as_deref(), Some(command.program));
        assert!(bodies[0].contains("\nEnvironment=\"FLEET_HOME=/srv/x y\"\n"));
        assert_eq!(program(&bodies[1]), None);
    }
}
