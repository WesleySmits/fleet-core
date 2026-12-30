//! What Docker Desktop has to do with a worktree on a Mac. All containers there run in one
//! virtual machine, which is one program of the system. It can have files of a folder open
//! while no container mounts that folder. So this only explains why a worktree is in use: it
//! never says that nobody uses it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use super::look::{cannot_read, short};
use crate::config::fits;
use crate::docker::{Docker, Mounted};
use crate::error::Error;
use crate::model::worktree::{DockerUse, Paths};

/// The program of the system that a virtual machine runs in. Nobody can put another one here,
/// and each app with such a machine has one of its own.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const PROGRAM: &str = "/System/Library/Frameworks/Virtualization.framework/Versions/A/XPCServices/\
                       com.apple.Virtualization.VirtualMachine.xpc/Contents/MacOS/\
                       com.apple.Virtualization.VirtualMachine";

/// Below the home folder: the disk of the machine of Docker Desktop.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const DISK: &str = "Library/Containers/com.docker.docker/Data/vms/*/data/Docker.raw";

/// For all questions to Docker together.
const LIMIT: Duration = Duration::from_secs(12);

/// What one program showed of being this machine. Its name alone says nothing.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Default)]
pub struct Signs {
    is_machine: bool,
    has_disk: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Signs {
    /// `is_program` is whether the file is the program itself or loaded in it.
    pub fn add(&mut self, home: Option<&Path>, is_program: bool, path: &Path) {
        self.is_machine |= is_program && path == Path::new(PROGRAM);
        let inside = home.and_then(|home| path.strip_prefix(short(home)).ok());
        let inside = inside.and_then(Path::to_str);
        self.has_disk |= inside.is_some_and(|inside| fits(DISK, inside, |_| true));
    }

    pub fn is_docker(&self) -> bool {
        self.is_machine && self.has_disk
    }
}

/// Asks Docker Desktop which containers mount one of these folders, a part of it or a folder
/// around it. Only for folders in which its machine has something open.
pub fn explain(
    home: Option<&Path>,
    folders: &BTreeSet<PathBuf>,
    stop: &AtomicBool,
) -> BTreeMap<PathBuf, DockerUse> {
    if folders.is_empty() {
        return BTreeMap::new();
    }
    let end = Instant::now() + LIMIT;
    let mounted = Docker::desktop(home, end, stop).and_then(|docker| docker.mounted(stop));
    let one = |folder: &PathBuf| {
        let mounted = mounted.as_ref().map_err(Clone::clone);
        let found = mounted.and_then(|all| used(all, folder));
        let found = found.unwrap_or_else(|problem| DockerUse::Unknown { problem });
        (folder.clone(), found)
    };
    folders.iter().map(one).collect()
}

fn used(all: &[Mounted], folder: &Path) -> Result<DockerUse, Error> {
    let (mut running, mut stopped) = (Paths::default(), Paths::default());
    for container in all {
        let mut is_mounted = false;
        for source in &container.sources {
            is_mounted |= overlaps(source, folder)?;
        }
        let list = match container.is_running {
            true => &mut running,
            false => &mut stopped,
        };
        if is_mounted {
            list.add(|| container.name.clone());
        }
    }
    Ok(match running.count + stopped.count {
        0 => DockerUse::NotMounted,
        _ => DockerUse::Mounted { running, stopped },
    })
}

/// Whether one of the two is in the other one, or they are the same. Compares the folders
/// themselves, because one folder can be written in more ways.
fn overlaps(source: &Path, folder: &Path) -> Result<bool, Error> {
    for (missing, place) in source.ancestors().enumerate() {
        let real = match place.canonicalize() {
            Ok(real) => real,
            // Docker can make it later. Then it is where the folder around it is.
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                continue;
            }
            Err(e) => return Err(cannot_read(place, &e)),
        };
        return Ok(is_in(&real, folder)? || missing == 0 && is_in(folder, &real)?);
    }
    Ok(false)
}

