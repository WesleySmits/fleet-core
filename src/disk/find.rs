//! Which folders can be made or downloaded again. This decides only by names, and by
//! files and folders that only one program makes. It reads and changes nothing.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::entry::{Entry, Kind};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    /// What Cargo built for one project.
    RustTarget,
    NodeModules,
    /// What Next.js built for one project.
    NextBuild,
    /// What Xcode built for all projects.
    XcodeDerivedData,
    HomebrewCache,
    NpmCache,
    PnpmStore,
    YarnCache,
    PipCache,
    UvCache,
    CargoRegistry,
    GoBuildCache,
    /// The cache of some program, or something of which a part cannot be made again.
    /// Only to know: nobody can say whether it can be missed.
    OtherCache,
}

/// What it costs to have it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WayBack {
    Download,
    Rebuild,
    Unknown,
}

/// Where each program keeps what it can get again, below the home folder.
const PLACES: [(&str, Category); 16] = [
    (
        "Library/Developer/Xcode/DerivedData",
        Category::XcodeDerivedData,
    ),
    ("Library/Caches/Homebrew", Category::HomebrewCache),
    (".cache/Homebrew", Category::HomebrewCache),
    (".npm/_cacache", Category::NpmCache),
    ("Library/pnpm/store", Category::PnpmStore),
    (".local/share/pnpm/store", Category::PnpmStore),
    ("Library/Caches/Yarn", Category::YarnCache),
    (".cache/yarn", Category::YarnCache),
    ("Library/Caches/pip", Category::PipCache),
    (".cache/pip", Category::PipCache),
    (".cache/uv", Category::UvCache),
    ("Library/Caches/uv", Category::UvCache),
    (".cargo/registry", Category::CargoRegistry),
    ("Library/Caches/go-build", Category::GoBuildCache),
    (".cache/go-build", Category::GoBuildCache),
    // For another disk than the one of the home folder.
    (".pnpm-store", Category::PnpmStore),
];

/// What there is to know about one folder.
pub struct Sight<'a> {
    pub name: &'a str,
    /// The path from the home folder, if it is in there and not too deep.
    pub below: Option<&'a Path>,
    /// What is at a path from this folder. A link is not followed.
    pub at: &'a dyn Fn(&str) -> Option<Kind>,
}

/// Which kind of folder this is, if any. Whoever asks has to know that it is not in
/// one that [`is_sealed`], and that there is no repository in it.
pub fn find(sight: &Sight<'_>) -> Option<Category> {
    let place = PLACES.iter().find(|(place, _)| {
        let is_here = sight.below == Some(Path::new(place));
        is_here || *place == ".pnpm-store" && sight.name == *place
    });
    let named = match sight.name {
        "target" => Some(Category::RustTarget),
        "node_modules" => Some(Category::NodeModules),
        ".next" => Some(Category::NextBuild),
        _ => place.map(|(_, category)| *category),
    };
    if let Some(category) = named.filter(|category| sight.shows(*category)) {
        return Some(category);
    }
    // Cargo can build for many projects in one folder, so nobody knows whether all of
    // them are still there. The rare file comes first: this is asked for every folder.
    if sight.file(".rustc_info.json") && sight.file("CACHEDIR.TAG") {
        return Some(Category::OtherCache);
    }
    let below = sight.below?;
    let caches = ["Library/Caches", ".cache"].map(Path::new);
    let is_cache = below.parent().is_some_and(|above| caches.contains(&above));
    // A known place without what the program leaves in it is only told.
    let is_known = place.is_some() || below == Path::new(".yarn/berry/cache");
    (is_cache || is_known).then_some(Category::OtherCache)
}

/// What a package manager leaves in `node_modules`, and next to it.
const INSTALLED: [&str; 4] = [
    ".package-lock.json",
    ".modules.yaml",
    ".yarn-integrity",
    ".yarn-state.yml",
];
const LOCKS: [&str; 6] = [
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
];

