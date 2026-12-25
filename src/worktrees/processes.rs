//! How many programs work in a folder: it is their current folder, or they have
//! something in it open. Which programs these are is not kept.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::look::short;
use crate::error::{Error, ErrorCode};
use crate::model::Problems;

/// What was seen of the programs on this computer.
#[derive(Default)]
pub struct Seen {
    /// How many programs could be read.
    pub count: u32,
    /// How many work in each folder.
    pub inside: BTreeMap<PathBuf, u32>,
    /// Whether all programs of this user could be read. If not, one of the others can
    /// be in any folder.
    pub is_whole: bool,
    pub has_other_users: bool,
    pub problems: Problems,
}

/// Adds up one program after the other.
struct Folders<'a> {
    folders: &'a BTreeSet<PathBuf>,
    seen: Seen,
}

impl Folders<'_> {
    fn add<'p>(&mut self, paths: impl Iterator<Item = &'p Path>) {
        self.seen.count += 1;
        let around = |path: &Path| {
            // One of these can be in another one.
            let all = short(path)
                .ancestors()
                .filter_map(|path| self.folders.get(path));
            all.cloned().collect::<Vec<_>>()
        };
        let inside: BTreeSet<_> = paths.flat_map(around).collect();
        for folder in inside {
            *self.seen.inside.entry(folder).or_default() += 1;
        }
    }

    /// Says what the system did not tell.
    fn finish(&mut self, own: Option<String>, others: Option<String>) {
        self.seen.is_whole = own.is_none();
        if let Some(message) = own {
            let message = format!("{message}, so nobody knows whether they work in a worktree");
            let error = Error::new(ErrorCode::Unreadable, message);
            self.seen.problems.add(error);
        }
        self.seen.has_other_users = others.is_none();
        if let Some(message) = others {
            self.seen
                .problems
                .add(Error::new(ErrorCode::NotPermitted, message));
        }
    }
}

/// What to say about so many programs of this user.
fn unread(count: usize) -> Option<String> {
    let message = || format!("{count} programs of this user do not show what they use");
    (count > 0).then(message)
}

