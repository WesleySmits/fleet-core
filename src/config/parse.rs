//! From the text of both files to typed values. Reads no files.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use super::reader::{At, Reader, Table, flag, number, quote, text};
use super::{File, Problem};
use crate::error::{Error, ErrorCode, printable};
use crate::model::{
    Desired, DesiredTarget, DevTool, Digest, Instructions, MAX_PACKAGE_BYTES, OwnerId, Package,
    PackageFile, PackageName, Platform, ProductId, RelativePath, ResourceKind, Route, SKILL_FILE,
    Selection, TargetId, is_label, link_clashes, path_clashes, reserved, split, tree_digest, walk,
};

/// `fleet.toml` as far as it could be read. Whatever is missing was reported.
pub struct Config {
    digest: Digest,
    owner: Option<At<OwnerId>>,
    targets: Vec<TargetDraft>,
    tools: Vec<DevTool>,
    /// The skills of each profile, with their lines.
    pub profiles: BTreeMap<String, BTreeMap<PackageName, u32>>,
}

struct TargetDraft {
    id: Option<At<TargetId>>,
    platform: Option<At<Platform>>,
    /// `Some(None)` for this computer.
    route: Option<Option<Route>>,
    products: BTreeMap<ProductId, String>,
    profiles: BTreeMap<String, u32>,
    /// The profiles of one product only, for each product that has them.
    extra: BTreeMap<ProductId, BTreeMap<String, u32>>,
    projects: Vec<String>,
    instructions: BTreeMap<ProductId, InstructionsDraft>,
}

pub struct InstructionsDraft {
    file: At<String>,
    pub parts: Vec<At<RelativePath>>,
    /// The parts together. Somebody who reads files has to fill this in.
    pub text: Option<String>,
}

impl Config {
    pub fn instructions(&mut self) -> impl Iterator<Item = &mut InstructionsDraft> {
        let targets = self.targets.iter_mut();
        targets.flat_map(|target| target.instructions.values_mut())
    }

    /// The names of the profiles of this target: those for all its products, and those of
    /// one product only.
    pub fn profiles_of(&self, id: &TargetId) -> (Vec<&str>, BTreeMap<&ProductId, Vec<&str>>) {
        fn names(profiles: &BTreeMap<String, u32>) -> Vec<&str> {
            profiles.keys().map(String::as_str).collect()
        }
        let is_it = |target: &&TargetDraft| target.id.as_ref().is_some_and(|at| at.value == *id);
        let Some(target) = self.targets.iter().find(is_it) else {
            return Default::default();
        };
        let extra = target.extra.iter();
        let extra = extra.map(|(product, own)| (product, names(own)));
        (names(&target.profiles), extra.collect())
    }
}

/// `fleet.lock` as far as it could be read. Whatever is missing was reported.
pub struct Lock {
    digest: Digest,
    pub pins: Vec<Pin>,
}

pub struct Pin {
    line: u32,
    pub name: Option<PackageName>,
    requires: BTreeMap<PackageName, u32>,
    pub source: Option<At<RelativePath>>,
    pub paths: Vec<At<RelativePath>>,
    /// Only if every part of it could be read.
    package: Option<Package>,
}

pub fn config(content: &str, problems: &mut Vec<Problem>) -> Option<Config> {
    let mut reader = Reader::new(File::Config, content, problems);
    let mut root = reader.document(content)?;
    let owner = reader.field(&mut root, "owner", text(OwnerId::from_str));

    let mut profiles = BTreeMap::new();
    for (name, mut table) in reader.named_tables(&mut root, "profiles")? {
        let skills = reader.names(&mut table, "skills", text(PackageName::from_str));
        reader.finish(table);
        profiles.insert(name, skills);
    }

    let mut targets = Vec::new();
    let tables = reader.named_tables(&mut root, "targets");
    for (name, table) in tables.unwrap_or_default() {
        targets.push(target(&mut reader, &name, table, &profiles));
    }
    let tables = reader.named_tables(&mut root, "tools").unwrap_or_default();
    let tools = tables.into_iter();
    let tools = tools.filter_map(|(name, table)| tool(&mut reader, &name, table));
    let tools = tools.collect();
    reader.finish(root);
    Some(Config {
        digest: Digest::of(content.as_bytes()),
        owner,
        targets,
        tools,
        profiles,
    })
}