impl Sight<'_> {
    fn file(&self, path: &str) -> bool {
        (self.at)(path) == Some(Kind::File)
    }

    fn folder(&self, path: &str) -> bool {
        (self.at)(path) == Some(Kind::Folder)
    }

    /// Whether there is something that only the program of this category makes, and
    /// what that needs to make the rest again. A name says nothing: people use the same
    /// ones.
    fn shows(&self, category: Category) -> bool {
        match category {
            Category::RustTarget => self.file("CACHEDIR.TAG") && self.file("../Cargo.toml"),
            Category::NodeModules => {
                self.file("../package.json")
                    && INSTALLED.iter().any(|name| self.file(name))
                    && LOCKS.iter().any(|name| self.file(&format!("../{name}")))
            }
            Category::NextBuild => {
                (self.file("BUILD_ID") || self.file("build-manifest.json"))
                    && self.file("../package.json")
                    && ["app", "pages", "src"]
                        .iter()
                        .any(|name| self.folder(&format!("../{name}")))
            }
            Category::XcodeDerivedData => self.folder("ModuleCache.noindex"),
            Category::HomebrewCache => self.folder("api") && self.folder("downloads"),
            Category::NpmCache => self.folder("content-v2") && self.folder("index-v5"),
            // Later versions than there are now too.
            Category::PnpmStore => (3..30).any(|n| self.folder(&format!("v{n}/files"))),
            Category::YarnCache => (1..10).any(|n| self.folder(&format!("v{n}"))),
            Category::PipCache => self.folder("http-v2") || self.folder("http"),
            Category::UvCache => self.file("CACHEDIR.TAG") && self.folder("archive-v0"),
            Category::CargoRegistry => self.folder("index") && self.folder("cache"),
            // What fuzzing found over days is in here too, and is not built again.
            Category::GoBuildCache => {
                self.file("README") && self.folder("00") && (self.at)("fuzz").is_none()
            }
            Category::OtherCache => true,
        }
    }
}

/// What was seen in one folder of something that cannot be made again.
#[derive(Default)]
pub struct Lasting([bool; 3]);

impl Lasting {
    /// Whether this is something that nobody can make again, in a folder of this
    /// category. That is a repository of commits, or what a build leaves on purpose:
    /// measurements of before, a signed installer and results of tests.
    pub fn is_shown_by(&mut self, category: Category, entry: &Entry<'_>) -> bool {
        let is_folder = entry.kind == Kind::Folder;
        let is_kept = match category {
            Category::RustTarget => matches!(entry.name, b"criterion" | b"bundle"),
            Category::XcodeDerivedData => entry.name.ends_with(b".xcresult"),
            _ => false,
        };
        is_folder && is_kept || self.is_repository(entry)
    }

    /// An empty `.git` is none: uv has one, so that Git leaves its cache alone. The
    /// three parts together are a repository of Git without a checkout.
    pub fn is_repository(&mut self, entry: &Entry<'_>) -> bool {
        let is_empty = entry.kind == Kind::File && entry.apparent_bytes == 0;
        let names: [&[u8]; 4] = [b".git", b".hg", b".jj", b".svn"];
        let is_named = |name: &&[u8]| entry.name.eq_ignore_ascii_case(name);
        if !is_empty && names.iter().any(is_named) {
            return true;
        }
        let parts: [&[u8]; 3] = [b"HEAD", b"objects", b"refs"];
        let Some(part) = parts.iter().position(|part| *part == entry.name) else {
            return false;
        };
        self.0[part] = true;
        self.0 == [true; 3]
    }
}

/// Whether a folder with this name, in one with the name `above`, belongs to a program
/// as it was installed. Nothing in it can be made again on its own.
pub fn is_sealed(above: &str, name: &str) -> bool {
    const BUNDLES: [&str; 13] = [
        "app",
        "appex",
        "bundle",
        "component",
        "framework",
        "kext",
        "photoslibrary",
        "plugin",
        "prefpane",
        "saver",
        "vst3",
        "xcarchive",
        "xpc",
    ];
    // `.app` itself is only a hidden folder.
    let end = name.rsplit_once('.').filter(|(name, _)| !name.is_empty());
    let is_bundle = end.is_some_and(|(_, end)| BUNDLES.contains(&&*end.to_ascii_lowercase()));
    // Editors install into `~/.vscode/extensions` and places like it.
    let is_editor = name == "extensions" && above.starts_with('.');
    is_bundle || is_editor || (above, name) == ("Library", "Application Support")
}

impl Category {
    pub fn is_advised(self) -> bool {
        self != Self::OtherCache
    }