/// Looks once for all these canonical folders, each as [`short`] says it. An error means that nothing is known.
pub fn read(folders: &BTreeSet<PathBuf>, stop: &AtomicBool) -> Result<Seen, Error> {
    let seen = Seen::default();
    let mut all = Folders { folders, seen };
    system::read(&mut all, stop)?;
    match all.seen.count {
        // At least this program itself runs.
        0 => Err(Error::new(
            ErrorCode::Unreadable,
            "no program at all could be seen",
        )),
        _ => Ok(all.seen),
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use super::*;
    use crate::tool::Tool;

    const LSOF: &str = "/usr/sbin/lsof";
    const PS: &str = "/bin/ps";
    const LIMIT: Duration = Duration::from_secs(20);
    const MOST: usize = 16 * 1024 * 1024;

    pub fn read(all: &mut Folders<'_>, stop: &AtomicBool) -> Result<(), Error> {
        let ask = |tool: Tool| {
            let told = tool.limit(LIMIT).most(MOST).run_while(&mut || match stop
                .load(Ordering::Relaxed)
            {
                true => Err(Error::new(ErrorCode::Internal, "nobody waits for it")),
                false => Ok(()),
            });
            told?.success()
        };
        let user = rustix::process::geteuid();
        let running = || {
            let list = ask(Tool::new(PS).args(["-A", "-o", "pid=,uid=,stat="]))?;
            Ok::<_, Error>(own(&list, user.as_raw()))
        };
        let before = running()?;
        // No names of computers or ports, no warnings, and for each open file only its
        // name.
        let told = ask(Tool::new(LSOF).args(["-n", "-P", "-w", "-F", "pn"]))?;
        let seen = parse(&told, all);
        // `lsof` leaves out what it cannot read. What was there all the time has to be
        // in its answer.
        let after = running()?;
        let left = before.intersection(&after).filter(|id| !seen.contains(id));
        let others = "macOS does not tell what the programs of other users have open";
        let others = (!user.is_root()).then(|| others.to_owned());
        all.finish(unread(left.count()), others);
        Ok(())
    }

    /// The numbers of the programs that have the rights of this user. One that ended and
    /// that nobody asked about yet (`Z`) uses nothing any more.
    pub fn own(list: &[u8], user: u32) -> BTreeSet<u32> {
        let list = String::from_utf8_lossy(list);
        let own = list.lines().filter_map(|line| {
            let mut parts = line.split_whitespace();
            let (id, owner) = (parts.next()?.parse().ok()?, parts.next()?);
            let has_ended = parts.next()?.starts_with('Z');
            (owner.parse() == Ok(user) && !has_ended).then_some(id)
        });
        own.collect()
    }

    /// Each line begins with a letter that says what it is. A program begins with `p`.
    /// Gives the numbers of all programs.
    pub fn parse(output: &[u8], all: &mut Folders<'_>) -> BTreeSet<u32> {
        let mut seen = BTreeSet::new();
        let mut paths: Vec<PathBuf> = Vec::new();
        for line in output.split(|b| *b == b'\n') {
            match line {
                [b'p', id @ ..] => {
                    if !seen.is_empty() {
                        all.add(paths.iter().map(PathBuf::as_path));
                        paths.clear();
                    }
                    let id = std::str::from_utf8(id).ok().and_then(|id| id.parse().ok());
                    seen.insert(id.unwrap_or(0));
                }
                [b'n', path @ ..] if path.starts_with(b"/") => paths.push(plain(path).into()),
                _ => {}
            }
        }
        if !seen.is_empty() {
            all.add(paths.iter().map(PathBuf::as_path));
        }
        seen
    }

    /// In the plain language that a tool gets, everything that is not ASCII is written
    /// as `\xc3`, and a few characters as `\n`.
    fn plain(text: &[u8]) -> OsString {
        let mut bytes = Vec::with_capacity(text.len());
        let mut rest = text;
        while let [first, after @ ..] = rest {
            let known = match rest {
                [b'\\', b'x', high, low, ..] => {
                    let digits = [*high, *low];
                    let digits = std::str::from_utf8(&digits).ok();
                    digits.and_then(|digits| Some((u8::from_str_radix(digits, 16).ok()?, 4)))
                }
                [b'\\', letter, ..] => {
                    let known = [
                        (b'\\', b'\\'),
                        (b'n', b'\n'),
                        (b't', b'\t'),
                        (b'r', b'\r'),
                        (b'b', 8),
                        (b'f', 12),
                    ];
                    let known = known.iter().find(|(sign, _)| sign == letter);
                    known.map(|(_, byte)| (*byte, 2))
                }
                _ => None,
            };
            match known {
                Some((byte, length)) => {
                    bytes.push(byte);
                    rest = &rest[length..];
                }
                None => {
                    bytes.push(*first);
                    rest = after;
                }
            }
        }
        OsString::from_vec(bytes)
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::fs;
    use std::io::ErrorKind;
    use std::sync::atomic::Ordering;
    use std::thread;
    use std::time::Duration;

    use super::*;
    use crate::disk::{DELETES_ON, Mount, mount_of, mounts, paths_of, places_of};

    /// The name of the list that has every program of the computer. The kernel gives this
    /// number to no other one. A container has a list of its own.
    const EVERY_PROGRAM: &str = "pid:[4026531836]";

    /// How often to look at a program that shows nothing. One that begins or ends does
    /// that for a moment.
    const ROUNDS: usize = 5;
    const PAUSE: Duration = Duration::from_millis(40);

    pub fn read(all: &mut Folders<'_>, stop: &AtomicBool) -> Result<(), Error> {
        let wrong = |e| Error::new(ErrorCode::Unreadable, format!("cannot read /proc: {e}"));
        let user = rustix::process::geteuid().as_raw();
        let mut left = Vec::new();
        for entry in fs::read_dir("/proc").map_err(wrong)? {
            let entry = entry.map_err(wrong)?;
            let is_number = |name: &str| name.bytes().all(|b| b.is_ascii_digit());
            if entry.file_name().to_str().is_some_and(is_number) {
                left.push(entry.path());
            }
        }
        // The system can leave out what a user may not look into, also if that is a program
        // of the same user. Then the first one is not there either.
        let is_every = fs::read_link("/proc/self/ns/pid").map_err(wrong)?
            == Path::new(EVERY_PROGRAM)
            && left.iter().any(|folder| folder.ends_with("1"));
        let mut others = 0;
        for round in 0..ROUNDS {
            if round > 0 && !left.is_empty() {
                thread::sleep(PAUSE);
            }
            let mut again = Vec::new();
            for folder in left {
                if stop.load(Ordering::Relaxed) {
                    return Err(Error::new(ErrorCode::Internal, "nobody waits for it"));
                }
                match program(&folder) {
                    Ok(paths) => all.add(paths.iter().map(PathBuf::as_path)),
                    Err(_) => match fs::read_to_string(folder.join("status")) {
                        Err(e) if is_gone(&e) => {}
                        Ok(status) if has_ended(&status) => {}
                        Ok(status) if is_of(&status, user) == Some(false) => others += 1,
                        // Before it begins with its own work, a program looks for a moment
                        // like the one that started it. So not at the first look.
                        Ok(status) if round > 0 && is_of_login(&folder, &status, user) => {}
                        // Its own, or nobody knows of whom.
                        _ => again.push(folder),
                    },
                }
            }
            left = again;
        }
        let others = match (others, is_every) {
            (0, true) => None,
            (0, false) => Some("this system does not show the programs of other users".into()),
            _ => Some(format!(
                "{others} programs of other users do not show what they use"
            )),
        };
        let hidden = || Some("this system does not show all programs of this user".into());
        let own = unread(left.len()).or_else(|| if is_every { None } else { hidden() });
        all.finish(own, others);
        Ok(())
    }

    /// The system says either one of these if the program is not there any more.
    fn is_gone(e: &std::io::Error) -> bool {
        let gone = rustix::io::Errno::SRCH.raw_os_error();
        e.kind() == ErrorKind::NotFound || e.raw_os_error() == Some(gone)
    }

    fn value<'s>(status: &'s str, name: &str) -> Option<&'s str> {
        let mut lines = status.lines();
        let value = lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        Some(value.trim())
    }

    /// Whether it ended and only waits until somebody asks how. If only its first thread
    /// ended, it looks the same but goes on.
    pub fn has_ended(status: &str) -> bool {
        let state = value(status, "State").unwrap_or_default();
        state.starts_with(['Z', 'X']) && value(status, "Threads") == Some("1")
    }

    /// Whether a program has the rights of this user, from its `status`. The owner of its
    /// folder does not say it: that is root for each program that guards its memory.
    pub fn is_of(status: &str, user: u32) -> Option<bool> {
        // First the one who started it, then the one whose rights it has.
        let owner = value(status, "Uid")?.split_whitespace().nth(1)?;
        Some(owner.parse::<u32>().ok()? == user)
    }

    /// Whether it is a part of the login itself. These guard their memory, so without this
    /// all worktrees would stay on most computers. They work in no folder.
    fn is_of_login(folder: &Path, status: &str, user: u32) -> bool {
        let read = |path: &Path| fs::read_to_string(path).unwrap_or_default();
        let group = read(&folder.join("cgroup"));
        if is_manager(status, &group, user) || is_agent(status, &group, user) {
            return true;
        }
        let parent = value(status, "PPid").unwrap_or_default();
        // For root the parts of `sshd` look the same. And the first program of the system
        // takes over what lost the one that started it.
        user != 0
            && parent != "1"
            && is_ssh(status, &read(&folder.with_file_name(parent).join("status")))
    }

    /// The `systemd` that runs for each user who is logged in, or its helper that waits for
    /// the end of the login. Every unit that it starts has another group than this one.
    pub fn is_manager(status: &str, cgroup: &str, user: u32) -> bool {
        let group = format!("/user@{user}.service/init.scope");
        matches!(value(status, "Name"), Some("systemd" | "(sd-pam)"))
            && cgroup.lines().any(|line| line.ends_with(&group))
    }

    /// An agent for keys that Ubuntu itself starts for the user: `ssh-agent` with the
    /// desktop, and `gpg-agent` when something first signs. These work in the home folder.
    /// One that somebody starts in a shell has the group of that shell.
    pub fn is_agent(status: &str, cgroup: &str, user: u32) -> bool {
        let units = match value(status, "Name") {
            Some("ssh-agent") => &["ssh-agent.service", "gcr-ssh-agent.service"][..],
            Some("gpg-agent") => &["gpg-agent.service"],
            _ => return false,
        };
        let group = format!("/user@{user}.service/app.slice/");
        let mut started = cgroup.lines().filter_map(|line| line.split_once(&group));
        started.any(|(_, unit)| units.contains(&unit))
    }

    /// The part of `sshd` that has the rights of the user and carries the connection. Only
    /// that one is started by the part of root. What it starts itself is not meant here,
    /// also not if that has the same name, such as the one for files.
    pub fn is_ssh(status: &str, parent: &str) -> bool {
        let is_sshd = |status| matches!(value(status, "Name"), Some("sshd" | "sshd-session"));
        is_sshd(status) && is_sshd(parent) && is_of(parent, 0) == Some(true)
    }

    /// Every path by which Fleet knows what this program uses. One folder can be mounted at
    /// more places, and a program in a container has other places than this one, so a path
    /// alone does not tell which folder it is.
    fn program(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
        let mut links = vec![folder.join("cwd"), folder.join("exe")];
        for open in fs::read_dir(folder.join("fd"))? {
            links.push(open?.path());
        }
        // Each thread can go to a folder of its own.
        for thread in fs::read_dir(folder.join("task"))? {
            links.push(thread?.path().join("cwd"));
        }
        let (mut paths, mut places) = (Vec::new(), Vec::new());
        for link in &links {
            let found = fs::read_link(link).and_then(|path| Ok((path, mount_of(link)?)));
            match found {
                Ok((path, place)) => {
                    paths.push(path);
                    places.push(place);
                }
                // One of the system has no program, and a file can be closed in the meantime.
                Err(e) if is_gone(&e) && *link != links[0] => {}
                Err(e) => return Err(e),
            }
        }

        // Only now, so that what was unmounted in the meantime is not in these.
        let own = mounts(&fs::read("/proc/self/mountinfo")?);
        if !own.iter().any(|one| one.path == Path::new("/")) {
            return Err(std::io::Error::other("Fleet cannot see the whole system"));
        }
        let view = fs::read_link(folder.join("ns/mnt"))?;
        let seen = if view == fs::read_link("/proc/self/ns/mnt")? {
            own.clone()
        } else if fs::read_link(folder.join("root"))? == Path::new("/") {
            mounts(&fs::read(folder.join("mountinfo"))?)
        } else {
            // It cannot leave a folder, such as a part of a browser. The system then tells
            // only what is mounted in that folder, but gives the paths from the beginning of
            // the view, so they do not fit together.
            Vec::new()
        };
        if places.iter().any(|place| is_lost(place, &own, &seen)) {
            return Err(std::io::Error::other("nobody knows where that is"));
        }
        let known: BTreeSet<_> = paths
            .iter()
            .flat_map(|path| places_of(&seen, path))
            .flat_map(|(device, inner)| paths_of(&own, device, &inner).collect::<Vec<_>>())
            .collect();
        paths.extend(known);
        Ok(paths)
    }

    /// Whether this can be in a worktree although its path does not say so, because it is on
    /// a mount that is in neither list. That is so after `umount --lazy`.
    fn is_lost((id, device): &(Option<u64>, String), own: &[Mount], seen: &[Mount]) -> bool {
        // Anything else, such as a pipe, is on no disk where Fleet deletes.
        let mut disks = own.iter().filter(|one| one.kind == DELETES_ON.0);
        let is_there = |all: &[Mount]| all.iter().any(|one| Some(one.id) == *id);
        disks.any(|one| one.device == *device) && !is_there(own) && !is_there(seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_belongs_to_each_folder_that_it_works_in() {
        let folders = ["/a/one", "/a/one/in", "/a/two"].map(PathBuf::from).into();
        let mut all = Folders {
            folders: &folders,
            seen: Seen::default(),
        };
        let mut add = |paths: &[&str]| all.add(paths.iter().map(Path::new));
        add(&["/a/one", "/a/one/x", "/"]);
        add(&["/a/one/in/deep/er"]);
        add(&["/a/ones", "/a", "/b/a/two"]);
        assert_eq!(all.seen.count, 3);
        let inside = |path: &str| all.seen.inside.get(Path::new(path)).copied();
        assert_eq!(inside("/a/one"), Some(2));
        assert_eq!(inside("/a/one/in"), Some(1));
        assert_eq!(inside("/a/two"), None);
    }

    #[test]
    fn an_own_program_that_shows_nothing_makes_it_unknown_and_another_user_does_not() {
        let folders = BTreeSet::new();
        let finish = |own, others: Option<&str>| {
            let mut all = Folders {
                folders: &folders,
                seen: Seen::default(),
            };
            all.finish(unread(own), others.map(str::to_owned));
            (all.seen.is_whole, all.seen.has_other_users)
        };
        assert_eq!(finish(0, None), (true, true));
        assert_eq!(finish(0, Some("x")), (true, false));
        assert_eq!(finish(1, None), (false, true));
        assert_eq!(finish(1, Some("x")), (false, false));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn the_owner_of_a_program_is_the_one_whose_rights_it_has() {
        let status = "Name:\tx\nUid:\t1000\t0\t0\t0\nGid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(system::is_of(status, 1000), Some(false));
        assert_eq!(system::is_of(status, 0), Some(true));
        assert_eq!(system::is_of("Name:\tx\n", 0), None);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_program_of_which_only_the_first_thread_ended_goes_on() {
        let status = |state: &str, threads| format!("State:\t{state}\nThreads:\t{threads}\n");
        assert!(system::has_ended(&status("Z (zombie)", 1)));
        assert!(!system::has_ended(&status("Z (zombie)", 2)));
        assert!(!system::has_ended(&status("S (sleeping)", 1)));
        assert!(!system::has_ended(""));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn an_agent_of_ubuntu_may_guard_its_memory_and_another_one_not() {
        let is_agent = |name: &str, group: &str| {
            let group = format!("0::/user.slice/user-1000.slice/{group}\n");
            system::is_agent(&format!("Name:\t{name}\n"), &group, 1000)
        };
        let unit = "user@1000.service/app.slice/ssh-agent.service";
        assert!(is_agent("ssh-agent", unit));
        let for_gnome = "user@1000.service/app.slice/gcr-ssh-agent.service";
        assert!(is_agent("ssh-agent", for_gnome));
        let for_signing = "user@1000.service/app.slice/gpg-agent.service";
        assert!(is_agent("gpg-agent", for_signing));
        assert!(!is_agent("ssh-agent", for_signing) && !is_agent("gpg-agent", unit));
        assert!(!is_agent("other", unit));
        for group in [
            "session-2.scope",
            "user@1000.service/app.slice/my-ssh-agent.service",
            "user@1000.service/app.slice/ssh-agent.service/more",
            "user@7.service/app.slice/ssh-agent.service",
        ] {
            assert!(!is_agent("ssh-agent", group), "{group}");
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn only_the_manager_of_the_login_may_guard_its_memory() {
        let is_manager = |name: &str, group: &str| {
            let group = format!("0::/user.slice/user-1000.slice/user@1000.service/{group}\n");
            system::is_manager(&format!("Name:\t{name}\n"), &group, 1000)
        };
        assert!(is_manager("systemd", "init.scope"));
        assert!(is_manager("(sd-pam)", "init.scope"));
        assert!(!is_manager("ssh-agent", "init.scope"));
        assert!(!is_manager("systemd", "app.slice/work.service"));
        assert!(!is_manager("systemd", "app.slice/init.scope"));
        let of = |group, user| system::is_manager("Name:\tsystemd\n", group, user);
        let old = "2:cpu:/\n1:name=systemd:/user.slice/user-7.slice/user@7.service/init.scope\n";
        assert!(of(old, 7));
        assert!(!of(old, 1000) && !of("", 7));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn only_the_sshd_that_root_started_may_guard_its_memory() {
        let status = |name: &str, user| format!("Name:\t{name}\nUid:\t{user}\t{user}\t0\t0\n");
        let is_ssh = |name, parent: &str| system::is_ssh(&status(name, 1000), parent);
        assert!(is_ssh("sshd", &status("sshd", 0)));
        assert!(is_ssh("sshd-session", &status("sshd-session", 0)));
        assert!(!is_ssh("ssh-agent", &status("sshd", 0)));
        assert!(!is_ssh("sshd", &status("sshd", 1000)));
        assert!(!is_ssh("sshd", &status("systemd", 0)));
        assert!(!is_ssh("sshd", ""));
    }

    /// Those of this user that guard their memory, to know why the test below fails.
    #[cfg(target_os = "linux")]
    fn guarded() -> Vec<String> {
        let all = std::fs::read_dir("/proc").unwrap().flatten();
        let read = |folder: &Path, name| std::fs::read_to_string(folder.join(name));
        let user = rustix::process::geteuid().as_raw();
        all.map(|entry| entry.path())
            .filter(|folder| std::fs::read_link(folder.join("cwd")).is_err())
            .filter_map(|folder| Some((read(&folder, "status").ok()?, read(&folder, "cgroup"))))
            .filter(|(status, _)| system::is_of(status, user) != Some(false))
            .map(|(status, group)| format!("{:?} {group:?}", status.lines().next()))
            .collect()
    }

    /// It has no memory any more, and for a moment that looks like a guarded one.
    #[test]
    #[cfg(target_os = "linux")]
    fn programs_that_end_at_this_moment_do_not_make_it_unknown() {
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let mut child = std::process::Command::new("/bin/true").spawn().unwrap();
                        child.wait().unwrap();
                    }
                });
            }
            let looks: Vec<_> = (0..100)
                .map(|_| read(&BTreeSet::new(), &AtomicBool::new(false)))
                .collect();
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let missed = looks.iter().filter(|seen| !seen.as_ref().unwrap().is_whole);
            assert_eq!(missed.count(), 0, "{:?}", guarded());
        });
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn programs_that_ended_or_have_the_rights_of_another_user_are_not_missed() {
        let list = b"    1     0 Ss\n  20   501 S+\n  21   501 Z\n  22  5010 S\n  23   501 R\n";
        assert_eq!(system::own(list, 501), BTreeSet::from([20, 23]));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_answer_of_lsof_is_read_with_odd_names() {
        let folders = ["/a/é x", "/a/b\nc\\"].map(PathBuf::from).into();
        let mut all = Folders {
            folders: &folders,
            seen: Seen::default(),
        };
        let text = b"p1\nfcwd\nn/a/\\xc3\\xa9 x\nftxt\nn/bin/sh\nf3\nn->0x12\n\
            p23\nfcwd\nn/a/b\\nc\\\\/d\np4\nfcwd\nn/\n";
        assert_eq!(system::parse(text, &mut all), BTreeSet::from([1, 4, 23]));
        assert_eq!(all.seen.count, 3);
        let inside: Vec<_> = all.seen.inside.into_iter().collect();
        assert_eq!(inside, [("/a/b\nc\\".into(), 1), ("/a/é x".into(), 1)]);
    }
}