/// Only what differs from the name has to be there.
fn tool(reader: &mut Reader<'_>, name: &str, mut table: Table<'_>) -> Option<DevTool> {
    let id = reader.accept(&quote(name), table.line, name.parse());
    let formula = reader.optional(&mut table, "formula", text(str::parse));
    let command = reader.optional(&mut table, "command", text(str::parse));
    reader.finish(table);
    Some(DevTool {
        name: id?.value,
        // Every name of a tool can be one of these too.
        formula: formula?.map_or_else(|| name.parse().ok(), |given| Some(given.value))?,
        command: command?.map_or_else(|| name.parse().ok(), |given| Some(given.value))?,
    })
}

fn target(
    reader: &mut Reader<'_>,
    name: &str,
    mut table: Table<'_>,
    known: &BTreeMap<String, BTreeMap<PackageName, u32>>,
) -> TargetDraft {
    let id = reader.accept(&quote(name), table.line, name.parse());
    let platforms = [Platform::MacosArm64, Platform::LinuxX86_64].map(|p| (p.name(), p));
    let platform = reader.field(&mut table, "platform", text(one_of(&platforms)));
    let transports = [("local", false), ("ssh", true)];
    let is_ssh = reader.field(&mut table, "transport", text(one_of(&transports)));
    let route = match is_ssh {
        Some(At { value: true, .. }) => route(reader, &mut table).map(Some),
        _ => Some(None),
    };

    let profiles = profiles(reader, &mut table, known);
    let projects = reader.names(&mut table, "projects", text(absolute_path));

    let mut products = BTreeMap::new();
    let mut extra = BTreeMap::new();
    let mut folders = BTreeMap::new();
    let mut files = BTreeMap::new();
    let mut instructions = BTreeMap::new();
    let tables = reader.named_tables(&mut table, "products");
    for (name, mut table) in tables.unwrap_or_default() {
        let id = reader.accept(&quote(&name), table.line, name.parse::<ProductId>());
        let folder = reader.field(&mut table, "skills", text(absolute_path));
        let own = self::profiles(reader, &mut table, known);
        let text = self::instructions(reader, &mut table);
        reader.finish(table);
        let (Some(id), Some(folder)) = (id, folder) else {
            continue;
        };
        let mut only_one = |taken: &mut BTreeMap<_, _>, path: &At<String>, what| {
            // An ordinary Mac disk ignores case, so these would be one.
            let key = path.value.to_ascii_lowercase();
            if let Some(other) = taken.insert(key, id.value.clone()) {
                let message = format!("{} and {other} use the same {what}", id.value);
                reader.problem(path.line, ErrorCode::NameConflict, message);
            }
        };
        only_one(&mut folders, &folder, "skills folder");
        if let Some(text) = text {
            only_one(&mut files, &text.file, "instruction file");
            instructions.insert(id.value.clone(), text);
        }
        if !own.is_empty() {
            extra.insert(id.value.clone(), own);
        }
        products.insert(id.value, folder.value);
    }
    reader.finish(table);
    TargetDraft {
        id,
        platform,
        route,
        products,
        profiles,
        extra,
        projects: projects.into_keys().collect(),
        instructions,
    }
}

fn instructions(reader: &mut Reader<'_>, table: &mut Table<'_>) -> Option<InstructionsDraft> {
    let mut table = reader.inner(table, "instructions")?;
    let file = reader.field(&mut table, "file", text(instruction_file));
    let parts = reader.list(&mut table, "parts", text(relative_path));
    reader.finish(table);
    Some(InstructionsDraft {
        file: file?,
        parts: parts?,
        text: None,
    })
}

fn profiles(
    reader: &mut Reader<'_>,
    table: &mut Table<'_>,
    known: &BTreeMap<String, BTreeMap<PackageName, u32>>,
) -> BTreeMap<String, u32> {
    let profiles = reader.names(table, "profiles", text(|name| Ok(name.to_owned())));
    for (name, line) in &profiles {
        if !known.contains_key(name) {
            let message = format!("there is no profile {}", quote(name));
            reader.problem(*line, ErrorCode::UnknownProfile, message);
        }
    }
    profiles
}

