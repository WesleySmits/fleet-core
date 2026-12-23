//! A small disk of its own.

use std::path::Path;
use std::process::Command;

use crate::route::run;
use crate::world::World;

/// It is always taken away again.
pub struct Image(String);

impl Image {
    pub fn new(world: &World, at: &Path) -> Self {
        Self::of_kind(world, at, "APFS")
    }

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
}

impl Drop for Image {
    fn drop(&mut self) {
        let mut detach = Command::new("/usr/bin/hdiutil");
        let _ = detach
            .args(["detach", "-quiet", "-force", &self.0])
            .status();
    }
}
