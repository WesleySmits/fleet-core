//! What Docker on this computer says, through its own program. Only a Docker that
//! listens here counts: what another computer runs is not on this one.

use std::collections::{BTreeMap, BTreeSet};
use std::env::var_os;
use std::ffi::OsStr;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode, quoted};
use crate::tool::{self, Tool};

/// Below the home folder. These come first, because Docker Desktop puts it there if
/// it may not write in a folder of the system.
const AT_HOME: [&str; 2] = [".docker/bin/docker", ".orbstack/bin/docker"];
const PLACES: [&str; 4] = [
    "/usr/local/bin/docker",
    "/opt/homebrew/bin/docker",
    "/usr/bin/docker",
    "/Applications/Docker.app/Contents/Resources/bin/docker",
];

/// For one question.
const LIMIT: Duration = Duration::from_secs(6);

/// How long Docker gets to stop a container after the container itself had its time.
const MARGIN: Duration = Duration::from_secs(30);

/// The fields that Fleet asks for, and no others: the environment and the arguments
/// of a container can hold secrets. The last one is often not there at all.
const FIELDS: &str = "[{{json .Id}},{{json .Name}},{{json .Config.Image}},\
                      {{json .State.Status}},{{json .NetworkSettings.Ports}},\
                      {{json .State.Running}},{{json .HostConfig.AutoRemove}},\
                      {{json .HostConfig.RestartPolicy.Name}},{{json (index .Config \"StopTimeout\")}}]";

/// The same for what a container mounts. The settings of a volume can hold a password, so of
/// those Fleet asks only where it is.
const MOUNTS: &str = "[{{json .Id}},{{json .Name}},{{json .State.Running}},\
                      [{{range $i, $m := .Mounts}}{{if $i}},{{end}}\
                      [{{json $m.Type}},{{json $m.Source}},{{json (index $m \"Name\")}},\
                      {{json (index $m \"Driver\")}}]{{end}}]]";
const VOLUME: &str = "[{{json .Name}},{{json (index .Options \"device\")}}]";

/// Where Docker Desktop shows the folders of this computer in its machine.
const HOST: &str = "/host_mnt";

/// A container as Docker knows it now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    /// The whole ID.
    pub id: String,
    pub name: String,
    pub image: String,
    /// The word of Docker, such as `running` or `exited`.
    pub status: String,
    pub ports: Vec<Port>,
    /// Also if it is paused, or is being started again.
    pub is_running: bool,
    /// Docker removes it as soon as it stops.
    pub is_removed: bool,
    /// When Docker starts it again by itself, such as `always`.
    pub restart: String,
    /// How many seconds it gets to stop. Negative is without an end.
    pub patience_s: Option<i64>,
}

#[derive(Deserialize)]
struct Fields(
    String,
    String,
    String,
    String,
    Option<Ports>,
    bool,
    bool,
    String,
    Option<i64>,
);

/// Which folders of this computer a container mounts, whether or not it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mounted {
    pub name: String,
    pub is_running: bool,
    /// Absolute. Some can be of the machine that Docker runs in.
    pub sources: Vec<PathBuf>,
}

/// ID, name, whether it runs, and of each mount its kind, source, volume and driver.
#[derive(Deserialize)]
struct MountFields(String, String, bool, Vec<Mount>);

#[derive(Deserialize)]
struct Mount(String, Option<String>, Option<String>, Option<String>);

/// By the port in the container, such as `80/tcp`.
type Ports = BTreeMap<String, Option<Vec<Binding>>>;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Binding {
    host_ip: String,
    host_port: String,
}

/// A port of this computer that leads into a container.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Port {
    /// The number on this computer.
    pub port: u16,
    /// Only for this computer itself, and not for others in its network.
    pub is_local: bool,
    /// The port in the container, such as `80/tcp`.
    pub inside: String,
}

