//! A disk that is made for one test.

use std::path::Path;
use std::process::Command;

use crate::world::World;

/// A small disk of its own. It is always taken away again.
pub struct Image(String);

impl Image {
    pub fn new(world: &World, at: &Path) -> Self {
        let file = world.path("disk.dmg").to_str().unwrap().to_owned();
        let at = at.to_str().unwrap().to_owned();
        let hdiutil = |args: &[&str]| {
            let out = Command::new("/usr/bin/hdiutil")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?} {out:?}");
        };
        let kind = ["-size", "20m", "-fs", "APFS", "-volname", "example"];
        hdiutil(&[&["create", "-quiet"], &kind[..], &[&file]].concat());
        let image = Self(at);
        let how = ["-quiet", "-nobrowse", "-mountpoint", &image.0];
        hdiutil(&[&["attach"], &how[..], &[&file]].concat());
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
