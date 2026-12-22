use serde::{Deserialize, Serialize};

use crate::contract::Message;

/// The version of the conversation between two Fleet programs.
pub const PROTOCOL: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramVersion {
    pub program: String,
    pub protocol: u32,
    pub platform: String,
}

impl Message for ProgramVersion {
    const SCHEMA: &'static str = "fleet.version";
}

impl ProgramVersion {
    pub fn current() -> Self {
        Self {
            program: env!("CARGO_PKG_VERSION").into(),
            protocol: PROTOCOL,
            platform: platform().into(),
        }
    }
}

/// Of this program, as in the configuration.
pub fn platform() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-arm64"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64"
    } else {
        "unsupported"
    }
}