/// One for each number: `0.0.0.0` and `::` are the same to people.
fn ports(ports: Option<Ports>) -> Vec<Port> {
    let mut all: Vec<Port> = Vec::new();
    for (inside, bindings) in ports.unwrap_or_default() {
        for Binding { host_ip, host_port } in bindings.unwrap_or_default() {
            let Ok(port) = host_port.parse() else {
                continue;
            };
            let is_local = host_ip.parse().is_ok_and(|ip: IpAddr| ip.is_loopback());
            let same = |known: &&mut Port| known.port == port && known.inside == inside;
            match all.iter_mut().find(same) {
                Some(known) => known.is_local &= is_local,
                None => all.push(Port {
                    port,
                    is_local,
                    inside: inside.clone(),
                }),
            }
        }
    }
    all.sort();
    all
}

impl From<Fields> for Container {
    fn from(f: Fields) -> Self {
        Self {
            id: f.0,
            name: f.1.trim_start_matches('/').to_owned(),
            image: f.2,
            status: f.3,
            ports: ports(f.4),
            is_running: f.5,
            is_removed: f.6,
            restart: f.7,
            patience_s: f.8,
        }
    }
}

/// One Docker, which every later question goes to, also if the user chooses another
/// one in the meantime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Docker {
    program: PathBuf,
    /// Where it listens.
    pub endpoint: String,
    /// Its own ID. Another Docker at the same place has another one.
    pub engine: String,
    /// When it has to have answered everything.
    end: Option<Instant>,
}

impl Docker {
    /// The one that `docker` uses for this user. The errors are `not-installed`,
    /// `not-reachable` if it gives no answer, and `wrong-target` if it is on another
    /// computer.
    pub fn find(home: Option<&Path>) -> Result<Self, Error> {
        Self::find_by(home, None)
    }

    /// All questions to it together end at that moment.
    pub fn find_by(home: Option<&Path>, end: Option<Instant>) -> Result<Self, Error> {
        let program = program(home)?;
        let format = ["--format", "{{json .Endpoints.docker.Host}}"];
        let tool = Tool::new(&program).args(["context", "inspect"]);
        let mut tool = tool.args(format).limit(Duration::from_secs(3));
        // What chooses a Docker for the user, chooses it here. Nothing else gets these.
        for name in ["DOCKER_HOST", "DOCKER_CONTEXT", "DOCKER_CONFIG"] {
            if let Some(value) = var_os(name) {
                tool = tool.env(name, value);
            }
        }
        let endpoint: String = value(&tool.run()?.success()?)?;
        if !endpoint.starts_with("unix://") {
            let message = format!(
                "docker is set to use a Docker that is not on this computer, {}",
                quoted(&endpoint)
            );
            return Err(Error::new(ErrorCode::WrongTarget, message));
        }
        Self::reach(program, endpoint, end, &AtomicBool::new(false))
    }

    /// The Docker Desktop of this user, also if `docker` uses another one now.
    pub fn desktop(home: Option<&Path>, end: Instant, stop: &AtomicBool) -> Result<Self, Error> {
        let program = program(home)?;
        let socket = home.map(|home| home.join(".docker/run/docker.sock"));
        let socket = socket.as_deref().and_then(Path::to_str).ok_or_else(|| {
            let message = "nobody knows where Docker Desktop listens";
            Error::new(ErrorCode::NotReachable, message)
        })?;
        Self::reach(program, format!("unix://{socket}"), Some(end), stop)
    }

    fn reach(
        program: PathBuf,
        endpoint: String,
        end: Option<Instant>,
        stop: &AtomicBool,
    ) -> Result<Self, Error> {
        let mut docker = Self {
            program,
            endpoint,
            engine: String::new(),
            end,
        };
        let told = docker
            .ask(["info", "--format", "{{json .ID}}"])
            .run_until_stopped(stop);
        let told = told.map_err(|e| match e.code {
            ErrorCode::TimedOut => Error::new(ErrorCode::NotReachable, e.to_string()),
            _ => e,
        })?;
        // Without an answer from Docker it still says something, but nothing in it.
        let engine = value(&told.output)
            .ok()
            .filter(|id: &String| !id.is_empty());
        docker.engine = engine.ok_or_else(|| {
            let why = match told.errors.trim() {
                "" => String::new(),
                errors => format!(": {}", quoted(errors)),
            };
            let message = format!("Docker does not answer; it may not have been started{why}");
            Error::new(ErrorCode::NotReachable, message)
        })?;
        Ok(docker)
    }