fn is_in(path: &Path, folder: &Path) -> Result<bool, Error> {
    let id = |path: &Path| -> Result<_, Error> {
        let stat = fs::metadata(path).map_err(|e| cannot_read(path, &e))?;
        Ok((stat.dev(), stat.ino()))
    };
    let folder = id(folder)?;
    for path in path.ancestors() {
        if id(path)? == folder {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;
    use crate::error::ErrorCode;

    #[test]
    fn only_a_machine_with_the_disk_of_docker_counts() {
        let disk = "/Users/example/Library/Containers/com.docker.docker/Data/vms/0/data/Docker.raw";
        let is = |files: &[(bool, &str)]| {
            let mut signs = Signs::default();
            for (is_program, path) in files {
                signs.add(
                    Some(Path::new("/Users/example")),
                    *is_program,
                    Path::new(path),
                );
            }
            signs.is_docker()
        };
        assert!(is(&[(true, PROGRAM), (false, disk)]));
        for other in [
            &[(true, PROGRAM)][..],
            &[(false, disk)],
            // It only reads the program.
            &[(false, PROGRAM), (false, disk)],
            // The same names somewhere else.
            &[
                (true, "/a/com.apple.Virtualization.VirtualMachine"),
                (false, disk),
            ],
            &[(true, PROGRAM), (false, "/Users/example/shop/Docker.raw")],
            &[(true, PROGRAM), (false, "/home/linuxbrew/Docker.raw")],
        ] {
            assert!(!is(other), "{other:?}");
        }
    }

    #[test]
    fn a_mount_matches_by_the_folder_and_not_by_its_text() {
        let top = tempfile::tempdir().unwrap();
        let at = |path: &str| top.path().join(path);
        for folder in ["work/side/deep", "work/sideways", "else"] {
            fs::create_dir_all(at(folder)).unwrap();
        }
        symlink(at("work/side/deep"), at("way in")).unwrap();
        symlink(at("else"), at("work/side/way out")).unwrap();
        symlink(at("nothing"), at("dead")).unwrap();
        let side = at("work/side").canonicalize().unwrap();
        let is = |path: &str| overlaps(&at(path), &side).unwrap();
        for path in [
            "work/side",
            "work/side/deep",
            "work",
            "",
            "way in",
            "way in/not there",
            "work/side/not/there",
            "else/../work/side",
        ] {
            assert!(is(path), "{path}");
        }
        for path in [
            "work/sideways",
            "else",
            "work/side/way out",
            "work/not there",
            "dead",
        ] {
            assert!(!is(path), "{path}");
        }
        assert!(overlaps(Path::new("/"), &side).unwrap());
        // Most disks of a Mac do not care about capitals.
        if at("WORK").exists() {
            assert!(is("WORK/Side/deep"));
        }
    }

    /// A Docker that gives these answers to `ps`, `inspect` and `volume`.
    fn ask(inspect: &str, volume: &str) -> (tempfile::TempDir, DockerUse) {
        let home = tempfile::tempdir().unwrap();
        let program = home.path().join(".docker/bin/docker");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::create_dir_all(home.path().join("side")).unwrap();
        let side = home.path().join("side").canonicalize().unwrap();
        let fill = |text: &str| text.replace("SIDE", side.to_str().unwrap());
        let script = format!(
            "#!/bin/sh\n[ \"$1 $2\" = \"--host unix://{}/.docker/run/docker.sock\" ] || exit 9\n\
             shift 2\ncase $1 in\ninfo) echo '\"ID\"' ;;\nps) echo one two ;;\n\
             inspect) {} ;;\nvolume) {} ;;\nesac\n",
            home.path().display(),
            fill(inspect),
            fill(volume)
        );
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let mut told = explain(
            Some(home.path()),
            &BTreeSet::from([side.clone()]),
            &AtomicBool::new(false),
        );
        (home, told.remove(&side).unwrap())
    }

    fn inspect(first: &str, second: &str) -> String {
        let one = |id: &str, is_running, mounts: &str| {
            format!(r#"echo '["{id}","/{id}",{is_running},[{mounts}]]'"#)
        };
        one("one", true, first) + "; " + &one("two", false, second)
    }

    const BIND: &str = r#"["bind","/host_mnt/SIDE/src",null,null]"#;
    const VOLUME: &str = r#"["volume","/var/lib/docker/volumes/v/_data","v","local"]"#;
    const PLAIN: &str = r#"echo '["v",""]'"#;

    #[test]
    fn docker_says_which_containers_mount_it() {
        let names = |paths: &Paths| (paths.count, paths.first.join(" "));
        let of = |inspect: &str, volume: &str| match ask(inspect, volume).1 {
            DockerUse::Mounted { running, stopped } => (names(&running), names(&stopped)),
            other => panic!("{other:?}"),
        };
        let (none, one, two) = ((0, "".into()), (1, "one".into()), (1, "two".into()));
        assert_eq!(of(&inspect(BIND, ""), PLAIN), (one.clone(), none.clone()));
        assert_eq!(of(&inspect(VOLUME, BIND), PLAIN), (none.clone(), two));
        // A volume can be a folder of this computer too.
        let device = r#"echo '["v","SIDE"]'"#;
        assert_eq!(of(&inspect(VOLUME, ""), device), (one, none));
    }

    #[test]
    fn no_mount_is_told_apart_from_not_knowing() {
        let elsewhere = r#"["bind","SIDEWAYS",null,null],["tmpfs","","",""]"#;
        let (_home, found) = ask(&inspect(elsewhere, VOLUME), PLAIN);
        assert_eq!(found, DockerUse::NotMounted);
        for (inspect, volume) in [
            ("exit 1", PLAIN),
            ("echo '[\"one\",\"/one\",true,[]]'; exit 1", PLAIN),
            ("echo what", PLAIN),
            (&*inspect(r#"["new-kind","/a",null,null]"#, ""), PLAIN),
            (
                &*inspect(r#"["volume","/a","v","other-driver"]"#, ""),
                PLAIN,
            ),
            (&*inspect(VOLUME, ""), "exit 1"),
            (&*inspect(VOLUME, ""), "true"),
            (&*inspect(VOLUME, ""), r#"echo '["v","overlay"]'"#),
        ] {
            let (_home, found) = ask(inspect, volume);
            let is_unknown = matches!(found, DockerUse::Unknown { .. });
            assert!(is_unknown, "{inspect} {volume}: {found:?}");
        }
        // Without Docker, or at a place that Fleet does not look at.
        let folder = BTreeSet::from([PathBuf::from("/a")]);
        let found = explain(None, &folder, &AtomicBool::new(false))
            .remove(Path::new("/a"))
            .unwrap();
        let DockerUse::Unknown { problem } = found else {
            panic!("{found:?}")
        };
        let codes = [ErrorCode::NotInstalled, ErrorCode::NotReachable];
        assert!(codes.contains(&problem.code), "{problem:?}");
    }
}
