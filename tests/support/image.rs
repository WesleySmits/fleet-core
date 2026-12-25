//! A small disk of its own. On Linux only root can mount one, so the tests there need
//! `sudo` without a password.

use std::path::Path;
use std::process::Command;

use crate::route::run;
use crate::world::World;

/// It is always taken away again.
pub struct Image(String);

impl Image {
    /// The kind of disk on which Fleet deletes.
    pub fn new(world: &World, at: &Path) -> Self {
        let kind = if cfg!(target_os = "macos") {
            "APFS"
        } else {
            "ext4"
        };
        Self::of_kind(world, at, kind)
    }

    #[cfg(target_os = "macos")]
    pub fn of_kind(world: &World, at: &Path, kind: &str) -> Self {
        let file = world.path("disk.dmg").to_str().unwrap().to_owned();
        let kind = ["-size", "20m", "-fs", kind, "-volname", "example"];
        run(
            "/usr/bin/hdiutil",
            &[&["create", "-quiet"], &kind[..], &[&file]].concat(),
        );
        Self::attach(world, at)
    }

    /// Connects the disk that was made before.
    #[cfg(target_os = "macos")]
    pub fn attach(world: &World, at: &Path) -> Self {
        let file = world.path("disk.dmg").to_str().unwrap().to_owned();
        let image = Self(at.to_str().unwrap().to_owned());
        let how = ["-quiet", "-nobrowse", "-mountpoint", &image.0];
        run(
            "/usr/bin/hdiutil",
            &[&["attach"], &how[..], &[&file]].concat(),
        );
        image
    }

    /// An ext4 disk of long ago, which keeps no nanoseconds and no moment of birth.
    #[cfg(target_os = "linux")]
    pub fn old(world: &World, at: &Path) -> Self {
        Self::made(world, at, "ext4", "128")
    }

    #[cfg(target_os = "linux")]
    pub fn of_kind(world: &World, at: &Path, kind: &str) -> Self {
        // A small disk gets the shorter ones if nobody says this.
        Self::made(world, at, kind, "256")
    }

    #[cfg(target_os = "linux")]
    fn made(world: &World, at: &Path, kind: &str, inode_bytes: &str) -> Self {
        use std::os::unix::fs::MetadataExt as _;

        let own = std::fs::metadata(world.path("")).unwrap();
        let (user, group) = (own.uid(), own.gid());
        if kind == "tmpfs" {
            let owner = format!("uid={user},gid={group}");
            return Self::mount(&["-t", "tmpfs", "-o", &owner, "tmpfs"], at);
        }
        let file = world.path("disk.dmg");
        let made = std::fs::File::create(&file).unwrap();
        made.set_len(20 << 20).unwrap();
        let owner = format!("root_owner={user}:{group}");
        let how = ["-q", "-F", "-t", kind, "-I", inode_bytes, "-E", &owner];
        let make = [&how[..], &[file.to_str().unwrap()]].concat();
        run("/usr/sbin/mke2fs", &make);
        let image = Self::attach(world, at);
        // Only root can look in this one.
        let made = at.join("lost+found");
        run(
            "/usr/bin/sudo",
            &["-n", "/usr/bin/rmdir", made.to_str().unwrap()],
        );
        image
    }

    /// Connects the disk that was made before.
    #[cfg(target_os = "linux")]
    pub fn attach(world: &World, at: &Path) -> Self {
        let file = world.path("disk.dmg");
        Self::mount(&["-o", "loop", file.to_str().unwrap()], at)
    }

    /// Shows a folder at another place too.
    #[cfg(target_os = "linux")]
    pub fn bind(folder: &Path, at: &Path) -> Self {
        Self::mount(&["--bind", folder.to_str().unwrap()], at)
    }

    /// Takes it away while a program still uses it, which can go on with that.
    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub fn hide(self) {
        let args = ["-n", "/usr/bin/umount", "--lazy", &self.0];
        run("/usr/bin/sudo", &args);
        std::mem::forget(self);
    }

    #[cfg(target_os = "linux")]
    fn mount(how: &[&str], at: &Path) -> Self {
        let image = Self(at.to_str().unwrap().to_owned());
        let args = [&["-n", "/usr/bin/mount"], how, &[&image.0]].concat();
        run("/usr/bin/sudo", &args);
        image
    }
}

impl Drop for Image {
    #[cfg(target_os = "macos")]
    fn drop(&mut self) {
        let mut detach = Command::new("/usr/bin/hdiutil");
        let _ = detach
            .args(["detach", "-quiet", "-force", &self.0])
            .status();
    }

    /// Something can still look at it for a moment. If it stays, it goes with the last one
    /// that uses it.
    #[cfg(target_os = "linux")]
    fn drop(&mut self) {
        let unmount = |how: &[&str]| {
            let args = [&["-n", "/usr/bin/umount"], how, &[&self.0]].concat();
            let told = Command::new("/usr/bin/sudo").args(args).output();
            told.is_ok_and(|told| told.status.success())
        };
        for _ in 0..50 {
            if unmount(&[]) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        unmount(&["--lazy"]);
    }
}
