//! What works in the background on this computer: the services of the system and of
//! the user, as `launchd` or `systemd` knows them, the timers of `systemd`, and the
//! containers of Docker.
//! Fleet asks for no arguments and no environment, because those can hold secrets.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::contract::{Message, Room, Version};
use crate::docker::{Docker, Port};
use crate::error::{Error, ErrorCode};
use crate::look::{Here, Progress};
use crate::model::{Millis, Problems, Source};

#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod launchd;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod systemd;

#[cfg(target_os = "macos")]
use launchd as manager;
#[cfg(target_os = "linux")]
use systemd as manager;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Services {
    pub now_ms: Millis,
    /// Those of the computer itself.
    pub system: Source<Units>,
    /// Those of the user who is asked, for as long as that user is logged in.
    pub user: Source<Units>,
    pub docker: Source<Containers>,
    /// Only where `systemd` is the manager, because `launchd` has none apart from its
    /// services. An older Fleet says nothing about them either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timers: Option<Timers>,
}

impl Message for Services {
    const SCHEMA: &'static str = "fleet.services";
    /// 1.1: `timers`. 1.2: `state` of a container.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl Services {
    /// With the state of each container. Only for what is printed: an older Fleet on another
    /// computer would refuse an answer that has it, and one from there does not have it.
    pub fn judged(mut self) -> Self {
        if let Some(docker) = self.docker.data_mut() {
            for one in &mut docker.containers {
                one.state = Some(ContainerState::of(&one.status));
            }
        }
        self
    }
}

/// What runs comes first, then what failed. Each group is by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Units {
    pub services: Vec<Service>,
    /// How many did not fit in the document.
    pub services_left_out: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub name: String,
    pub state: ServiceState,
    pub origin: Origin,
    /// Of its main process, if it runs.
    pub pid: Option<u32>,
    /// How it ended the last time, if that is known.
    pub last_exit: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceState {
    Running,
    /// It does not run, and its last time went wrong.
    Failed,
    /// It does not run, and nothing says that this is wrong. Many only start when
    /// something needs them.
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Origin {
    /// Part of the operating system, going by its name.
    System,
    /// A program with windows that somebody opened. macOS keeps those here too.
    App,
    Other,
}

/// They start something at a moment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timers {
    pub system: Source<TimerUnits>,
    pub user: Source<TimerUnits>,
}

/// In the order of their states. Each group is by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimerUnits {
    pub timers: Vec<Timer>,
    pub timers_left_out: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timer {
    pub name: String,
    pub state: TimerState,
    pub origin: Origin,
    /// The unit that it starts, with its whole name.
    pub starts: Option<String>,
    /// When it goes off. `None` if no moment is known.
    pub next_ms: Option<Millis>,
    /// When it went off. `None` if `systemd` does not remember that.
    pub last_ms: Option<Millis>,
}

/// About the timer itself. How its work ended is in the state of the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TimerState {
    /// What it starts is active now.
    Running,
    Waiting,
    /// It could not start its unit, and does not go on.
    Failed,
    /// It is on, but no moment is left at which it goes off.
    Elapsed,
    /// It is not on.
    Idle,
}

/// Those that run come first. Each group is by name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Containers {
    pub containers: Vec<Container>,
    pub containers_left_out: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub is_running: bool,
    /// The word of Docker, such as `running`, `paused` or `exited`.
    pub status: String,
    /// See [`Services::judged`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ContainerState>,
    /// When Docker starts it again by itself, such as `always`.
    pub restart: String,
    /// What can be reached from outside the container.
    pub ports: Vec<Port>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ContainerState {
    Running,
    /// Somebody paused it. It holds its memory and does nothing.
    Paused,
    /// It ended, and Docker is starting it again.
    Restarting,
    /// It does not run, and that says nothing about why.
    Stopped,
    /// Docker could not stop or remove it completely.
    Failed,
    /// Docker has a word for it that Fleet does not know.
    Unknown,
}

impl ContainerState {
    /// From the word of Docker, because it calls all of the first three running.
    fn of(status: &str) -> Self {
        match status {
            "running" => Self::Running,
            "paused" => Self::Paused,
            "restarting" => Self::Restarting,
            "created" | "exited" | "removing" => Self::Stopped,
            "dead" => Self::Failed,
            _ => Self::Unknown,
        }
    }
}

/// How long Docker gets for everything. The others get less than what is left of the 30
/// seconds that another computer waits, so a Docker that hangs does not hide them.
const DOCKER: Duration = Duration::from_secs(12);

/// Looks at all of them now.
pub fn read(
    here: &Here<'_>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Services, Error> {
    // If not all fits, containers are missed most and the timers of the system least.
    let mut room = Room::default();
    tell(Progress::default())?;
    let docker = containers(here, &mut room, tell)?;
    tell(Progress::default())?;
    let user = units((here.clock)(), manager::user, &mut room)?;
    tell(Progress::default())?;
    let system = units((here.clock)(), manager::system, &mut room)?;
    let timers = match manager::TIMERS {
        None => None,
        Some(find) => {
            tell(Progress::default())?;
            let user = timers((here.clock)(), find.user, &mut room)?;
            tell(Progress::default())?;
            let system = timers((here.clock)(), find.system, &mut room)?;
            Some(Timers { system, user })
        }
    };
    Ok(Services {
        now_ms: (here.clock)(),
        system,
        user,
        docker,
        timers,
    })
}