fn route(reader: &mut Reader<'_>, table: &mut Table<'_>) -> Option<Route> {
    let host = reader.field(table, "ssh", text(host));
    let fleet = reader.field(table, "fleet", text(remote_program));
    let ssh_config = reader.optional(table, "ssh_config", text(absolute_path))?;
    Some(Route {
        host: host?.value,
        fleet: fleet?.value,
        ssh_config: ssh_config.map(|path| path.value),
    })
}

pub fn lock(content: &str, problems: &mut Vec<Problem>) -> Option<Lock> {
    let mut reader = Reader::new(File::Lock, content, problems);
    let mut root = reader.document(content)?;
    let mut pins = Vec::new();
    let mut first_lines = BTreeMap::new();
    for mut table in reader.tables(&mut root, "package")? {
        let name = reader.field(&mut table, "name", text(PackageName::from_str));
        if let Some(At { value, line }) = &name {
            if let Some(first) = first_lines.get(value) {
                let message = format!("{value} is already pinned on line {first}");
                reader.problem(*line, ErrorCode::DuplicatePin, message);
            } else {
                first_lines.insert(value.clone(), *line);
            }
        }
        pins.push(pin(&mut reader, name.map(|name| name.value), table));
    }
    reader.finish(root);
    Some(Lock {
        digest: Digest::of(content.as_bytes()),
        pins,
    })
}

fn pin(reader: &mut Reader<'_>, name: Option<PackageName>, mut table: Table<'_>) -> Pin {
    let line = table.line;
    let kind = text(one_of(&[("skill", ResourceKind::Skill)]));
    let kind = reader.field(&mut table, "kind", kind);
    let version = reader.field(&mut table, "version", text(label));
    let license = reader.field(&mut table, "license", text(label));
    let source = reader.field(&mut table, "source", text(relative_path));
    let requires = reader.names(&mut table, "requires", text(PackageName::from_str));

    let mut paths = Vec::new();
    let mut files = Vec::new();
    let mut total: u64 = 0;
    let tables = reader.tables(&mut table, "files");
    // An unreadable path was reported, and may have been the skill file.
    let mut all_paths = tables.is_some();
    for mut table in tables.unwrap_or_default() {
        let path = reader.field(&mut table, "path", text(relative_path));
        let sha256 = reader.field(&mut table, "sha256", text(sha256));
        let size = reader.field(&mut table, "size", number);
        let executable = reader.field(&mut table, "executable", flag);
        reader.finish(table);
        total = total.saturating_add(size.as_ref().map_or(0, |size| size.value));
        if let (Some(path), Some(sha256), Some(size), Some(executable)) =
            (&path, sha256, size, executable)
        {
            files.push(PackageFile {
                path: path.value.clone(),
                sha256: sha256.value,
                size: size.value,
                executable: executable.value,
            });
        }
        all_paths &= path.is_some();
        paths.extend(path);
    }
    reader.finish(table);

    for (index, first) in path_clashes(paths.iter().map(|path| &path.value)) {
        let (path, first) = (&paths[index], &paths[first]);
        let message = format!(
            "{} and {} on line {} cannot exist side by side on every file system",
            quote(path.value.as_str()),
            quote(first.value.as_str()),
            first.line
        );
        reader.problem(path.line, ErrorCode::NameConflict, message);
    }
    if all_paths && !paths.iter().any(|path| path.value.as_str() == SKILL_FILE) {
        let message = format!("the skill has no {SKILL_FILE}");
        reader.problem(line, ErrorCode::MissingFile, message);
    }
    if total > MAX_PACKAGE_BYTES {
        let message = format!("the files hold {total} bytes; at most {MAX_PACKAGE_BYTES} fit");
        reader.problem(line, ErrorCode::PackageTooLarge, message);
    }

    let tree = reader.accept("files", line, tree_digest(&files));
    let package = || {
        Some(Package {
            name: name.clone()?,
            kind: kind?.value,
            version: version?.value,
            license: license?.value,
            source: source.as_ref()?.value.clone(),
            requires: requires.keys().cloned().collect(),
            files,
            tree: tree?.value,
        })
    };
    Pin {
        line,
        package: package(),
        name,
        requires,
        source,
        paths,
    }
}

