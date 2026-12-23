//! Which ignored files a program can make again. Everything else that Git ignores can
//! be the only one there is, such as a file with passwords or a database.

use std::ffi::OsStr;
use std::fs;
use std::io::Read as _;
use std::path::Path;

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
}
