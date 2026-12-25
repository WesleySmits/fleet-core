//! Changing one link, with a user who does something in between.

#[allow(dead_code)]
mod support;

use std::fs::{self, File};
use std::os::fd::OwnedFd;
use std::os::unix::fs::symlink;
use std::path::Path;

use fleet::error::ErrorCode;
use fleet::link::{change, holds, probe};

fn folder() -> (tempfile::TempDir, OwnedFd) {
    let folder = tempfile::tempdir().unwrap();
    let opened = File::open(folder.path()).unwrap().into();
    (folder, opened)
}

fn names(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn a_link_is_made_exchanged_and_removed_in_both_directions() {
    let (folder, dir) = folder();
    let steps = [None, Some("old"), Some("new"), Some("old"), None];
    for pair in steps.windows(2) {
        change(&dir, "note", "spare", pair[0], pair[1]).unwrap();
        assert_eq!(holds(&dir, "note", pair[1]), Ok(true), "{pair:?}");
        let expected: &[&str] = if pair[1].is_some() { &["note"] } else { &[] };
        assert_eq!(names(folder.path()), expected);
    }
}

/// Everything that can have a name, with its contents.
fn put(path: &Path, kind: &str) {
    match kind {
        "a file" => fs::write(path, "mine").unwrap(),
        "a folder" => {
            fs::create_dir(path).unwrap();
            fs::write(path.join("file"), "mine").unwrap();
        }
        "a link" => symlink("mine", path).unwrap(),
        "nothing" => {}
        _ => panic!("{kind}"),
    }
}

fn is_there(path: &Path, kind: &str) -> bool {
    match kind {
        "a file" => fs::read(path).is_ok_and(|b| b == b"mine"),
        "a folder" => fs::read(path.join("file")).is_ok_and(|b| b == b"mine"),
        "a link" => fs::read_link(path).is_ok_and(|l| l == Path::new("mine")),
        _ => path.symlink_metadata().is_err(),
    }
}

#[test]
fn whatever_is_there_instead_of_the_link_stays() {
    for kind in ["a file", "a folder", "a link", "nothing"] {
        for (from, to) in [
            (None, Some("new")),
            (Some("old"), Some("new")),
            (Some("old"), None),
        ] {
            if kind == "nothing" && from.is_none() {
                continue;
            }
            let (folder, dir) = folder();
            let path = folder.path().join("note");
            put(&path, kind);
            let failed = change(&dir, "note", "spare", from, to).unwrap_err();
            assert_eq!(failed.reason.code, ErrorCode::NotManaged, "{kind}");
            assert!(!failed.is_stuck, "{kind} {from:?} {to:?}");
            assert!(is_there(&path, kind), "{kind} {from:?} {to:?}");
            let count = usize::from(kind != "nothing");
            assert_eq!(names(folder.path()).len(), count);
        }
    }
}

#[test]
fn whatever_has_the_temporary_name_stays() {
    for kind in ["a file", "a folder", "a link"] {
        for to in [Some("new"), None] {
            let (folder, dir) = folder();
            symlink("old", folder.path().join("note")).unwrap();
            put(&folder.path().join("spare"), kind);
            let failed = change(&dir, "note", "spare", Some("old"), to).unwrap_err();
            assert_eq!(failed.reason.code, ErrorCode::NotManaged);
            assert!(failed.reason.to_string().starts_with("spare "));
            assert!(!failed.is_stuck);
            assert!(is_there(&folder.path().join("spare"), kind));
            assert_eq!(holds(&dir, "note", Some("old")), Ok(true));
        }
    }
}

#[test]
fn trying_the_file_system_leaves_nothing_and_takes_nothing() {
    let (folder, dir) = folder();
    probe(&dir, ["a", "b"]).unwrap();
    assert_eq!(names(folder.path()), [""; 0]);
    for taken in ["a", "b"] {
        let path = folder.path().join(taken);
        put(&path, "a file");
        assert!(probe(&dir, ["a", "b"]).is_err());
        assert!(is_there(&path, "a file"));
        assert_eq!(names(folder.path()), [taken]);
        fs::remove_file(path).unwrap();
    }
}

/// The program in which another test does something at each step.
#[test]
fn other_process() {
    let Ok(job) = std::env::var("TEST_JOB") else {
        return;
    };
    let dir = File::open(std::env::var_os("TEST_ROOT").unwrap()).unwrap();
    let to = (job == "exchange").then_some("new");
    match change(&dir.into(), "note", "spare", Some("old"), to) {
        Ok(()) => println!("\nresult: changed"),
        Err(e) if e.is_stuck => println!("\nresult: stuck"),
        Err(_) => println!("\nresult: refused"),
    }
}

/// Runs the job and pauses at every step. At some of them, somebody does this.
/// Gives the result, and for each act whether it was done and to what.
#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    fn disturbed(folder: &Path, job: &str, acts: &[Act]) -> (String, Vec<bool>, usize) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::process::Stdio;

        symlink("old", folder.join("note")).unwrap();
        let mut child = support::process(job, folder)
            .env("FLEET_PAUSE_AT", "1-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut done = vec![false; acts.len()];
        let mut steps = 0;
        for line in BufReader::new(child.stderr.take().unwrap()).lines() {
            assert!(line.unwrap().starts_with("paused at: "));
            steps += 1;
            for (index, act) in acts.iter().enumerate().filter(|(_, a)| a.step == steps) {
                let path = folder.join(act.name);
                // Nobody has to lose what is his own. A link of Fleet can go.
                let is_ours =
                    ["old", "new"].map(|l| fs::read_link(&path).is_ok_and(|f| f == Path::new(l)));
                if is_ours.contains(&true) {
                    fs::remove_file(&path).unwrap();
                }
                if path.symlink_metadata().is_err() {
                    put(&path, act.kind);
                    done[index] = true;
                }
            }
            stdin.write_all(b"\n").unwrap();
        }
        let mut out = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut out)
            .unwrap();
        child.wait().unwrap();
        let result = out.lines().find_map(|l| l.strip_prefix("result: "));
        (
            result.unwrap_or_else(|| panic!("{out}")).to_owned(),
            done,
            steps,
        )
    }

    #[derive(Clone, Copy, Debug)]
    struct Act {
        step: usize,
        name: &'static str,
        kind: &'static str,
    }

    /// At every step somebody puts something at one of the two names, and at every
    /// later step something of another kind at one of them.
    #[test]
    fn at_no_moment_does_a_user_lose_anything() {
        // Measure the real step count for each job first (including disturbed runs) so
        // the two-act matrix does not spawn hundreds of unreachable step numbers.
        let mut cases = Vec::new();
        for job in ["exchange", "remove"] {
            let mut max_steps = disturbed(folder().0.path(), job, &[]).2;
            let mut singles = Vec::new();
            for first in 1..=12 {
                if first > max_steps {
                    break;
                }
                for name in ["note", "spare"] {
                    for kind in ["a file", "nothing"] {
                        let act = Act {
                            step: first,
                            name,
                            kind,
                        };
                        let (_, _, steps) = disturbed(folder().0.path(), job, &[act]);
                        max_steps = max_steps.max(steps);
                        singles.push(vec![act]);
                    }
                }
            }
            // Add a small margin so a second act that triggers an extra step is still
            // reached; the assertion below guards against ever exceeding this bound.
            let limit = (max_steps + 2).min(12);
            for acts in singles {
                cases.push((job, limit, acts));
            }
            for first in 1..=limit {
                for name in ["note", "spare"] {
                    for kind in ["a file", "nothing"] {
                        let act = Act {
                            step: first,
                            name,
                            kind,
                        };
                        for step in first..=limit {
                            for name in ["note", "spare"] {
                                for kind in ["a folder", "a link", "nothing"] {
                                    cases.push((job, limit, vec![act, Act { step, name, kind }]));
                                }
                            }
                        }
                    }
                }
            }
        }
        let results = std::sync::Mutex::new(std::collections::BTreeMap::new());
        std::thread::scope(|threads| {
            for part in 0..6 {
                let (cases, results) = (&cases, &results);
                threads.spawn(move || {
                    for (job, limit, acts) in cases.iter().skip(part).step_by(6) {
                        let (folder, dir) = folder();
                        let (result, done, steps) = disturbed(folder.path(), job, acts);
                        let case = format!("{job}, {acts:?} {done:?}: {result}");
                        let last = acts.last().unwrap().step;
                        assert!(
                            steps < 12 && steps <= *limit,
                            "{case}: {steps} steps (limit {limit})"
                        );
                        if last > steps {
                            continue;
                        }
                        *results.lock().unwrap().entry(result.clone()).or_insert(0) += 1;

                        let all = ["note", "spare"].map(|name| folder.path().join(name));
                        let mut is_users = [false; 2];
                        for (act, _) in acts.iter().zip(&done).filter(|(_, done)| **done) {
                            if act.kind == "nothing" {
                                continue;
                            }
                            let there = all.each_ref().map(|path| is_there(path, act.kind));
                            assert_eq!(there.iter().filter(|t| **t).count(), 1, "{case}");
                            is_users = [is_users[0] || there[0], is_users[1] || there[1]];
                        }
                        let to = (*job == "exchange").then_some("new");
                        let is_free = holds(&dir, "spare", None) == Ok(true);
                        match &result[..] {
                            // Or it was all done when somebody came.
                            "changed" => {
                                let is_new = holds(&dir, "note", to) == Ok(true);
                                let was_removed = acts.iter().any(|a| a.kind == "nothing");
                                assert!(is_new || is_users[0] || was_removed, "{case}");
                            }
                            "refused" => {
                                let is_new = holds(&dir, "note", Some("new")) == Ok(true);
                                assert!(!is_new, "{case}");
                                assert!(is_free || is_users[1], "{case}");
                            }
                            // Fleet left something of its own, or something of the
                            // user under the other name. Whoever calls this tells it.
                            _ => {}
                        }
                    }
                });
            }
        });
        let results = results.into_inner().unwrap();
        println!("{results:?}");
        for result in ["changed", "refused", "stuck"] {
            assert!(results.contains_key(result), "{results:?}");
        }
    }
}
