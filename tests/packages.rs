mod support;

use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use fleet::error::ErrorCode;
use fleet::model::{
    Digest, MAX_PACKAGE_BYTES, Package, PackageFile, ResourceKind, RunId, tree_digest,
};
use fleet::store::{DifferenceKind, STORE_LOCK, Store};
use support::{code, empty_store, snapshot};

/// More than one part, so that a test can also stop halfway.
const LARGE: usize = 100 * 1024;

fn run(n: u8) -> RunId {
    RunId::from_random([n; 16])
}

fn pin(files: &[(&str, &[u8], bool)]) -> Package {
    let files: Vec<PackageFile> = files
        .iter()
        .map(|(path, contents, executable)| PackageFile {
            path: path.parse().unwrap(),
            sha256: Digest::of(contents),
            size: contents.len() as u64,
            executable: *executable,
        })
        .collect();
    Package {
        name: "example/format-note".parse().unwrap(),
        kind: ResourceKind::Skill,
        version: "1.0.0".into(),
        license: "MIT".into(),
        source: "skills/format-note".parse().unwrap(),
        requires: Default::default(),
        tree: tree_digest(&files).unwrap(),
        files,
    }
}

const LARGE_TEXT: &[u8] = &[b'x'; LARGE];
const FILES: [(&str, &[u8], bool); 4] = [
    ("SKILL.md", b"# Format a note\n", false),
    ("Scripts/Run.sh", b"#!/bin/sh\n", true),
    ("Scripts/lib/large.txt", LARGE_TEXT, false),
    ("empty", b"", false),
];

fn package() -> Package {
    pin(&FILES)
}

fn store_all(store: &Store) {
    for (_, contents, _) in FILES {
        let size = contents.len() as u64;
        store
            .store_object(&Digest::of(contents), size, contents)
            .unwrap();
    }
}

fn build(store: &Store, package: &Package) -> Result<(), fleet::error::Error> {
    let lock = store.lock(STORE_LOCK).unwrap();
    store.build_release(&lock, &run(1), &package.tree, &package.files)
}

fn clean(store: &Store) -> Result<(), fleet::error::Error> {
    let lock = store.lock(STORE_LOCK).unwrap();
    store.remove_staging(&lock, &run(1))
}

fn object(root: &Path, digest: &Digest) -> PathBuf {
    let (folder, name) = digest.hex().split_at(2);
    root.join("objects").join(folder).join(name)
}

fn release(root: &Path, package: &Package) -> PathBuf {
    root.join("releases").join(package.tree.hex())
}