/// Nobody has this here, so there is nothing to read. That is no failure.
struct Nobody(Error);

type Found = Result<Vec<Service>, Error>;

/// The timers, and what is not known about them.
type FoundTimers = Result<(Vec<Timer>, Problems), Error>;

/// How a manager that has timers finds them.
struct FindTimers {
    system: fn() -> Result<FoundTimers, Nobody>,
    user: fn() -> Result<FoundTimers, Nobody>,
}

fn units(
    at: Millis,
    find: fn() -> Result<Found, Nobody>,
    room: &mut Room,
) -> Result<Source<Units>, Error> {
    let mut services = match find() {
        Err(Nobody(why)) => return Ok(Source::absent(at, why)),
        Ok(Err(e)) => return Ok(Source::without(at, e)),
        Ok(Ok(services)) => services,
    };
    services.sort_by(|a, b| (a.state, &a.name).cmp(&(b.state, &b.name)));
    let services_left_out = room.fit(&mut services)?;
    let units = Units {
        services,
        services_left_out,
    };
    let problems = cut(Problems::default(), services_left_out);
    Ok(Source::new(at, units, problems))
}

fn timers(
    at: Millis,
    find: fn() -> Result<FoundTimers, Nobody>,
    room: &mut Room,
) -> Result<Source<TimerUnits>, Error> {
    let (mut timers, problems) = match find() {
        Err(Nobody(why)) => return Ok(Source::absent(at, why)),
        Ok(Err(e)) => return Ok(Source::without(at, e)),
        Ok(Ok(found)) => found,
    };
    timers.sort_by(|a, b| (a.state, &a.name).cmp(&(b.state, &b.name)));
    let timers_left_out = room.fit(&mut timers)?;
    let units = TimerUnits {
        timers,
        timers_left_out,
    };
    Ok(Source::new(at, units, cut(problems, timers_left_out)))
}

fn containers(
    here: &Here<'_>,
    room: &mut Room,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Source<Containers>, Error> {
    let at = (here.clock)();
    let docker = Docker::find_by(here.home, Some(Instant::now() + DOCKER));
    tell(Progress::default())?;
    let found = match docker.and_then(|docker| docker.containers()) {
        Ok(found) => found,
        // It is about another computer, and this one has none that `docker` uses.
        Err(e) if e.code == ErrorCode::WrongTarget => return Ok(Source::absent(at, e)),
        Err(e) => return Ok(Source::without(at, e)),
    };
    let mut containers: Vec<_> = found
        .into_iter()
        .map(|container| Container {
            id: container.id,
            name: container.name,
            image: container.image,
            is_running: container.is_running,
            status: container.status,
            state: None,
            restart: container.restart,
            ports: container.ports,
        })
        .collect();
    containers.sort_by(|a, b| (!a.is_running, &a.name).cmp(&(!b.is_running, &b.name)));
    let containers_left_out = room.fit(&mut containers)?;
    let containers = Containers {
        containers,
        containers_left_out,
    };
    let problems = cut(Problems::default(), containers_left_out);
    Ok(Source::new(at, containers, problems))
}

/// Adds that some did not fit, if that is so.
fn cut(mut problems: Problems, left_out: u32) -> Problems {
    if left_out > 0 {
        let message = format!("there are {left_out} more than fit in one answer");
        problems.add(Error::new(ErrorCode::MessageTooLarge, message));
    }
    problems
}

/// The folder in which the session of this user has what it needs, if there is one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn session_folder(uid: u32) -> Option<std::path::PathBuf> {
    let folder = Path::new("/run/user").join(uid.to_string());
    folder.join("bus").exists().then_some(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::LIMIT;

    #[test]
    fn everything_together_fits_in_the_time_that_another_computer_waits() {
        // The system and the user. For the timers there are two questions each.
        let all = DOCKER + 2 * systemd::SERVICES + 4 * systemd::TIMER;
        assert!(all + Duration::from_secs(1) < LIMIT, "{all:?}");
    }

    fn four_timers() -> Result<FoundTimers, Nobody> {
        let timer = |(name, state): (&str, TimerState)| Timer {
            name: name.into(),
            state,
            origin: Origin::Other,
            starts: Some("x".repeat(400_000)),
            next_ms: None,
            last_ms: None,
        };
        use TimerState::*;
        let all = [("b", Idle), ("c", Waiting), ("a", Waiting), ("d", Running)];
        Ok(Ok((all.map(timer).into(), Problems::default())))
    }

    #[test]
    fn a_user_without_a_session_is_not_one_without_timers() {
        use crate::model::SourceState::{Absent, Failed};
        fn error() -> Error {
            Error::new(ErrorCode::NotReachable, "no session")
        }
        let mut room = Room::default();
        let found = timers(5, || Err(Nobody(error())), &mut room).unwrap();
        assert_eq!((found.state(), found.data()), (Absent, None));
        // Nor is one whose session gives no answer.
        let found = timers(5, || Ok(Err(error())), &mut room).unwrap();
        assert_eq!((found.state(), found.data()), (Failed, None));
    }

    #[test]
    fn a_long_list_of_timers_says_how_many_are_missing() {
        let found = timers(5, four_timers, &mut Room::default()).unwrap();
        assert_eq!(found.state(), crate::model::SourceState::Partial);
        let units = found.data().unwrap();
        assert_eq!((&*units.timers[0].name, units.timers.len()), ("d", 1));
        assert_eq!(units.timers_left_out, 3);
    }
}
