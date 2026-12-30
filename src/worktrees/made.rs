//! Which ignored files a program can make again. Everything else that Git ignores can
//! be the only one there is, such as a file with passwords or a database.

use std::ffi::OsStr;
use std::fs;
use std::io::Read as _;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use crate::config::{Output, fits, outputs};
use crate::disk;
use crate::error::Error;
use crate::git;

/// A folder with one of these names comes from the file next to it.
const FROM: [(&str, &[&str]); 7] = [
    (
        "package.json",
        &[
            "node_modules",
            "dist",
            "build",
            "coverage",
            ".next",
            ".nuxt",
            ".output",
            ".svelte-kit",
            ".astro",
            ".turbo",
            ".parcel-cache",
            "storybook-static",
        ],
    ),
    ("Cargo.toml", &["target"]),
    ("pom.xml", &["target"]),
    ("Package.swift", &[".build"]),
    ("Podfile", &["Pods"]),
    ("composer.json", &["vendor"]),
    ("pubspec.yaml", &[".dart_tool", "build"]),
];

/// These only ever come from one program, wherever they are.
const FOLDERS: [&str; 4] = ["__pycache__", ".pytest_cache", ".mypy_cache", ".ruff_cache"];
const FILES: [&str; 3] = [".DS_Store", ".eslintcache", ".stylelintcache"];
const ENDINGS: [&str; 3] = ["pyc", "pyo", "tsbuildinfo"];

/// What a folder with a cache has in it, see <https://bford.info/cachedir/>.
const TAG: (&str, &[u8]) = (
    "CACHEDIR.TAG",
    b"Signature: 8a477f597d28d172789f06886806bc55",
);

/// What PHPStan has in its cache, if a project puts that in a folder of its own. Each `*` is
/// a hash. Nothing in the folder says what it is, so all of it has to be known.
const PHPSTAN: (&str, &[&str]) = (
    ".phpstan-cache",
    &[
        "resultCache.php",
        "cache/directory-listings.bin",
        "cache/PHPStan/cache-cleared",
        "cache/PHPStan/*/*/*.dat",
        "cache/PHPStan/*/*/*.php",
        "cache/locks/odsl-*.lock",
        "cache/nette.configurator/container.journal",
        "cache/nette.configurator/Container_*.php",
        "cache/nette.configurator/Container_*.php.lock",
        "cache/nette.configurator/Container_*.php.meta",
    ],
);

/// A folder with more than this is not looked through, and stays unknown.
const MAX_ENTRIES: usize = 100_000;

/// What the owner of this computer says about their projects.
#[derive(Default)]
pub struct Rules(Vec<Output>);

impl Rules {
    pub fn read(home: Option<&Path>) -> Result<Self, Error> {
        outputs(home).map(Self)
    }

    /// Those for the project of which the repository is here. One of a project that is not
    /// there is about nothing.
    pub fn of(&self, git_dir: &Path) -> Vec<&Output> {
        let is_its = |one: &&Output| {
            git::dirs(Path::new(&one.project)).is_ok_and(|dirs| dirs.shared == git_dir)
        };
        self.0.iter().filter(is_its).collect()
    }
}

/// Whether one of these rules is about this path in the checkout, and it has nothing that
/// the rule does not expect. `ignored` is all that Git ignores there.
pub fn is_output(folder: &Path, path: &Path, ignored: &[PathBuf], rules: &[&Output]) -> bool {
    let is_source = |from: &String| {
        let is_ignored = ignored.iter().any(|path| Path::new(from).starts_with(path));
        let whole = folder.join(from);
        // No link on the way, because that leads to something else than the commit has.
        !is_ignored && is_file(&whole) && whole.canonicalize().is_ok_and(|real| real == whole)
    };
    rules.iter().any(|rule| {
        let base = folder.join(&rule.folder);
        path.starts_with(&base)
            && rule.from.iter().all(is_source)
            && has_only(&base, path, &rule.files, |_| true)
    })
}

/// Whether there is nothing else at `path` than files that fit one of these patterns below
/// `base`. A link, a secret or anything that cannot be read is something else.
fn has_only(
    base: &Path,
    path: &Path,
    patterns: &[impl AsRef<str>],
    can_be: fn(&str) -> bool,
) -> bool {
    let is_known = |file: &Path| {
        let inside = file.strip_prefix(base).ok().and_then(Path::to_str);
        !disk::is_secret(file.file_name().unwrap_or_default().as_bytes())
            && inside.is_some_and(|inside| {
                let mut patterns = patterns.iter();
                patterns.any(|pattern| fits(pattern.as_ref(), inside, can_be))
            })
    };
    let (mut left, mut count) = (vec![path.to_owned()], 0);
    while let Some(path) = left.pop() {
        count += 1;
        let Ok(stat) = fs::symlink_metadata(&path) else {
            return false;
        };
        if stat.is_dir() && count <= MAX_ENTRIES {
            let Ok(entries) = fs::read_dir(&path) else {
                return false;
            };
            for entry in entries.take(MAX_ENTRIES + 1) {
                let Ok(entry) = entry else { return false };
                left.push(entry.path());
            }
        } else if !stat.is_file() || count > MAX_ENTRIES || !is_known(&path) {
            return false;
        }
    }
    true
}