/// The folder of a lock file, with the source of `package()` in it.
fn write_source(folder: &Path) -> PathBuf {
    let source = folder.join("skills/format-note");
    fs::create_dir_all(source.join("Scripts/lib")).unwrap();
    for (path, contents, _) in FILES {
        fs::write(source.join(path), contents).unwrap();
    }
    source
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// Writes to a file or folder that is read-only, as another program could.
fn force(path: &Path, change: impl FnOnce(&Path)) {
    let folder = path.parent().unwrap();
    let old = fs::metadata(folder).unwrap().permissions();
    chmod(folder, 0o700);
    change(path);
    fs::set_permissions(folder, old).unwrap();
}

fn overwrite(path: &Path, contents: &[u8]) {
    let mode = fs::metadata(path).unwrap().mode();
    chmod(path, 0o600);
    fs::write(path, contents).unwrap();
    chmod(path, mode & 0o7777);
}

#[test]
fn other_process() {
    let Some((job, store)) = support::job() else {
        return;
    };
    match job.as_str() {
        "object" => {
            let digest = Digest::of(LARGE_TEXT);
            let stored = store.store_object(&digest, LARGE as u64, LARGE_TEXT);
            stored.unwrap();
        }
        "build" => build(&store, &package()).unwrap(),
        "clean" => clean(&store).unwrap(),
        "race" => {
            support::ready();
            for i in 0..RACES {
                let package = numbered(i);
                let contents = i.to_string();
                store
                    .store_object(
                        &package.files[0].sha256,
                        contents.len() as u64,
                        contents.as_bytes(),
                    )
                    .unwrap();
                // Both work for the same run, so in the same staging folder.
                build(&store, &package).unwrap();
                clean(&store).unwrap();
            }
        }
        _ => panic!("unknown job {job}"),
    }
}

const RACES: usize = 25;

fn numbered(i: usize) -> Package {
    pin(&[("SKILL.md", i.to_string().as_bytes(), false)])
}

#[test]
fn contents_come_back_as_they_were_stored() {
    let (_scratch, root, store) = empty_store();
    // Larger than a document may be.
    let large = vec![b'x'; 1_500_000];
    for contents in [&b""[..], b"abc", &large] {
        let digest = Digest::of(contents);
        let mut out = Vec::new();
        assert_eq!(
            code(store.read_object(&digest, &mut out)),
            ErrorCode::MissingObject
        );
        for _ in 0..2 {
            let size = contents.len() as u64;
            store.store_object(&digest, size, contents).unwrap();
            out.clear();
            assert_eq!(store.read_object(&digest, &mut out).unwrap(), size);
            assert!(out == contents);
        }
        let mode = fs::metadata(object(&root, &digest)).unwrap().mode();
        assert_eq!(mode & 0o7777, 0o600);
    }
}

#[test]
fn contents_that_are_not_what_was_promised_are_not_stored() {
    let (_scratch, root, store) = empty_store();
    let good = Digest::of(LARGE_TEXT);
    let size = LARGE as u64;
    let mut flipped = LARGE_TEXT.to_vec();
    flipped[LARGE / 2] ^= 1;
    let longer = [LARGE_TEXT, b"x"].concat();
    let refused = |store: &Store| {
        for (size, contents) in [
            (size, &flipped[..]),
            (size, &LARGE_TEXT[1..]),
            (size, b""),
            (size, &longer),
            // The right contents with a wrong size.
            (size - 1, LARGE_TEXT),
            (size + 1, LARGE_TEXT),
            (0, LARGE_TEXT),
        ] {
            let result = store.store_object(&good, size, contents);
            assert_eq!(code(result), ErrorCode::ContentMismatch, "{size}");
        }
    };
    refused(&store);
    assert_eq!(
        code(store.read_object(&good, &mut io::sink())),
        ErrorCode::MissingObject
    );
    let folder = object(&root, &good);
    let left = fs::read_dir(folder.parent().unwrap()).unwrap().count();
    assert_eq!(left, 0, "temporary files");

    // The same answer when the object is already there.
    store.store_object(&good, size, LARGE_TEXT).unwrap();
    refused(&store);
    assert!(store.missing_objects(&[good]).unwrap().is_empty());
}

#[test]
fn storing_reads_at_most_one_byte_too_many() {
    let (_scratch, _, store) = empty_store();
    let mut endless = io::repeat(b'x').take(u64::MAX);
    let result = store.store_object(&Digest::of(b"x"), 10, &mut endless);
    assert_eq!(code(result), ErrorCode::ContentMismatch);
    assert_eq!(endless.limit(), u64::MAX - 11);

    let too_large = MAX_PACKAGE_BYTES + 1;
    let result = store.store_object(&Digest::of(b"x"), too_large, &mut endless);
    assert_eq!(code(result), ErrorCode::PackageTooLarge);
    assert_eq!(endless.limit(), u64::MAX - 11);
}

#[test]
fn a_failing_input_is_not_mistaken_for_its_end() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("the connection is gone"))
        }
    }
    let (_scratch, _, store) = empty_store();
    let digest = Digest::of(b"abc");
    let error = store
        .store_object(&digest, 3, b"abc".chain(Broken))
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Internal);
    assert!(error.to_string().contains("connection is gone"), "{error}");
    assert_eq!(
        code(store.read_object(&digest, &mut io::sink())),
        ErrorCode::MissingObject
    );
}

