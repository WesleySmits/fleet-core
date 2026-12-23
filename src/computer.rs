//! Which computer this is: its system and its hardware. `docs/computer.md` says
//! what each value means.

use serde::{Deserialize, Serialize};

use crate::contract::Message;
use crate::error::Error;
use crate::measure::about;
use crate::model::{Millis, Problems, Source};

/// The answer to `fleet computer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Computer {
    /// The clock of the computer that this is about, like all times in it.
    pub now_ms: Millis,
    pub system: Source<System>,
    pub hardware: Source<Hardware>,
}

impl Message for Computer {
    const SCHEMA: &'static str = "fleet.computer";
}

/// A value that is `null` could not be read, and `problems` says why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct System {
    /// How the computer calls itself on the network.
    pub host: Option<String>,
    /// `macos-arm64` or `linux-x86_64`, as in the configuration.
    pub platform: String,
    /// The name and version of the system, for people.
    pub name: Option<String>,
    /// Always `None` on Linux, and there that is no problem.
    pub build: Option<String>,
    pub kernel: String,
    pub started_at_ms: Option<Millis>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hardware {
    pub model: Option<String>,
    pub processor: Option<String>,
    /// What the system can run at the same moment.
    pub logical_cores: Option<u32>,
    pub physical_cores: Option<u32>,
    pub memory_bytes: Option<u64>,
}

pub fn read(clock: impl Fn() -> Millis) -> Computer {
    let at = clock();
    let kernel = rustix::system::uname();
    let text = |name: &std::ffi::CStr| name.to_string_lossy().into_owned();

    let mut problems = Problems::default();
    let system = System {
        host: problems.keep(about::named("network name", &text(kernel.nodename()))),
        platform: crate::version::platform().into(),
        name: problems.keep(about::system_name()),
        build: problems.keep(about::build()).flatten(),
        kernel: format!("{} {}", text(kernel.sysname()), text(kernel.release())),
        started_at_ms: problems.keep(about::started_at_ms()),
    };
    let system = Source::new(at, system, problems);

    let mut problems = Problems::default();
    let mut keep = |result: Result<String, Error>| problems.keep(result);
    let (model, processor) = (keep(about::model()), keep(about::processor()));
    let hardware = Hardware {
        model,
        processor,
        logical_cores: problems.keep(about::logical_cores()),
        physical_cores: problems.keep(about::physical_cores()),
        memory_bytes: problems.keep(about::memory_bytes()),
    };
    let nothing = Hardware::default();
    let hardware = Some(hardware).filter(|hardware| *hardware != nothing);
    Computer {
        now_ms: clock(),
        system,
        hardware: Source::known(at, hardware, problems),
    }
}