/// Whether a program made this and can do it again. It has to be there, and it is not
/// a link.
pub fn can_be_made_again(path: &Path, is_folder: bool) -> bool {
    let name = path.file_name().unwrap_or_default();
    let is_one = |names: &[&str]| names.iter().any(|known| name == *known);
    if !is_folder {
        let ending = path.extension().and_then(OsStr::to_str);
        return is_one(&FILES) || ending.is_some_and(|ending| ENDINGS.contains(&ending));
    }
    let is_next_to = |file: &str| is_file(&path.with_file_name(file));
    is_one(&FOLDERS)
        || FROM
            .iter()
            .any(|(file, names)| is_one(names) && is_next_to(file))
        || (is_one(&["venv", ".venv"]) && is_file(&path.join("pyvenv.cfg")))
        || is_tagged(&path.join(TAG.0))
        || (is_one(&[PHPSTAN.0]) && has_only(path, path, PHPSTAN.1, is_hash))
}

fn is_hash(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| found.is_file())
}

fn is_tagged(tag: &Path) -> bool {
    let mut start = Vec::new();
    // Opening something else than a file can wait forever.
    let read = |file: fs::File| file.take(TAG.1.len() as u64).read_to_end(&mut start);
    is_file(tag) && fs::File::open(tag).and_then(read).is_ok() && start == TAG.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_alone_is_not_enough() {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name);
        for name in ["target", "node_modules", "dist", "venv", "cache"] {
            fs::create_dir(at(name)).unwrap();
            assert!(!can_be_made_again(&at(name), true), "{name}");
        }
        fs::write(at("Cargo.toml"), "").unwrap();
        fs::write(at("package.json"), "").unwrap();
        fs::write(at("venv/pyvenv.cfg"), "").unwrap();
        fs::write(at("cache/CACHEDIR.TAG"), "Signature: of another kind").unwrap();
        for name in ["target", "node_modules", "dist", "venv", "__pycache__"] {
            assert!(can_be_made_again(&at(name), true), "{name}");
        }
        assert!(!can_be_made_again(&at("cache"), true));
        fs::write(at("cache/CACHEDIR.TAG"), [TAG.1, b"\nmore"].concat()).unwrap();
        assert!(can_be_made_again(&at("cache"), true));

        // A file with the name of such a folder, and the other way around.
        for name in ["target", "dist", ".env", "data.sqlite", "pyc"] {
            assert!(!can_be_made_again(&at(name), false), "{name}");
        }
        for name in [".DS_Store", "x.pyc", "tsconfig.tsbuildinfo"] {
            assert!(can_be_made_again(&at(name), false), "{name}");
            assert!(!can_be_made_again(&at(name), true), "{name}");
        }
    }

    #[test]
    fn a_cache_of_phpstan_counts_if_all_of_it_is_known() {
        let folder = tempfile::tempdir().unwrap();
        let cache = folder.path().join(".phpstan-cache");
        let put = |name: &str| {
            let path = cache.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            path
        };
        for name in [
            "resultCache.php",
            "cache/PHPStan/0a/ff/0aff12.php",
            "cache/PHPStan/0a/ff/0aff12.dat",
            "cache/nette.configurator/Container_0123456789.php.lock",
        ] {
            put(name);
            assert!(can_be_made_again(&cache, true), "{name}");
        }
        for name in [
            "notes.md",
            "cache/PHPStan/0a/ff/mine.php",
            "cache/nette.configurator/Container_mine.php",
            "cache/PHPStan/0a/ff/more/0aff12.php",
            ".env",
        ] {
            let path = put(name);
            assert!(!can_be_made_again(&cache, true), "{name}");
            fs::remove_file(&path).unwrap();
            // The empty folder that is left is nobody's work.
            assert!(can_be_made_again(&cache, true), "{name}");
        }
        let result = cache.join("resultCache.php");
        fs::remove_file(&result).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", &result).unwrap();
        assert!(!can_be_made_again(&cache, true));
        fs::remove_file(&result).unwrap();
        fs::rename(&cache, folder.path().join("other")).unwrap();
        assert!(!can_be_made_again(&folder.path().join("other"), true));
    }
}