#[test]
fn a_damaged_object_is_noticed_and_only_replaced_by_good_contents() {
    let (scratch, root, store) = empty_store();
    let digest = Digest::of(LARGE_TEXT);
    let other = Digest::of(b"abc");
    store.store_object(&other, 3, &b"abc"[..]).unwrap();
    let outside = scratch.path().join("outside");
    fs::write(&outside, LARGE_TEXT).unwrap();
    let path = object(&root, &digest);

    let damages: [fn(&Path, &Path); 5] = [
        |path, _| {
            let mut contents = LARGE_TEXT.to_vec();
            contents[LARGE - 1] ^= 1;
            fs::write(path, contents).unwrap();
        },
        |path, _| fs::write(path, &LARGE_TEXT[1..]).unwrap(),
        |path, _| fs::write(path, "").unwrap(),
        |path, _| fs::write(path, [LARGE_TEXT, b"x"].concat()).unwrap(),
        // Even though the link leads to the right contents.
        |path, outside| {
            fs::remove_file(path).unwrap();
            symlink(outside, path).unwrap();
        },
    ];
    for (i, damage) in damages.iter().enumerate() {
        store
            .store_object(&digest, LARGE as u64, LARGE_TEXT)
            .unwrap();
        damage(&path, &outside);
        assert_eq!(
            code(store.read_object(&digest, &mut io::sink())),
            ErrorCode::DamagedObject,
            "{i}"
        );
        let wanted = [other.clone(), digest.clone(), Digest::of(b"never stored")];
        assert_eq!(store.missing_objects(&wanted).unwrap(), wanted[1..], "{i}");

        let bad = store.store_object(&digest, 3, &b"bad"[..]);
        assert_eq!(code(bad), ErrorCode::ContentMismatch);
        assert_eq!(
            code(store.read_object(&digest, &mut io::sink())),
            ErrorCode::DamagedObject,
            "{i}"
        );

        store
            .store_object(&digest, LARGE as u64, LARGE_TEXT)
            .unwrap();
        store.read_object(&digest, &mut io::sink()).unwrap();
        assert!(!path.is_symlink());
    }
    assert!(fs::read(&outside).unwrap() == LARGE_TEXT);
}

#[test]
fn a_release_holds_read_only_copies_of_the_pinned_files() {
    let (_scratch, root, store) = empty_store();
    let package = package();
    assert_eq!(
        code(store.verify_release(&package.tree, &package.files)),
        ErrorCode::MissingRelease
    );
    store_all(&store);
    build(&store, &package).unwrap();
    store.verify_release(&package.tree, &package.files).unwrap();

    let release = release(&root, &package);
    for (path, contents, executable) in FILES {
        let path = release.join(path);
        let stat = fs::symlink_metadata(&path).unwrap();
        assert!(fs::read(&path).unwrap() == contents);
        let mode = if executable { 0o555 } else { 0o444 };
        assert_eq!(stat.mode() & 0o7777, mode, "{path:?}");
        assert_eq!(stat.nlink(), 1, "{path:?} shares its contents");
    }
    for folder in ["", "Scripts", "Scripts/lib"] {
        let mode = fs::metadata(release.join(folder)).unwrap().mode();
        assert_eq!(mode & 0o7777, 0o555, "{folder}");
    }

    // A second build reuses it, also without the objects.
    let before = fs::metadata(&release).unwrap().ino();
    fs::remove_dir_all(root.join("objects")).unwrap();
    build(&store, &package).unwrap();
    assert_eq!(fs::metadata(&release).unwrap().ino(), before);
}