/// The general instructions have a name like a skill, so no skill can have it.
fn keep_reserved(config: &Config, lock: &Lock, problems: &mut Vec<Problem>) {
    let reserved = config.owner.as_ref().map(|owner| reserved(&owner.value));
    let Some(Ok(name)) = reserved else {
        return;
    };
    let pinned = lock
        .pins
        .iter()
        .filter(|pin| pin.name.as_ref() == Some(&name));
    let pinned = pinned.map(|pin| (File::Lock, pin.line));
    let listed = config
        .profiles
        .values()
        .filter_map(|skills| skills.get(&name));
    for (file, line) in listed.map(|line| (File::Config, *line)).chain(pinned) {
        let message = format!("{name} is the name of the general instructions, not of a skill");
        problems.push(Problem::new(
            file,
            Some(line),
            ErrorCode::NameConflict,
            message,
        ));
    }
}

/// Checks what the two files say about each other.
pub fn combine(config: Config, lock: Lock, problems: &mut Vec<Problem>) -> Option<Desired> {
    keep_reserved(&config, &lock, problems);
    let mut problem = |file, line, code, message: String| {
        problems.push(Problem::new(file, Some(line), code, message));
    };
    let mut pins: BTreeMap<&PackageName, &Pin> = BTreeMap::new();
    for pin in &lock.pins {
        if let Some(name) = &pin.name {
            pins.entry(name).or_insert(pin);
        }
    }
    let requires = |name| {
        pins.get(name)
            .into_iter()
            .flat_map(|pin| pin.requires.keys())
    };

    // A pin without a readable name could be any of the missing ones.
    if lock.pins.iter().all(|pin| pin.name.is_some()) {
        let selected = config
            .profiles
            .values()
            .map(|skills| (File::Config, skills));
        let required = lock.pins.iter().map(|pin| (File::Lock, &pin.requires));
        for (file, names) in selected.chain(required) {
            for (name, line) in names.iter().filter(|(name, _)| !pins.contains_key(name)) {
                let message = format!("{name} is not pinned in the lock file");
                problem(file, *line, ErrorCode::MissingPin, message);
            }
        }
    }
    for (from, to) in walk(pins.keys().copied(), requires).cycles {
        let line = pins[from].requires[to];
        let message = format!("{from} requires {to}, which in turn requires {from}");
        problem(File::Lock, line, ErrorCode::DependencyCycle, message);
    }
    let none = BTreeMap::new();
    for target in &config.targets {
        let mut told = BTreeSet::new();
        // First what goes to every product, then that with what one of them adds.
        for own in [&none].into_iter().chain(target.extra.values()) {
            let profiles = target.profiles.keys().chain(own.keys());
            let profiles = profiles.filter_map(|name| config.profiles.get(name));
            let skills = profiles.flatten().map(|(name, line)| (name, *line));
            let skills = skills.filter(|(name, _)| pins.contains_key(name));
            let skills: BTreeMap<_, _> = skills.collect();
            let linked = walk(skills.keys().copied(), requires).order;
            for (name, first) in link_clashes(linked) {
                if !told.insert(BTreeSet::from([name, first])) {
                    continue;
                }
                let (file, line) = match (skills.get(name), pins.get(name)) {
                    (Some(line), _) => (File::Config, *line),
                    (None, Some(pin)) => (File::Lock, pin.line),
                    (None, None) => continue,
                };
                let link = name.link_name();
                let target = target.id.as_ref().map_or("?", |id| id.value.as_str());
                let message =
                    format!("{name} and {first} would both be linked as {link} on target {target}");
                problem(file, line, ErrorCode::NameConflict, message);
            }
        }
    }

    if !problems.is_empty() {
        return None;
    }
    let targets = config.targets.into_iter();
    let targets = targets.map(|target| wanted(target, &config.profiles));
    let targets = targets.collect::<Option<_>>()?;
    let packages = lock.pins.into_iter().map(|pin| {
        let package = pin.package?;
        Some((package.name.clone(), package))
    });
    let profiles = config.profiles.into_iter();
    let profiles = profiles.map(|(name, skills)| (name, skills.into_keys().collect()));
    Some(Desired {
        config: config.digest,
        lock: lock.digest,
        owner: config.owner?.value,
        profiles: profiles.collect(),
        targets,
        packages: packages.collect::<Option<_>>()?,
        tools: config.tools,
    })
}