    pub fn way_back(self) -> WayBack {
        match self {
            Self::RustTarget | Self::NextBuild | Self::XcodeDerivedData | Self::GoBuildCache => {
                WayBack::Rebuild
            }
            Self::OtherCache => WayBack::Unknown,
            _ => WayBack::Download,
        }
    }

    /// Why it can go, for people.
    pub fn why(self) -> &'static str {
        match self {
            Self::RustTarget => "Cargo built this and builds it again",
            Self::NodeModules => "installing the packages of the project makes it again",
            Self::NextBuild => "Next.js built this and builds it again",
            Self::XcodeDerivedData => "Xcode built this and builds it again",
            Self::HomebrewCache => "Homebrew downloads again what it needs",
            Self::NpmCache => "npm downloads again what it needs",
            Self::PnpmStore => "pnpm downloads again what it needs",
            Self::YarnCache => "Yarn downloads again what it needs",
            Self::PipCache => "pip downloads again what it needs",
            Self::UvCache => "uv downloads again what it needs",
            Self::CargoRegistry => "Cargo downloads again what it needs",
            Self::GoBuildCache => "Go built this and builds it again",
            Self::OtherCache => "some program keeps this; look first at what it is",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `there` are the paths from the folder. A folder ends with a slash.
    fn seen(path: &str, there: &[&str]) -> Option<Category> {
        find(&Sight {
            name: path.rsplit('/').next().unwrap(),
            below: Some(Path::new(path)),
            at: &|wanted| {
                there.iter().find_map(|one| match one.strip_suffix('/') {
                    Some(folder) => (folder == wanted).then_some(Kind::Folder),
                    None => (*one == wanted).then_some(Kind::File),
                })
            },
        })
    }

    /// Every sign is needed: without one of them it is nothing, or only told.
    fn needs_all(path: &str, signs: &[&str], category: Category) {
        assert_eq!(seen(path, signs), Some(category), "{path} {signs:?}");
        for left_out in signs {
            let others: Vec<_> = signs.iter().filter(|s| *s != left_out).copied().collect();
            let found = seen(path, &others);
            let is_told = found.is_none_or(|found| !found.is_advised());
            assert!(is_told, "{path} without {left_out}");
        }
    }

    #[test]
    fn a_build_folder_needs_every_sign_of_who_made_it() {
        let at = |name: &str| format!("code/work/app/{name}");
        let rust = Category::RustTarget;
        needs_all(&at("target"), &["CACHEDIR.TAG", "../Cargo.toml"], rust);
        for made in INSTALLED {
            for lock in LOCKS.map(|lock| format!("../{lock}")) {
                let signs = ["../package.json", made, &lock];
                needs_all(&at("node_modules"), &signs, Category::NodeModules);
            }
        }
        for made in ["BUILD_ID", "build-manifest.json"] {
            for source in ["../app/", "../pages/", "../src/"] {
                let signs = [made, "../package.json", source];
                needs_all(&at(".next"), &signs, Category::NextBuild);
            }
        }
        // A file is no folder, and a folder no file.
        let signs = ["BUILD_ID", "../package.json", "../app"];
        assert_eq!(seen(&at(".next"), &signs), None);
        let signs = ["CACHEDIR.TAG/", "../Cargo.toml"];
        assert_eq!(seen(&at("target"), &signs), None);
        // Git may have these, so they are nobody's to clean.
        for name in ["dist", "build", "out", "vendor", "Target"] {
            let all = ["../Cargo.toml", "../package.json", "CACHEDIR.TAG"];
            assert_eq!(seen(&at(name), &all), None, "{name}");
        }
    }

    /// Somebody can have thrown away one of the projects of which this is.
    #[test]
    fn a_build_folder_without_its_project_is_only_told() {
        let both = ["CACHEDIR.TAG", ".rustc_info.json"];
        for path in ["code/app/target", "builds/app"] {
            assert_eq!(seen(path, &both), Some(Category::OtherCache));
            assert_eq!(seen(path, &both[..1]), None);
            assert_eq!(seen(path, &both[1..]), None);
        }
    }

    #[test]
    fn a_lock_file_of_another_project_does_not_count() {
        let path = "code/work/app/node_modules";
        let signs = |lock| ["../package.json", ".modules.yaml", lock];
        assert_eq!(
            seen(path, &signs("../yarn.lock")),
            Some(Category::NodeModules)
        );
        assert_eq!(seen(path, &signs("../../yarn.lock")), None);
        assert_eq!(seen(path, &signs("yarn.lock")), None);
    }

    #[test]
    fn it_knows_what_cannot_be_made_again() {
        let shows = |category, kind, apparent_bytes, name: &str| {
            let mut stat = Entry::from_stat(b"", &rustix::fs::stat("/").unwrap());
            (stat.name, stat.kind, stat.apparent_bytes) = (name.as_bytes(), kind, apparent_bytes);
            Lasting::default().is_shown_by(category, &stat)
        };
        let (rust, xcode) = (Category::RustTarget, Category::XcodeDerivedData);
        for name in [".git", ".GIT", ".hg", ".jj", ".svn"] {
            assert!(shows(rust, Kind::Folder, 0, name), "{name}");
            assert!(shows(xcode, Kind::File, 1, name), "{name}");
            assert!(!shows(xcode, Kind::File, 0, name), "{name}");
        }
        for (category, name) in [
            (rust, "criterion"),
            (rust, "bundle"),
            (xcode, "Test-App.xcresult"),
        ] {
            assert!(shows(category, Kind::Folder, 0, name), "{name}");
            assert!(!shows(category, Kind::File, 1, name), "{name}");
            assert!(!shows(Category::NodeModules, Kind::Folder, 0, name));
        }
        for name in ["git", ".github", "HEAD", "criterion-1", "bundles"] {
            assert!(!shows(rust, Kind::Folder, 0, name), "{name}");
        }
    }

    #[test]
    fn a_cache_needs_its_place_and_what_the_program_leaves_there() {
        let signs: [(Category, &[&str]); 9] = [
            (Category::XcodeDerivedData, &["ModuleCache.noindex/"]),
            (Category::HomebrewCache, &["api/", "downloads/"]),
            (Category::NpmCache, &["content-v2/", "index-v5/"]),
            (Category::PnpmStore, &["v10/files/"]),
            (Category::YarnCache, &["v6/"]),
            (Category::PipCache, &["http-v2/"]),
            (Category::UvCache, &["CACHEDIR.TAG", "archive-v0/"]),
            (Category::CargoRegistry, &["index/", "cache/"]),
            (Category::GoBuildCache, &["README", "00/"]),
        ];
        for (place, category) in PLACES {
            let (_, signs) = signs.iter().find(|(one, _)| *one == category).unwrap();
            needs_all(place, signs, category);
            assert!(place.split('/').count() <= super::super::places::DEEPEST);
            // A known place without them is only told, and another place is nothing.
            assert_eq!(seen(place, &[]), Some(Category::OtherCache), "{place}");
            if place != ".pnpm-store" {
                assert_eq!(seen(&format!("code/{place}"), signs), None, "{place}");
            }
        }
        // Nobody can build again what fuzzing found.
        let go = ["README", "00/", "fuzz/"];
        assert_eq!(seen(".cache/go-build", &go), Some(Category::OtherCache));
        for place in [
            "Library/Caches/com.example",
            ".cache/thing",
            ".yarn/berry/cache",
        ] {
            assert_eq!(seen(place, &[]), Some(Category::OtherCache));
        }
        for place in ["", "Library/Caches", ".cache", "Library", ".cache/a/b"] {
            assert_eq!(seen(place, &[]), None, "{place}");
        }
    }

    #[test]
    fn what_was_installed_is_sealed() {
        for (above, name) in [
            ("Applications", "Example.app"),
            ("Applications", "EXAMPLE.APP"),
            ("Contents", "Example Helper.framework"),
            (".vscode", "extensions"),
            (".cursor-server", "extensions"),
            ("Library", "Application Support"),
        ] {
            assert!(is_sealed(above, name), "{above}/{name}");
        }
        for (above, name) in [
            ("code", "app"),
            ("code", ".app"),
            ("code", "my.application"),
            ("code", "extensions"),
            ("code", "Application Support"),
            ("", ""),
        ] {
            assert!(!is_sealed(above, name), "{above}/{name}");
        }
    }
}