#[test]
fn every_change_to_a_release_is_found_and_nothing_is_repaired() {
    use DifferenceKind::*;
    type Change = fn(&Path);
    let cases: [(Change, &[(&str, DifferenceKind)]); 16] = [
        (
            |r| overwrite(&r.join("SKILL.md"), b"# Format a nota\n"),
            &[("SKILL.md", Contents)],
        ),
        (
            |r| overwrite(&r.join("SKILL.md"), b"# Format a note"),
            &[("SKILL.md", Contents)],
        ),
        (
            |r| overwrite(&r.join("empty"), b"x"),
            &[("empty", Contents)],
        ),
        (
            |r| force(&r.join("SKILL.md"), |p| fs::remove_file(p).unwrap()),
            &[("SKILL.md", Missing)],
        ),
        (
            |r| force(&r.join("extra"), |p| fs::write(p, "").unwrap()),
            &[("extra", Extra)],
        ),
        (
            |r| {
                force(&r.join("Scripts/lib/.DS_Store"), |p| {
                    fs::write(p, "").unwrap()
                })
            },
            &[("Scripts/lib/.DS_Store", Extra)],
        ),
        (
            |r| force(&r.join("new"), |p| fs::create_dir(p).unwrap()),
            &[("new", Extra)],
        ),
        // A link to the same contents is still not the file.
        (
            |r| {
                force(&r.join("SKILL.md"), |p| {
                    let copy = p.parent().unwrap().parent().unwrap().join("copy");
                    fs::rename(p, &copy).unwrap();
                    symlink(copy, p).unwrap();
                })
            },
            &[("SKILL.md", Type)],
        ),
        (
            |r| {
                force(&r.join("empty"), |p| {
                    fs::remove_file(p).unwrap();
                    assert!(Command::new("mkfifo").arg(p).status().unwrap().success());
                })
            },
            &[("empty", Type)],
        ),
        (
            |r| {
                force(&r.join("Scripts"), |p| {
                    let copy = p.parent().unwrap().parent().unwrap().join("copy");
                    chmod(p, 0o700);
                    fs::rename(p, &copy).unwrap();
                    symlink(copy, p).unwrap();
                })
            },
            &[
                ("Scripts", Type),
                ("Scripts/Run.sh", Missing),
                ("Scripts/lib/large.txt", Missing),
            ],
        ),
        (
            |r| chmod(&r.join("Scripts/Run.sh"), 0o444),
            &[("Scripts/Run.sh", Permissions)],
        ),
        (
            |r| chmod(&r.join("SKILL.md"), 0o555),
            &[("SKILL.md", Permissions)],
        ),
        (
            |r| chmod(&r.join("SKILL.md"), 0),
            &[("SKILL.md", Permissions)],
        ),
        (
            |r| chmod(&r.join("Scripts/lib"), 0o755),
            &[("Scripts/lib", Permissions)],
        ),
        (|r| chmod(r, 0o755), &[(".", Permissions)]),
        // macOS sees no difference between these names, Linux does.
        (
            |r| {
                force(&r.join("empty"), |p| {
                    fs::rename(p, p.with_file_name("Empty")).unwrap()
                })
            },
            &[("Empty", Extra), ("empty", Missing)],
        ),
    ];
    for (i, (change, expected)) in cases.into_iter().enumerate() {
        let (_scratch, root, store) = empty_store();
        let package = package();
        store_all(&store);
        build(&store, &package).unwrap();
        change(&release(&root, &package));
        let before = snapshot_modes(&root);

        let found = store
            .compare_release(&package.tree, &package.files)
            .unwrap();
        let found: Vec<_> = found.iter().map(|d| (d.path.as_str(), d.kind)).collect();
        assert_eq!(found, expected, "case {i}");
        for result in [
            store.verify_release(&package.tree, &package.files),
            build(&store, &package),
        ] {
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::ModifiedRelease, "case {i}");
            assert!(error.to_string().contains(expected[0].0), "{error}");
        }
        assert_eq!(snapshot_modes(&root), before, "case {i}");
    }
}

/// Names and permissions only: some of these files cannot be read.
fn snapshot_modes(folder: &Path) -> String {
    let out = Command::new("ls").arg("-lR").arg(folder).output().unwrap();
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn a_long_list_of_changes_is_cut_off_without_inventing_any() {
    let (_scratch, root, store) = empty_store();
    let package = package();
    store_all(&store);
    build(&store, &package).unwrap();
    let release = release(&root, &package);
    chmod(&release, 0o755);
    for i in 0..500 {
        let name = format!("Extra-{i}-\u{1b}[2J{}", "x".repeat(200));
        fs::write(release.join(name), "").unwrap();
    }
    chmod(&release, 0o555);
    let found = store
        .compare_release(&package.tree, &package.files)
        .unwrap();
    assert_eq!(found.len(), 20);
    assert!(found.iter().all(|d| d.kind == DifferenceKind::Extra));
    let error = store
        .verify_release(&package.tree, &package.files)
        .unwrap_err();
    let text = error.to_string();
    assert!(text.len() < 4000 && !text.contains('\u{1b}'), "{text}");
}

#[test]
fn a_release_is_not_built_from_missing_or_damaged_objects() {
    let (_scratch, root, store) = empty_store();
    let package = package();
    store_all(&store);
    let path = object(&root, &package.files[2].sha256);
    fs::write(&path, &LARGE_TEXT[1..]).unwrap();
    assert_eq!(code(build(&store, &package)), ErrorCode::DamagedObject);
    fs::remove_file(&path).unwrap();
    assert_eq!(code(build(&store, &package)), ErrorCode::MissingObject);
    assert!(store.list("releases").unwrap().is_empty());

    // The parts that the failed attempts left do not end up in the release.
    let staged = root.join("staging").join(run(1).as_str());
    let staged = staged.join(package.tree.hex());
    fs::write(staged.join("leftover"), "").unwrap();
    store_all(&store);
    build(&store, &package).unwrap();
}

#[test]
fn a_file_list_that_cannot_be_right_is_refused_before_any_work() {
    let (_scratch, root, store) = empty_store();
    let good = package();
    let with = |change: fn(&mut Package)| {
        let mut package = good.clone();
        change(&mut package);
        package.tree = tree_digest(&package.files).unwrap();
        package
    };
    let mut other_tree = good.clone();
    other_tree.tree = Digest::of(b"other");
    for (package, expected) in [
        (other_tree, ErrorCode::InvalidValue),
        (
            with(|p| p.files[0].path = "scripts/x".parse().unwrap()),
            ErrorCode::NameConflict,
        ),
        (
            with(|p| p.files.push(p.files[0].clone())),
            ErrorCode::NameConflict,
        ),
        (
            with(|p| p.files[0].size = MAX_PACKAGE_BYTES),
            ErrorCode::PackageTooLarge,
        ),
        (
            with(|p| p.files[0].size = u64::MAX),
            ErrorCode::PackageTooLarge,
        ),
    ] {
        let (tree, files) = (&package.tree, &package.files[..]);
        assert_eq!(code(build(&store, &package)), expected);
        assert_eq!(code(store.verify_release(tree, files)), expected);
        let imported = store.import_package(Path::new("/nowhere"), &package);
        assert_eq!(code(imported), expected);
    }
    // Only the lock.
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);

    // The right digest with a wrong size only shows when the object is read.
    store_all(&store);
    let package = with(|p| p.files[0].size += 1);
    assert_eq!(code(build(&store, &package)), ErrorCode::ContentMismatch);
    assert!(store.list("releases").unwrap().is_empty());
}

