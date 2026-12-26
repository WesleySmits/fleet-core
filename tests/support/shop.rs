//! A throwaway repository `shop` with a worktree `side`, in which every kind of change
//! can be made.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use fleet::contract::decode;
use fleet::look::Here;
use fleet::measure::clock;
use fleet::model::{CheckoutId, Millis};
use fleet::worktrees::Worktrees;

use crate::repository::{commit, git, real_git, repository};
use crate::world::{World, chmod};

/// Everything in a test happened just now. So look at it as somebody will in three
/// days, when it is quiet for long enough.
pub fn later() -> Millis {
    clock() + 3 * 24 * 60 * 60 * 1000
}

pub struct Shop {
    pub world: World,
    pub main: PathBuf,
    pub side: PathBuf,
    pub id: CheckoutId,
}

impl Shop {
    /// Nothing is changed in the worktree, and Fleet knows it.
    pub fn new() -> Self {
        let world = World::new();
        fs::remove_file(world.path("fleet.toml")).unwrap();
        Self::of(world)
    }

    pub fn of(world: World) -> Self {
        let main = world.path("private/Projects/shop");
        copy_tree(template_shop(), &main);
        let side = world.path("side");
        let shop = Self {
            id: CheckoutId::of(side.to_str().unwrap()),
            world,
            main,
            side,
        };
        let side = shop.side.to_str().unwrap();
        git(&shop.main, &["worktree", "add", "--quiet", "--force", side]);
        let out = shop.world.fleet(&["worktrees", "--refresh", "--json"]);
        decode::<Worktrees>(&out.stdout).unwrap();
        shop
    }

    pub fn add(&self) {
        let side = self.side.to_str().unwrap();
        git(&self.main, &["worktree", "prune"]);
        git(&self.main, &["worktree", "add", "--quiet", "--force", side]);
    }

    pub fn at(&self, name: &str) -> PathBuf {
        self.side.join(name)
    }

    pub fn write(&self, name: &str, text: &str) {
        write(&self.at(name), text);
    }

    pub fn git(&self, args: &[&str]) -> String {
        git(&self.side, args)
    }

    /// Goes to a commit with one more file in it, whatever its path is. Nothing in the
    /// folder changes, like after `git reset --soft`.
    pub fn go_to_commit_with(&self, path: &[&str]) {
        self.go_to_commit_with_link(path, "100755", "HEAD:run.sh");
    }

    /// The same with another mode and object, such as those of a link.
    pub fn go_to_commit_with_link(&self, path: &[&str], mode: &str, object: &str) {
        let id = |hex: String| -> Vec<u8> {
            let pairs = (0..hex.len()).step_by(2);
            pairs
                .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
                .collect()
        };
        let (mut mode, mut object) = (mode, id(self.git(&["rev-parse", object])));
        let file = self.world.path("tree");
        let store = |tree: &[u8]| {
            fs::write(&file, tree).unwrap();
            let args = ["hash-object", "-t", "tree", "-w", "--literally", "--"];
            self.git(&[&args[..], &[file.to_str().unwrap()]].concat())
        };
        let mut tree = String::new();
        for (depth, name) in path.iter().enumerate().rev() {
            let line = [mode.as_bytes(), b" ", name.as_bytes(), b"\0", &object[..]].concat();
            // The rest of the commit stays as it is. Its entries are in order, and Git does
            // not mind one more at the wrong place.
            let rest = match depth {
                0 => self.entries(),
                _ => Vec::new(),
            };
            tree = store(&[line, rest].concat());
            (mode, object) = ("40000", id(tree.clone()));
        }
        fs::remove_file(&file).unwrap();
        let commit = self.git(&["commit-tree", &tree, "-p", "HEAD", "-m", "odd"]);
        self.git(&["update-ref", "HEAD", &commit]);
    }

    /// The tree of the last commit, as Git keeps it.
    fn entries(&self) -> Vec<u8> {
        let mut git = std::process::Command::new(real_git());
        git.arg("-C")
            .arg(&self.side)
            .args(["cat-file", "tree", "HEAD^{tree}"]);
        git.output().unwrap().stdout
    }

    /// One of each kind of change that can be saved.
    pub fn change_everything(&self) {
        self.write("changed", "new\n");
        self.write("staged", "staged\n");
        self.git(&["add", "staged"]);
        self.write("added", "added\n");
        self.git(&["add", "added"]);
        self.write("announced", "announced\n");
        self.git(&["add", "--intent-to-add", "announced"]);
        fs::remove_file(self.at("gone")).unwrap();
        fs::remove_dir_all(self.at("deep")).unwrap();
        self.git(&["rm", "--quiet", "--cached", "unlisted"]);
        chmod(&self.at("run.sh"), 0o640);
        // A link that leads somewhere else, and a new one that leads nowhere.
        fs::remove_file(self.at("link")).unwrap();
        symlink("package.json", self.at("link")).unwrap();
        symlink("/nowhere", self.at("dead")).unwrap();
        self.write("new/a b", "a b\n");
        self.write("new/deep/ü", "ü\n");
        chmod(&self.at("new/deep"), 0o700);
        self.write("new/.env", "TOKEN=secret\n");
        self.write(".env", "TOKEN=secret\n");
        chmod(&self.at(".env"), 0o600);
        self.write("conf/local.db", "rows\n");
        self.write("node_modules/x/index.js", "made\n");
        self.write("dist/app.js", "made\n");
        self.write("dist/server/.env", "TOKEN=secret\n");
    }

    pub fn here<T>(&self, clock: fn() -> Millis, work: impl FnOnce(&Here<'_>) -> T) -> T {
        work(&Here {
            root: &self.world.root(),
            home: Some(&self.world.path("private")),
            clock,
            places: None,
        })
    }
}

pub fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Builds the base `shop` repository once per test binary and clones it for each test.
fn template_shop() -> &'static Path {
    static TEMPLATE: std::sync::OnceLock<(tempfile::TempDir, PathBuf)> = std::sync::OnceLock::new();
    &TEMPLATE
        .get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let main = dir.path().join("shop");
            repository(&main);
            let files = [
                (".gitignore", ".env*\nnode_modules\ndist\n*.db\n"),
                ("package.json", "{}\n"),
                ("changed", "old\n"),
                ("staged", "old\n"),
                ("gone", "old\n"),
                ("unlisted", "old\n"),
                ("deep/er/one", "old\n"),
                ("run.sh", "#!/bin/sh\n"),
                ("same", "same\n"),
            ];
            for (name, text) in files {
                write(&main.join(name), text);
            }
            chmod(&main.join("run.sh"), 0o755);
            symlink("same", main.join("link")).unwrap();
            commit(&main);
            (dir, main)
        })
        .1
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let stat = fs::symlink_metadata(&src).unwrap();
        if stat.is_symlink() {
            symlink(fs::read_link(&src).unwrap(), &dst).unwrap();
        } else if stat.is_dir() {
            copy_tree(&src, &dst);
        } else {
            fs::copy(&src, &dst).unwrap();
            fs::set_permissions(&dst, stat.permissions()).unwrap();
        }
    }
}
