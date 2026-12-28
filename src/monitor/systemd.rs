//! A timer of this user and the service that it starts. Its time stands still while the
//! computer sleeps, and it does not wake it.

use std::path::{Path, PathBuf};

use super::{Command, EVERY_S, Scheduled, is_same, not_ours};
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
/// session. With each comes the file that it has to point to.
pub fn links(home: &Path) -> Vec<(PathBuf, PathBuf)> {
    let folder = home.join(FOLDER);
    let link = folder.join("timers.target.wants").join(TIMER);
    vec![(link, folder.join(TIMER))]
}

/// A line in the journal for each start would be more than 4000 a day, so only
/// what goes wrong is there, with what Fleet says about it.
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
         StandardError=journal\n\
         SyslogLevel=err\n\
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
/// An error if
/// systemd has one of the two units from another file.
fn timer(home: &Path) -> Result<(bool, bool), Error> {
    for ours in places(home) {
        let name = ours.file_name().unwrap_or_default().to_string_lossy();
        let from = property("FragmentPath", &name)?;
        if !from.is_empty() && !is_same(&ours, Path::new(&from)) {
            return Err(not_ours(&from));
        }
    }
    let state = property("UnitFileState", TIMER)?;
    Ok((is_active(TIMER)?, state == "enabled"))
}

/// Empty for a unit that systemd does not know.
fn property(name: &str, unit: &str) -> Result<String, Error> {
    let shown = ask(&["show", &format!("--property={name}"), unit])?;
    let value = shown.trim().strip_prefix(name);
    let value = value.and_then(|value| value.strip_prefix('='));
    value.map(str::to_owned).ok_or_else(|| {
        let message = "systemctl gave an answer that Fleet does not understand";
        Error::new(ErrorCode::Internal, message)
    })
}

/// A service that runs now is still starting for systemd, because it ends by itself.
fn is_active(unit: &str) -> Result<bool, Error> {
    let state = property("ActiveState", unit)?;
    Ok(!matches!(state.as_str(), "inactive" | "failed"))
}

pub fn scheduled(home: &Path) -> Result<Scheduled, Error> {
    Ok(match timer(home)? {
        (true, true) => Scheduled::Yes,
        (false, false) => Scheduled::No,
        _ => Scheduled::Partly,
    })
}

pub fn schedule(_home: &Path) -> Result<(), Error> {
    ask(&["daemon-reload"])?;
    crash::point("before systemd gets the timer");
    ask(&["enable", "--now", TIMER])?;
    crash::point("after systemd got the timer");
    Ok(())
}

/// One that is not there is fine.
pub fn unschedule(home: &Path) -> Result<(), Error> {
    // Until then it goes by files that can be gone, and refuses to forget those.
    ask(&["daemon-reload"])?;
    let (is_waiting, is_enabled) = timer(home)?;
    crash::point("before systemd stops the timer");
    if is_enabled {
        ask(&["disable", TIMER])?;
    }
    if is_waiting {
        ask(&["stop", TIMER])?;
    }
    if is_active(SERVICE)? {
        ask(&["stop", SERVICE])?;
    }
    // Or systemd goes on to show a service that is gone.
    if property("ActiveState", SERVICE)? == "failed" {
        ask(&["reset-failed", SERVICE])?;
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