#[test]
fn a_pinned_source_folder_becomes_a_release() {
    let (scratch, _, store) = empty_store();
    let package = package();
    let source = write_source(scratch.path());
    // Files that are not pinned are not looked at.
    fs::write(source.join("notes.txt"), "private").unwrap();
    store.import_package(scratch.path(), &package).unwrap();
    build(&store, &package).unwrap();
    assert_eq!(
        store.missing_objects(&[Digest::of(b"private")]).unwrap(),
        [Digest::of(b"private")]
    );
}

#[test]
fn a_source_that_is_not_exactly_what_was_pinned_is_refused() {
    fn link(path: &Path) {
        let copy = path.with_file_name("copy");
        fs::rename(path, &copy).unwrap();
        symlink(copy, path).unwrap();
    }
    type Change = fn(&Path);
    let cases: [(Change, ErrorCode, &str); 9] = [
        (
            |s| fs::write(s.join("SKILL.md"), "# Format a nota\n").unwrap(),
            ErrorCode::ContentMismatch,
            "SKILL.md",
        ),
        (
            |s| fs::write(s.join("empty"), "x").unwrap(),
            ErrorCode::ContentMismatch,
            "empty",
        ),
        (
            |s| fs::remove_file(s.join("SKILL.md")).unwrap(),
            ErrorCode::MissingFile,
            "SKILL.md",
        ),
        (
            |s| link(&s.join("SKILL.md")),
            ErrorCode::UnsafePath,
            "SKILL.md",
        ),
        (
            |s| link(&s.join("Scripts/lib")),
            ErrorCode::UnsafePath,
            "Scripts/lib/large.txt",
        ),
        (link, ErrorCode::UnsafePath, "skills/format-note"),
        (
            |s| link(s.parent().unwrap()),
            ErrorCode::UnsafePath,
            "skills/format-note",
        ),
        (
            |s| {
                fs::remove_file(s.join("empty")).unwrap();
                let made = Command::new("mkfifo").arg(s.join("empty")).status();
                assert!(made.unwrap().success());
            },
            ErrorCode::InvalidValue,
            "empty",
        ),
        (
            |s| {
                fs::remove_file(s.join("empty")).unwrap();
                fs::create_dir(s.join("empty")).unwrap();
            },
            ErrorCode::InvalidValue,
            "empty",
        ),
    ];
    for (i, (change, expected, path)) in cases.into_iter().enumerate() {
        let (scratch, _, store) = empty_store();
        let folder = scratch.path().join("config");
        change(&write_source(&folder));
        let error = store.import_package(&folder, &package()).unwrap_err();
        assert_eq!(error.code, expected, "case {i}: {error}");
        assert!(error.to_string().contains(path), "case {i}: {error}");
    }
}