/// `None` if a part of it had a problem.
fn wanted(
    target: TargetDraft,
    profiles: &BTreeMap<String, BTreeMap<PackageName, u32>>,
) -> Option<(TargetId, DesiredTarget)> {
    let mut skills = Selection::new();
    for profile in target.profiles.keys() {
        for name in profiles.get(profile)?.keys() {
            let profiles = skills.entry(name.clone()).or_default();
            profiles.insert(profile.clone());
        }
    }
    let extra = target.extra.into_iter();
    let extra = extra.map(|(product, own)| (product, own.into_keys().collect()));
    let instructions = target.instructions.into_iter().map(|(product, draft)| {
        let (file, text) = (draft.file.value, draft.text?);
        let parts = draft.parts.into_iter().map(|part| part.value).collect();
        Some((product, Instructions { file, text, parts }))
    });
    let value = DesiredTarget {
        platform: target.platform?.value,
        route: target.route?,
        products: target.products,
        instructions: instructions.collect::<Option<_>>()?,
        skills,
        extra: extra.collect(),
        projects: target.projects,
    };
    Some((target.id?.value, value))
}

fn one_of<T: Copy>(options: &[(&str, T)]) -> impl Fn(&str) -> Result<T, Error> {
    move |text| {
        let found = options.iter().find(|(name, _)| *name == text);
        found.map(|(_, value)| *value).ok_or_else(|| {
            let names: Vec<_> = options.iter().map(|(name, _)| *name).collect();
            invalid(format!("expected {}", names.join(" or ")))
        })
    }
}

fn invalid(message: impl AsRef<str>) -> Error {
    Error::new(ErrorCode::InvalidValue, message)
}

fn relative_path(text: &str) -> Result<RelativePath, Error> {
    text.parse()
        .map_err(|e: Error| Error::new(ErrorCode::UnsafePath, e.to_string()))
}

/// What a shell takes for one plain word, whichever shell it is.
fn is_plain(text: &str, also: &[u8]) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b) || also.contains(&b);
    text.len() <= 255 && text.bytes().all(plain)
}

/// A name or alias that `ssh` knows, also with a user. Neither can be an option or hold
/// anything that a shell takes for more, because `ssh` can pass both on to one.
pub fn host(text: &str) -> Result<String, Error> {
    let is_name = |part: &str| is_plain(part, b"") && !part.is_empty() && !part.starts_with('-');
    if text.len() <= 255 && text.splitn(2, '@').all(is_name) {
        return Ok(text.to_owned());
    }
    let expected = "expected a host of letters, digits, '.', '_' and '-', with or without \
                    'user@' in front of it. Neither starts with '-'. Your SSH configuration can \
                    hold the port and address";
    Err(invalid(expected))
}

/// The shell of the other computer gets this path without quotes.
pub fn remote_program(text: &str) -> Result<String, Error> {
    if is_plain(text, b"/") {
        return absolute_path(text);
    }
    let expected = "expected an absolute path of letters, digits, '/', '.', '_' and '-'";
    Err(Error::new(ErrorCode::UnsafePath, expected))
}

/// Home folders can have any name, so this refuses only what has no single
/// clear meaning. The target decides whether the folder can be used.
pub fn absolute_path(text: &str) -> Result<String, Error> {
    let clear = text.strip_prefix('/').is_some_and(|rest| {
        rest.split('/').all(|part| !matches!(part, "" | "." | "..")) && printable(text) == text
    });
    if clear {
        Ok(text.to_owned())
    } else {
        let expected = "expected an absolute path without '~', invisible characters, or empty, '.' or '..' parts";
        Err(Error::new(ErrorCode::UnsafePath, expected))
    }
}

fn instruction_file(text: &str) -> Result<String, Error> {
    let file = absolute_path(text)?;
    split(&file)?;
    Ok(file)
}

fn sha256(text: &str) -> Result<Digest, Error> {
    format!("sha256:{text}")
        .parse()
        .map_err(|_| invalid("expected 64 lowercase hexadecimal digits"))
}

fn label(text: &str) -> Result<String, Error> {
    if is_label(text) {
        Ok(text.to_owned())
    } else {
        Err(invalid("expected 1 to 128 printable ASCII characters"))
    }
}
