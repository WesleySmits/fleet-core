//! What a computer is, in contrast to how busy it is.

use super::failed;
use crate::error::Error;

#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "linux")]
pub use linux::*;

/// A text that says something. An empty one is as good as none.
pub fn named(what: &str, text: &str) -> Result<String, Error> {
    match text.trim() {
        "" => Err(failed(format!("the system gives no {what}"))),
        text => Ok(text.to_owned()),
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use crate::error::Error;
    use crate::measure::failed;
    use crate::measure::macos::{sysctl_number, sysctl_text, sysctl_time};
    use crate::model::Millis;

    pub fn system_name() -> Result<String, Error> {
        Ok(format!("macOS {}", sysctl_text(c"kern.osproductversion")?))
    }

    pub fn build() -> Result<Option<String>, Error> {
        sysctl_text(c"kern.osversion").map(Some)
    }

    pub fn started_at_ms() -> Result<Millis, Error> {
        sysctl_time(c"kern.boottime")
    }

    /// Another one each time that the computer starts.
    pub fn boot() -> Result<String, Error> {
        sysctl_text(c"kern.bootsessionuuid")
    }

    pub fn model() -> Result<String, Error> {
        sysctl_text(c"hw.model")
    }

    pub fn processor() -> Result<String, Error> {
        sysctl_text(c"machdep.cpu.brand_string")
    }

    pub fn logical_cores() -> Result<u32, Error> {
        cores(c"hw.logicalcpu")
    }

    pub fn physical_cores() -> Result<u32, Error> {
        cores(c"hw.physicalcpu")
    }

    fn cores(name: &std::ffi::CStr) -> Result<u32, Error> {
        let count = sysctl_number(name)?;
        u32::try_from(count).map_err(|_| failed("macOS reports an impossible number of cores"))
    }

    pub fn memory_bytes() -> Result<u64, Error> {
        sysctl_number(c"hw.memsize")
    }
}

/// The text in `/proc` and `/etc`. The parsers are also compiled for the tests on
/// macOS.
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux {
    use std::collections::BTreeSet;

    use crate::error::{Error, ErrorCode};
    use crate::measure::{about::named, failed};
    use crate::model::Millis;

    fn read(path: &str) -> Result<String, Error> {
        std::fs::read_to_string(path)
            .map_err(|e| Error::new(ErrorCode::Unreadable, format!("{path}: {e}")))
    }

    pub fn system_name() -> Result<String, Error> {
        name_in(&read("/etc/os-release")?)
    }

    /// Linux has no build next to the version of its kernel.
    pub fn build() -> Result<Option<String>, Error> {
        Ok(None)
    }

    pub fn started_at_ms() -> Result<Millis, Error> {
        start_in(&read("/proc/stat")?)
    }

    pub fn boot() -> Result<String, Error> {
        named("start", &read("/proc/sys/kernel/random/boot_id")?)
    }

    pub fn model() -> Result<String, Error> {
        let path = "/sys/devices/virtual/dmi/id/product_name";
        named("model", &read(path)?)
    }

    pub fn processor() -> Result<String, Error> {
        let text = read("/proc/cpuinfo")?;
        named(
            "processor",
            values(&text, "model name").next().unwrap_or(""),
        )
    }

    pub fn logical_cores() -> Result<u32, Error> {
        let count = values(&read("/proc/cpuinfo")?, "processor").count();
        match count {
            0 => Err(failed("/proc/cpuinfo has no processors")),
            count => Ok(count as u32),
        }
    }

    pub fn physical_cores() -> Result<u32, Error> {
        cores_in(&read("/proc/cpuinfo")?)
    }

    pub fn memory_bytes() -> Result<u64, Error> {
        crate::measure::linux::parse_meminfo(&read("/proc/meminfo")?).map(|m| m.total_bytes())
    }

    /// The values of a field that each processor has, in order.
    fn values<'a>(text: &'a str, field: &'a str) -> impl Iterator<Item = &'a str> {
        let fields = text.lines().filter_map(|line| line.split_once(':'));
        fields
            .filter(move |(name, _)| name.trim() == field)
            .map(|(_, value)| value.trim())
    }

    fn name_in(text: &str) -> Result<String, Error> {
        let line = text
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="));
        let name = line.map(|name| name.trim_matches(['"', '\'']).to_owned());
        name.filter(|name| !name.is_empty())
            .ok_or_else(|| failed("/etc/os-release has no name of the system"))
    }

    fn start_in(text: &str) -> Result<Millis, Error> {
        let line = text.lines().find_map(|line| line.strip_prefix("btime "));
        line.and_then(|seconds| seconds.trim().parse::<u64>().ok()?.checked_mul(1000))
            .ok_or_else(|| failed("/proc/stat has no valid start time"))
    }

    fn cores_in(text: &str) -> Result<u32, Error> {
        let pairs = values(text, "physical id").zip(values(text, "core id"));
        match pairs.collect::<BTreeSet<_>>().len() {
            0 => Err(failed("/proc/cpuinfo does not tell the physical cores")),
            count => Ok(count as u32),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn it_reads_what_linux_writes() {
            let release = "NAME=\"Example\"\nPRETTY_NAME=\"Example Linux 1\"\nID=example\n";
            assert_eq!(name_in(release).unwrap(), "Example Linux 1");
            assert!(name_in("PRETTY_NAME=\"\"\n").is_err() && name_in("").is_err());
            assert_eq!(
                start_in("cpu 1\nbtime 1767225600\n").unwrap(),
                1_767_225_600_000
            );
            assert!(start_in("btime x\n").is_err() && start_in("").is_err());
            // Two threads on each of two cores.
            let one = |n: u32, core: u32| {
                format!(
                    "processor\t: {n}\nmodel name\t: Example 1\nphysical id\t: 0\ncore id\t\t: {core}\n\n"
                )
            };
            let all = one(0, 0) + &one(1, 0) + &one(2, 1) + &one(3, 1);
            assert_eq!(cores_in(&all).unwrap(), 2);
            assert_eq!(values(&all, "processor").count(), 4);
            assert_eq!(values(&all, "model name").next(), Some("Example 1"));
            assert!(cores_in("processor\t: 0\n").is_err());
            assert_eq!(named("model", " Example 1\n").unwrap(), "Example 1");
            assert!(named("model", " \n").is_err());
        }
    }
}