#[test]
fn a_source_that_changes_while_it_is_read_is_never_stored_wrongly() {
    const SIZE: usize = 1024 * 1024;
    let contents = vec![b'a'; SIZE];
    let (scratch, _, store) = empty_store();
    let package = pin(&[("SKILL.md", &contents, false)]);
    let source = scratch.path().join("skills/format-note");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("SKILL.md"), &contents).unwrap();
    let digest = &package.files[0].sha256;

    let done = AtomicBool::new(false);
    let (mut stored, mut refused) = (0, 0);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .open(source.join("SKILL.md"))
                .unwrap();
            for letter in [b"b", b"a"].into_iter().cycle() {
                file.seek(SeekFrom::Start(SIZE as u64 / 2)).unwrap();
                file.write_all(letter).unwrap();
                if done.load(Ordering::Acquire) {
                    break;
                }
            }
        });
        for _ in 0..200 {
            let _ = fs::remove_dir_all(scratch.path().join("fleet/objects"));
            match store.import_package(scratch.path(), &package) {
                Ok(()) => {
                    store.read_object(digest, &mut io::sink()).unwrap();
                    stored += 1;
                }
                Err(e) => {
                    assert_eq!(e.code, ErrorCode::ContentMismatch, "{e}");
                    assert_eq!(
                        code(store.read_object(digest, &mut io::sink())),
                        ErrorCode::MissingObject
                    );
                    refused += 1;
                }
            }
            if refused > 0 && stored > 0 {
                break;
            }
        }
        done.store(true, Ordering::Release);
    });
    assert!(refused > 0, "the file never changed at the right moment");
}

#[test]
fn planted_links_lead_nothing_outside_the_state_folder() {
    let package = package();
    let digest = package.files[0].sha256.clone();
    let (folder, _) = digest.hex().split_at(2);
    let run_folder = format!("staging/{}", run(1));
    for (place, build_fails) in [
        ("objects".to_owned(), true),
        (format!("objects/{folder}"), true),
        ("releases".to_owned(), true),
        (format!("releases/{}", package.tree.hex()), true),
        ("staging".to_owned(), true),
        (run_folder.clone(), true),
        // Only this one is removed, because it is where the work begins.
        (format!("{run_folder}/{}", package.tree.hex()), false),
    ] {
        let (scratch, root, store) = empty_store();
        let outside = scratch.path().join("outside");
        fs::create_dir_all(outside.join(package.tree.hex())).unwrap();
        fs::write(outside.join("theirs"), "theirs").unwrap();
        write_source(scratch.path());
        let before = snapshot(&outside);
        let link = root.join(&place);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(&outside, &link).unwrap();

        let result = store
            .import_package(scratch.path(), &package)
            .and_then(|()| build(&store, &package));
        if build_fails {
            assert_eq!(code(result), ErrorCode::UnsafeStorage, "{place}");
        } else {
            result.unwrap();
        }
        let _ = store.verify_release(&package.tree, &package.files);
        let _ = store.missing_objects(std::slice::from_ref(&digest));
        let removed = clean(&store);
        assert_eq!(removed.is_err(), place == "staging", "{place}");
        assert_eq!(snapshot(&outside), before, "{place}");
    }
}

#[test]
fn removing_staging_touches_nothing_else() {
    let (scratch, root, store) = empty_store();
    clean(&store).unwrap();
    let outside = scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("theirs"), "theirs").unwrap();
    for n in [1, 2] {
        let folder = root.join("staging").join(run(n).as_str());
        fs::create_dir_all(folder.join("a/b")).unwrap();
        fs::write(folder.join("a/b/file"), "").unwrap();
        symlink(&outside, folder.join("a/link")).unwrap();
        symlink(outside.join("theirs"), folder.join("a/b/link")).unwrap();
        chmod(&folder.join("a/b"), 0o555);
        chmod(&folder.join("a"), 0o555);
    }
    let theirs = snapshot(&outside);
    let other = snapshot(&root.join("staging").join(run(2).as_str()));
    for _ in 0..2 {
        clean(&store).unwrap();
        assert_eq!(store.list("staging").unwrap(), [run(2).as_str()]);
    }
    assert_eq!(snapshot(&outside), theirs);
    assert_eq!(snapshot(&root.join("staging").join(run(2).as_str())), other);
}

