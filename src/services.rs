//! What works in the background on this computer: the services of the system and of
//! the user, as `launchd` or `systemd` knows them, and the containers of Docker.
//! Fleet asks for no arguments and no environment, because those can hold secrets.

use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::contract::{Message, Room};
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
}

impl Message for Services {
    const SCHEMA: &'static str = "fleet.services";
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
    /// When Docker starts it again by itself, such as `always`.
    pub restart: String,
    /// What can be reached from outside the container.
    pub ports: Vec<Port>,
}

/// How long Docker gets for everything. The others get less than what is left of the 30
/// seconds that another computer waits, so a Docker that hangs does not hide them.
const DOCKER: Duration = Duration::from_secs(12);

/// Looks at all three now.
pub fn read(
    here: &Here<'_>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<Services, Error> {
    // If not all fits, containers are missed most and the system least.
    let mut room = Room::default();
    tell(Progress::default())?;
    let docker = containers(here, &mut room, tell)?;
    tell(Progress::default())?;
    let user = units((here.clock)(), manager::user, &mut room)?;
    tell(Progress::default())?;
    let system = units((here.clock)(), manager::system, &mut room)?;
    Ok(Services {
        now_ms: (here.clock)(),
        system,
        user,
        docker,
    })
}

/// Nobody has this here, so there is nothing to read. That is no failure.
struct Nobody(Error);

type Found = Result<Vec<Service>, Error>;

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
    Ok(Source::new(at, units, cut(services_left_out)))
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
    Ok(Source::new(at, containers, cut(containers_left_out)))
}

fn cut(left_out: u32) -> Problems {
    let mut problems = Problems::default();
    if left_out > 0 {
        let message = format!("there are {left_out} more than fit in one answer");
        problems.add(Error::new(ErrorCode::MessageTooLarge, message));
    }
    problems
}

/// The folder in which the session of this user has what it needs, if there is one.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn session_folder(uid: u32) -> Option<std::path::PathBuf> {
    let folder = Path::new("/run/user").join(uid.to_string());
    folder.join("bus").exists().then_some(folder)
}