    #[cfg(test)]
    pub(crate) fn fake(endpoint: &str, engine: &str) -> Self {
        Self {
            program: "/nowhere/docker".into(),
            endpoint: endpoint.into(),
            engine: engine.into(),
            end: None,
        }
    }

    /// A question to this Docker. The configuration of the user has nothing to say
    /// any more.
    fn ask(&self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Tool {
        let left = self
            .end
            .map(|end| end.saturating_duration_since(Instant::now()));
        Tool::new(&self.program)
            .env("DOCKER_CONFIG", "/var/empty")
            .args(["--host", &self.endpoint])
            .args(args)
            .limit(LIMIT.min(left.unwrap_or(LIMIT)))
    }

    /// All containers, also those that do not run.
    pub fn containers(&self) -> Result<Vec<Container>, Error> {
        self.those(&[])
    }

    /// The container with this whole ID, or `None` if it is not there any more.
    pub fn container(&self, id: &str) -> Result<Option<Container>, Error> {
        let found = self.those(&["--filter", &format!("id={id}")])?;
        Ok(found.into_iter().find(|container| container.id == id))
    }

    fn those(&self, filter: &[&str]) -> Result<Vec<Container>, Error> {
        let found = self.inspect(&AtomicBool::new(false), filter, FIELDS, |one: &Fields| {
            &one.0
        })?;
        Ok(found.into_iter().map(Container::from).collect())
    }

    /// What each container mounts, also those that do not run. An error if that can be a
    /// folder that Docker does not name.
    pub fn mounted(&self, stop: &AtomicBool) -> Result<Vec<Mounted>, Error> {
        let found = self.inspect(stop, &[], MOUNTS, |one: &MountFields| &one.0)?;
        let mounts = || found.iter().flat_map(|one| &one.3);
        let volumes = mounts().filter(|mount| mount.0 == "volume");
        let volumes = volumes.filter_map(|mount| mount.2.as_deref());
        let devices = self.devices(&volumes.collect(), stop)?;
        let place = |mount: &Mount| {
            let source = match (&*mount.0, &mount.1, &mount.2, mount.3.as_deref()) {
                ("tmpfs", ..) => return Ok(None),
                ("bind", Some(source), ..) => source,
                ("volume", _, Some(name), Some("local")) => match devices.get(name) {
                    Some(None) => return Ok(None),
                    Some(Some(device)) => device,
                    None => return Err(unnamed()),
                },
                _ => return Err(unnamed()),
            };
            let source = Path::new(source);
            let inside = source.strip_prefix(HOST);
            let source = inside.map_or(source.to_owned(), |inside| Path::new("/").join(inside));
            source
                .is_absolute()
                .then_some(Some(source))
                .ok_or_else(unnamed)
        };
        let one = |one: &MountFields| {
            let sources = one.3.iter().filter_map(|mount| place(mount).transpose());
            Ok(Mounted {
                name: one.1.trim_start_matches('/').to_owned(),
                is_running: one.2,
                sources: sources.collect::<Result<_, _>>()?,
            })
        };
        found.iter().map(one).collect()
    }

    /// Of each volume the folder that it stands for, or `None` if Docker keeps it itself.
    fn devices(
        &self,
        names: &BTreeSet<&str>,
        stop: &AtomicBool,
    ) -> Result<BTreeMap<String, Option<String>>, Error> {
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let look = self.ask(["volume", "inspect", "--format", VOLUME]);
        let told = look.args(names).run_until_stopped(stop)?.success()?;
        let lines = told.split(|byte| *byte == b'\n');
        let one = |line| {
            let (name, device) = value::<(String, Option<String>)>(line)?;
            Ok((name, device.filter(|device| !device.is_empty())))
        };
        lines.filter(|line| !line.is_empty()).map(one).collect()
    }

    /// The answer in this format about each container. `id` finds the ID in it.
    fn inspect<T: for<'a> Deserialize<'a>>(
        &self,
        stop: &AtomicBool,
        filter: &[&str],
        format: &str,
        id: fn(&T) -> &String,
    ) -> Result<Vec<T>, Error> {
        let ids = self.ids(filter, stop)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let look = self.ask(["inspect", "--type", "container", "--format", format]);
        let told = look.args(&ids).run_until_stopped(stop)?;
        let lines = told.output.split(|byte| *byte == b'\n');
        let lines = lines.filter(|line| !line.is_empty());
        let found = lines.map(value::<T>).collect::<Result<Vec<_>, _>>()?;
        // One can have gone since it was in the list. Docker then fails, and still gives
        // all others. Every one that it says nothing about has to be gone, also if it
        // says that all went well.
        let is_lost = |one: &String| !found.iter().any(|found| id(found) == one);
        if ids.iter().any(is_lost) {
            let still = self.ids(filter, stop)?;
            if still.iter().any(|id| ids.contains(id) && is_lost(id)) {
                told.success()?;
                let message = "Docker says nothing about a container that is there";
                return Err(Error::new(ErrorCode::Internal, message));
            }
        }
        Ok(found)
    }

    fn ids(&self, filter: &[&str], stop: &AtomicBool) -> Result<Vec<String>, Error> {
        let list = self.ask(["ps", "--all", "--no-trunc", "--quiet"]);
        let ids = list.args(filter).run_until_stopped(stop)?.success()?;
        let ids = String::from_utf8_lossy(&ids);
        Ok(ids.split_whitespace().map(String::from).collect())
    }

    /// Asks this container to stop, and ends it by force after its time. `beat` is
    /// called about every second.
    pub fn stop(&self, id: &str, patience_s: u32, beat: &mut dyn FnMut()) -> Result<(), Error> {
        let limit = Duration::from_secs(patience_s.into()) + MARGIN;
        let seconds = patience_s.to_string();
        let stop = self.ask(["stop", "-t", &seconds, id]).limit(limit);
        let told = stop.run_while(&mut || {
            beat();
            Ok(())
        })?;
        told.success().map(drop)
    }
}

fn program(home: Option<&Path>) -> Result<PathBuf, Error> {
    let at_home = home.into_iter();
    let at_home = at_home.flat_map(|home| AT_HOME.map(|place| home.join(place)));
    let places: Vec<_> = at_home.chain(PLACES.map(PathBuf::from)).collect();
    tool::first(&places).map(Path::to_owned)
}

fn unnamed() -> Error {
    let message = "a container mounts something of which Docker does not say where it is";
    Error::new(ErrorCode::InvalidMessage, message)
}

fn value<T: for<'a> Deserialize<'a>>(output: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(output).map_err(|e| {
        let message = format!("docker gave an answer that Fleet does not understand: {e}");
        Error::new(ErrorCode::Internal, message)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_counts_once_and_says_who_can_reach_it() {
        let told = br#"{"80/tcp":[{"HostIp":"0.0.0.0","HostPort":"8080"},
                       {"HostIp":"::","HostPort":"8080"}],"443/tcp":null,
                       "5432/tcp":[{"HostIp":"127.0.0.1","HostPort":"5432"}],
                       "53/udp":[{"HostIp":"","HostPort":""}]}"#;
        let port = |port, is_local, inside: &str| Port {
            port,
            is_local,
            inside: inside.into(),
        };
        let expected = [port(5432, true, "5432/tcp"), port(8080, false, "80/tcp")];
        assert_eq!(ports(value(told).unwrap()), expected);
        assert_eq!(ports(None), []);
    }
}