#[test]
fn two_processes_that_take_turns_can_build_the_same_releases() {
    let (_scratch, root, store) = empty_store();
    let mut racers = [support::start("race", &root), support::start("race", &root)];
    for (child, _) in &mut racers {
        drop(child.stdin.take());
    }
    for (mut child, mut out) in racers {
        let mut text = String::new();
        out.read_to_string(&mut text).unwrap();
        assert!(child.wait().unwrap().success(), "{text}");
    }
    for i in 0..RACES {
        let package = numbered(i);
        store.verify_release(&package.tree, &package.files).unwrap();
    }
}

#[test]
fn work_in_staging_needs_the_right_lock() {
    let (_scratch, root, store) = empty_store();
    let (_other_scratch, _, other) = empty_store();
    let package = package();
    store_all(&store);
    let staged = root.join("staging").join(run(1).as_str());
    fs::create_dir_all(&staged).unwrap();
    // The right one exists too, so that the others are compared with it.
    drop(store.lock(STORE_LOCK).unwrap());
    for lock in [
        store.lock("another").unwrap(),
        other.lock(STORE_LOCK).unwrap(),
    ] {
        let built = store.build_release(&lock, &run(1), &package.tree, &package.files);
        assert_eq!(code(built), ErrorCode::Internal);
        let removed = store.remove_staging(&lock, &run(1));
        assert_eq!(code(removed), ErrorCode::Internal);
    }
    assert!(staged.exists() && !root.join("releases").exists());
}

/// Another program does not take the lock. An empty folder is the only thing
/// that a careless move would silently replace.
#[test]
fn something_that_appears_in_the_place_of_a_release_is_not_replaced() {
    let (_scratch, root, store) = empty_store();
    let package = package();
    store_all(&store);
    let release = release(&root, &package);
    let staged = root.join("staging").join(run(1).as_str());
    let staged = staged.join(package.tree.hex());
    for _ in 0..100 {
        let (planted, built) = std::thread::scope(|threads| {
            let planted = threads.spawn(|| {
                while !staged.exists() && !release.exists() {}
                fs::create_dir(&release).is_ok()
            });
            let built = build(&store, &package);
            (planted.join().unwrap(), built)
        });
        if planted {
            assert_eq!(code(built), ErrorCode::AlreadyExists);
            assert_eq!(fs::read_dir(&release).unwrap().count(), 0);
            return;
        }
        // Too late to be of interest.
        built.unwrap();
        chmod(&release, 0o700);
        chmod(&release.join("Scripts"), 0o700);
        chmod(&release.join("Scripts/lib"), 0o700);
        fs::remove_dir_all(&release).unwrap();
    }
    panic!("the folder never appeared at the right moment");
}

/// It may be fine and only out of reach for now.
#[test]
fn what_cannot_be_read_is_neither_good_nor_replaced() {
    let (_scratch, root, store) = empty_store();
    let package = package();
    store_all(&store);
    build(&store, &package).unwrap();
    let release = release(&root, &package);
    for folder in [release.join("Scripts/lib"), release] {
        chmod(&folder, 0);
        let verified = store.verify_release(&package.tree, &package.files);
        assert_eq!(code(verified), ErrorCode::Internal);
        assert_eq!(code(build(&store, &package)), ErrorCode::Internal);
        assert_eq!(fs::metadata(&folder).unwrap().mode() & 0o7777, 0);
        chmod(&folder, 0o555);
    }

    let digest = Digest::of(LARGE_TEXT);
    let path = object(&root, &digest);
    let store_again = || store.store_object(&digest, LARGE as u64, LARGE_TEXT);
    chmod(&path, 0);
    let read = store.read_object(&digest, &mut io::sink());
    assert_eq!(code(read), ErrorCode::Internal);
    let missing = store.missing_objects(std::slice::from_ref(&digest));
    assert_eq!(code(missing), ErrorCode::Internal);
    assert_eq!(code(store_again()), ErrorCode::Internal);
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0);

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert_eq!(code(store_again()), ErrorCode::Internal);
    assert!(path.is_dir());
}

