//! A LaunchAgent of this user. `launchd` starts nothing while the Mac sleeps and does not
//! wake it. What it missed is not made up for: it goes on with the next interval.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use super::{Command, EVERY_S, Scheduled, is_same, not_ours};
use crate::crash;
use crate::error::{Error, ErrorCode};
use crate::plist;
use crate::tool::{Told, Tool};

const LABEL: &str = "fleet-core.monitor";
const LAUNCHCTL: &str = "/bin/launchctl";

/// How long the job gets to end after `launchctl` said that it will.
const END: Duration = Duration::from_secs(10);

pub const COMMENT: (&str, &str) = ("<!--", " -->");

pub fn places(home: &Path) -> Vec<PathBuf> {
    let name = format!("Library/LaunchAgents/{LABEL}.plist");
    vec![home.join(name)]
}

pub fn links(_home: &Path) -> Vec<(PathBuf, PathBuf)> {
    Vec::new()
}

/// Without a path for its output, that goes nowhere.
pub fn bodies(command: &Command<'_>) -> Vec<String> {
    let root = command.root.map_or(String::new(), |root| {
        format!(
            "\t<key>EnvironmentVariables</key>\n\
             \t<dict>\n\
             \t\t<key>FLEET_HOME</key>\n\
             \t\t<string>{}</string>\n\
             \t</dict>\n",
            escaped(root)
        )
    });
    let program = escaped(command.program);
    vec![format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{LABEL}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         \t\t<string>{program}</string>\n\
         \t\t<string>monitor</string>\n\
         \t\t<string>once</string>\n\
         \t</array>\n\
         {root}\
         \t<key>ProcessType</key>\n\
         \t<string>Background</string>\n\
         \t<key>RunAtLoad</key>\n\
         \t<true/>\n\
         \t<key>StartInterval</key>\n\
         \t<integer>{EVERY_S}</integer>\n\
         </dict>\n\
         </plist>\n"
    )]
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn program(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Agent {
        program_arguments: Vec<String>,
    }
    let agent: Agent = plist::read("Fleet", body.as_bytes()).ok()?;
    agent.program_arguments.into_iter().next()
}

/// macOS starts it at the login of this user, and ends it at the end of that session.
pub fn needs_login() -> Option<bool> {
    Some(true)
}

fn domain() -> String {
    format!("gui/{}", rustix::process::getuid().as_raw())
}

fn job() -> String {
    format!("{}/{LABEL}", domain())
}

fn ask(args: &[&str]) -> Result<Told, Error> {
    let program = crash::stand_in(LAUNCHCTL);
    let told = Tool::new(program).args(args).run()?;
    if told.code != Some(0) && told.errors.contains("Could not find domain") {
        let message = "this user is not logged in on the screen of this Mac, so macOS \
                       starts nothing for them";
        return Err(Error::new(ErrorCode::NotReachable, message));
    }
    Ok(told)
}

/// An error if it has a job with this name that comes from another file.
fn is_scheduled(home: &Path) -> Result<bool, Error> {
    let told = ask(&["print", &job()])?;
    if told.code != Some(0) && told.errors.contains("Could not find service") {
        return Ok(false);
    }
    let output = told.success()?;
    let output = String::from_utf8_lossy(&output);
    let from = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("path = "));
    let from = from.ok_or_else(|| {
        let message = "launchctl gave an answer that Fleet does not understand";
        Error::new(ErrorCode::Internal, message)
    })?;
    match places(home)
        .iter()
        .any(|ours| is_same(ours, Path::new(from)))
    {
        true => Ok(true),
        false => Err(not_ours(from)),
    }
}

pub fn scheduled(home: &Path) -> Result<Scheduled, Error> {
    Ok(match is_scheduled(home)? {
        true => Scheduled::Yes,
        false => Scheduled::No,
    })
}

pub fn schedule(home: &Path) -> Result<(), Error> {
    // It could have been turned off by name, and then macOS refuses it.
    ask(&["enable", &job()])?.success()?;
    let domain = domain();
    for path in places(home) {
        crash::point("before launchd gets the job");
        ask(&["bootstrap", &domain, &path.to_string_lossy()])?.success()?;
        crash::point("after launchd got the job");
    }
    Ok(())
}

/// One that is not there is fine.
pub fn unschedule(home: &Path) -> Result<(), Error> {
    if !is_scheduled(home)? {
        return Ok(());
    }
    crash::point("before launchd forgets the job");
    let told = ask(&["bootout", &job()])?;
    crash::point("after launchd forgot the job");
    // It can answer before the job has ended, also with an error that says so.
    let end = Instant::now() + END;
    while is_scheduled(home)? {
        if Instant::now() > end {
            told.success()?;
            let message = "launchd does not end the measurement";
            return Err(Error::new(ErrorCode::TimedOut, message));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn cleared() -> Result<(), Error> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_comes_back_from_the_file_as_it_was() {
        let command = Command {
            program: "/Users/example/a <&> b/fleet",
            root: Some("/Volumes/Example/x & y"),
        };
        let bodies = bodies(&command);
        assert_eq!(program(&bodies[0]).as_deref(), Some(command.program));
        assert!(bodies[0].contains("<string>/Volumes/Example/x &amp; y</string>"));
        assert_eq!(program("<plist>"), None);
    }
}
