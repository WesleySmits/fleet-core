//! `/proc`. The files with the arguments and the environment are next to the ones that
//! this reads, and stay closed. The parsers are also compiled for the tests on macOS.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind};
use std::thread;
use std::time::Duration;

use super::Process;
use crate::error::{Error, ErrorCode};
use crate::model::{Millis, Problems};

/// How long the processor is watched. `/proc` only has the use since the start.
const WATCH: Duration = Duration::from_millis(500);

/// The clock ticks in `/proc` are always hundredths of a second.
const TICK_MS: u64 = 10;

#[cfg(target_os = "linux")]
pub fn processes(_: Millis, problems: &mut Problems) -> Result<Vec<Process>, Error> {
    let before = all(problems)?;
    let began = std::time::Instant::now();
    thread::sleep(WATCH);
    let after = all(&mut Problems::default())?;
    let watched = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
    if !after.contains_key(&1) {
        let message = "this computer hides the processes of other users";
        problems.add(Error::new(ErrorCode::Unreadable, message));
    }
    let booted = problems.keep(crate::measure::about::started_at_ms());
    let users = problems.keep(fs::read_to_string("/etc/passwd").map_err(unreadable));
    let names = users.as_deref().map(names).unwrap_or_default();
    let page = rustix::param::page_size() as u64;
    let processes = after.into_iter().map(|(pid, (uid, stat))| {
        // Another process can have the number now.
        let earlier = before.get(&pid).map(|(_, earlier)| earlier);
        let earlier = earlier.filter(|earlier| earlier.start == stat.start);
        let used = earlier.map(|earlier| stat.ticks.saturating_sub(earlier.ticks));
        Process {
            pid,
            parent: stat.parent,
            uid,
            user: names.get(&uid).cloned(),
            name: stat.name,
            cpu_permille: used.map(|used| permille(used, watched)),
            memory_bytes: stat.pages.saturating_mul(page),
            started_at_ms: booted.map(|at| at + stat.start * TICK_MS),
        }
    });
    Ok(processes.collect())
}

type All = BTreeMap<u32, (u32, Stat)>;

/// Every process that can be read. One that ends in the meantime is no problem.
fn all(problems: &mut Problems) -> Result<All, Error> {
    let mut all = All::new();
    for entry in fs::read_dir("/proc").map_err(unreadable)? {
        let name = entry.map_err(unreadable)?.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let read = |file: &str| fs::read(format!("/proc/{pid}/{file}"));
        let texts = read("stat").and_then(|stat| Ok((stat, read("status")?)));
        let (stat, status) = match texts {
            Ok(texts) => texts,
            Err(e) if is_gone(&e) => continue,
            Err(e) => {
                problems.add(unreadable(e));
                continue;
            }
        };
        match (parse(&stat), user(&status)) {
            (Some(stat), Some(uid)) => {
                all.insert(pid, (uid, stat));
            }
            _ => problems.add(Error::new(
                ErrorCode::Internal,
                "/proc has a process in a form that Fleet does not understand",
            )),
        }
    }
    Ok(all)
}

fn is_gone(e: &io::Error) -> bool {
    e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(3)
}

fn unreadable(e: io::Error) -> Error {
    Error::new(ErrorCode::Unreadable, format!("cannot read /proc: {e}"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Stat {
    name: String,
    parent: u32,
    /// All that it used of the processor since it started.
    ticks: u64,
    /// After the computer started, in ticks.
    start: u64,
    pages: u64,
}

/// `/proc/PID/stat`. The name is between brackets and can hold any character, also a
/// closing one, so it ends at the last of those.
fn parse(stat: &[u8]) -> Option<Stat> {
    let text = String::from_utf8_lossy(stat);
    let (first, rest) = text.rsplit_once(')')?;
    let (_, name) = first.split_once('(')?;
    // The state is the third field of all, and the first one here.
    let fields: Vec<_> = rest.split_whitespace().collect();
    let number = |field: usize| fields.get(field - 3)?.parse::<u64>().ok();
    Some(Stat {
        name: name.to_owned(),
        parent: number(4)?.try_into().ok()?,
        ticks: number(14)?.checked_add(number(15)?)?,
        start: number(22)?,
        pages: number(24)?,
    })
}

/// The first number behind `Uid:` in `/proc/PID/status` is the user who started it.
fn user(status: &[u8]) -> Option<u32> {
    let text = String::from_utf8_lossy(status);
    let line = text.lines().find_map(|line| line.strip_prefix("Uid:"))?;
    line.split_whitespace().next()?.parse().ok()
}

fn names(passwd: &str) -> BTreeMap<u32, String> {
    let lines = passwd.lines().filter_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        Some((fields.nth(1)?.parse().ok()?, name.to_owned()))
    });
    lines.collect()
}

fn permille(ticks: u64, watched_ms: u64) -> u32 {
    let used = ticks.saturating_mul(TICK_MS).saturating_mul(1000);
    u32::try_from(used / watched_ms.max(1)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_can_hold_anything() {
        let stat = b"812 (a) S (b) R 1 812 812 0 -1 4194560 3100 154043 4 116 28 31 1011 202 \
                     20 0 1 0 263958 24203264 3159 18446744073709551615 1 1\n";
        let expected = Stat {
            name: "a) S (b".into(),
            parent: 1,
            ticks: 59,
            start: 263_958,
            pages: 3159,
        };
        assert_eq!(parse(stat), Some(expected));
        assert_eq!(parse(b"812 (web) R 1"), None);
        assert_eq!(parse(b""), None);
    }

    #[test]
    fn a_user_has_a_name_if_the_computer_knows_it() {
        let status = b"Name:\tweb\nUmask:\t0022\nUid:\t1000\t0\t0\t0\nGid:\t1000\t1\t1\t1\n";
        assert_eq!(user(status), Some(1000));
        assert_eq!(user(b"Name:\tweb\n"), None);
        let passwd = "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000::/srv/alice:/bin/sh\n+\n";
        let expected = [(0, "root".into()), (1000, "alice".into())];
        assert_eq!(names(passwd), expected.into());
    }

    #[test]
    fn half_a_second_of_two_cores_is_two_cores() {
        assert_eq!(permille(100, 500), 2000);
        assert_eq!(permille(0, 500), 0);
        assert_eq!(permille(1, 0), 10_000);
    }
}