#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    #[test]
    fn an_interrupted_store_leaves_no_object_or_a_good_one() {
        let digest = Digest::of(LARGE_TEXT);
        let store_again = |store: &Store| {
            store
                .store_object(&digest, LARGE as u64, LARGE_TEXT)
                .unwrap();
            store.read_object(&digest, &mut io::sink()).unwrap();
        };
        support::interrupt_at_every_point(
            "object",
            5,
            5,
            0,
            |_| {},
            |_, store, _| {
                match store.read_object(&digest, &mut io::sink()) {
                    Ok(_) => {}
                    Err(e) => assert_eq!(e.code, ErrorCode::MissingObject, "{e}"),
                }
                store_again(store);
            },
        );
        // The same while a damaged object is being replaced.
        let (folder, name) = digest.hex().split_at(2);
        let path = format!("objects/{folder}/{name}");
        support::interrupt_at_every_point(
            "object",
            3,
            3,
            0,
            |store| store.create(&path, b"damaged").unwrap(),
            |_, store, _| {
                match store.read_object(&digest, &mut io::sink()) {
                    Ok(_) => {}
                    Err(e) => assert_eq!(e.code, ErrorCode::DamagedObject, "{e}"),
                }
                store_again(store);
            },
        );
        // One that is already there may not be durable yet.
        support::interrupt_at_every_point("object", 0, 1, 0, store_again, |_, store, _| {
            store.read_object(&digest, &mut io::sink()).unwrap();
        });
    }

    #[test]
    fn an_interrupted_build_is_finished_by_the_next_attempt() {
        support::interrupt_at_every_point("build", 12, 16, 0, store_all, |root, store, _| {
            let package = package();
            // What is there under the final name is complete. Only its folder can
            // still be writable, and that is never mistaken for a finished release.
            if release(root, &package).exists() {
                let found = store
                    .compare_release(&package.tree, &package.files)
                    .unwrap();
                assert!(found.iter().all(|d| d.path == "."), "{found:?}");
            }
            build(store, &package).unwrap();
            clean(store).unwrap();
            assert!(store.list("staging").unwrap().is_empty());
            store.verify_release(&package.tree, &package.files).unwrap();
        });
    }

    #[test]
    fn an_interrupted_cleanup_can_be_repeated() {
        let (scratch, root, store) = empty_store();
        // Removing needs no flush, so only the kills are of interest here.
        let staged = root.join("staging").join(run(1).as_str());
        for n in 1.. {
            fs::create_dir_all(staged.join("a/b")).unwrap();
            fs::write(staged.join("a/b/file"), "").unwrap();
            chmod(&staged.join("a/b"), 0o555);
            let out = support::process("clean", &root)
                .env("FLEET_CRASH_AT", n.to_string())
                .output()
                .unwrap();
            clean(&store).unwrap();
            assert!(!staged.exists());
            if out.status.success() {
                assert!(n > 6);
                break;
            }
        }
        drop(scratch);
    }
}

/// Links to instructions lead to a file, so the folder of the release says too little.
#[test]
fn a_link_to_instructions_has_to_lead_to_the_file_in_this_state_folder() {
    let (_scratch, root, store) = empty_store();
    let text = b"Be kind.\n";
    let package = pin(&[("AGENTS.md", text, false)]);
    let size = text.len() as u64;
    store
        .store_object(&Digest::of(text), size, &text[..])
        .unwrap();
    build(&store, &package).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let file = release(&root, &package).join("AGENTS.md");
    symlink(&file, outside.path().join("AGENTS.md")).unwrap();
    // The same text, but not the file of Fleet.
    fs::write(outside.path().join("COPY.md"), text).unwrap();
    let folder = fs::File::open(outside.path()).unwrap().into();
    let is_reached = |name: &str| {
        let name = name.parse().unwrap();
        store.is_reached(&package.tree, &folder, &name).unwrap()
    };
    assert!(is_reached("AGENTS.md"));
    for other in ["COPY.md", "CLAUDE.md"] {
        assert!(!is_reached(other), "{other}");
    }

    // Moved away, and then a copy in its place. The store still has the old one open.
    let moved = outside.path().join("moved");
    fs::rename(&root, &moved).unwrap();
    assert!(!is_reached("AGENTS.md"));
    let mut copy = Command::new("cp");
    let copy = copy.arg("-Rp").args([&moved, &root]).status();
    assert!(copy.unwrap().success());
    assert_eq!(fs::read(&file).unwrap(), text);
    assert!(!is_reached("AGENTS.md"));
}
