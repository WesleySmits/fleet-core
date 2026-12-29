//! All projects of a computer: joining what was found now with what was known, and
//! making it fit in one document.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{Attention, ChangesSinceScan, Checkout, Project, ProjectId, Tasks};
use crate::contract::Room;
use crate::error::{Error, ErrorCode};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listing {
    /// Where Fleet looked.
    pub roots: Vec<Root>,
    /// By name.
    pub projects: Vec<Project>,
    /// How many there are next to these.
    pub projects_left_out: u32,
    /// What Fleet did after this scan. `None` in what is stored, and if an older Fleet
    /// answered, which does not look at that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_since_scan: Option<ChangesSinceScan>,
}

/// A folder with projects in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Root {
    /// As it was asked for.
    pub path: String,
    /// Where it leads to, or led to when it could be read last. `None` if it never
    /// could.
    pub real_path: Option<String>,
    /// Whether that is on another disk than the home folder. An empty folder that
    /// is not, but was before, is the place of a disk that is not there.
    pub is_other_disk: Option<bool>,
}

/// What one look gave, before it is joined with what was known.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// A root that could not be read has no `real_path`.
    pub roots: Vec<Root>,
    pub projects: Vec<Project>,
    /// Folders of which the contents are not known, with everything below them.
    pub unread: Vec<String>,
    /// Projects that can have more checkouts than Git told.
    pub half_listed: BTreeSet<ProjectId>,
}

impl Found {
    /// Joins this with what was known. A project that was not found only
    /// disappears if every place where it could be was read. If Git could not list
    /// the checkouts of one that was found (`is_seen` is false), the ones from
    /// before stay. Of one that was found, a checkout also only disappears if Git told
    /// all of them and its place was read.
    pub fn join(mut self, known: Listing) -> Listing {
        let places: BTreeMap<_, _> = known.roots.iter().map(|root| (&root.path, root)).collect();
        // Whether there is a place that nobody knows, so that anything can be in it.
        let mut is_blind = false;
        for root in &mut self.roots {
            if root.real_path.is_some() {
                continue;
            }
            if let Some(before) = places.get(&root.path) {
                root.clone_from(before);
            }
            match &root.real_path {
                Some(real) => self.unread.push(real.clone()),
                None => is_blind = true,
            }
        }
        let is_complete = !is_blind && self.unread.is_empty();
        let mut all: BTreeMap<_, _> = self.projects.drain(..).map(|p| (p.id.clone(), p)).collect();
        for mut before in known.projects {
            match all.get_mut(&before.id) {
                Some(now) if now.is_seen => {
                    let known = before.checkouts.into_iter();
                    let mut known: BTreeMap<_, _> = known.map(|c| (c.id.clone(), c)).collect();
                    for checkout in &mut now.checkouts {
                        if let Some(before) = known.remove(&checkout.id) {
                            remember(checkout, before);
                        }
                    }
                    let is_half = self.half_listed.contains(&before.id);
                    let others = known.into_values();
                    let others = others.filter(|c| is_half || self.is_unread(&c.path));
                    now.checkouts.extend(others.map(unseen));
                }
                Some(now) => {
                    before.is_seen = false;
                    before.problems = std::mem::take(&mut now.problems);
                    *now = before;
                }
                None if is_complete || (!is_blind && self.is_gone(&before)) => {}
                None => {
                    before.is_seen = false;
                    before.problems.clear();
                    all.insert(before.id.clone(), before);
                }
            }
        }
        let mut projects: Vec<_> = all.into_values().collect();
        projects.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        for project in &mut projects {
            sort(&mut project.checkouts);
        }
        Listing {
            roots: self.roots,
            projects,
            // Nobody can tell which ones are gone of those that were left out.
            projects_left_out: match is_complete {
                true => 0,
                false => known.projects_left_out,
            },
            changes_since_scan: None,
        }
    }

    /// Whether everything around a project that was not found was read. Also true
    /// if it is in none of the roots any more: then nobody asks for it.
    fn is_gone(&self, project: &Project) -> bool {
        let paths = project.checkouts.iter().map(|c| c.path.as_str());
        let paths = paths.chain([project.git_dir.as_str()]);
        let real_paths = self.roots.iter().filter_map(|r| r.real_path.as_deref());
        let real_paths: Vec<_> = real_paths.collect();
        let mut asked = paths.filter(|path| real_paths.iter().any(|root| is_in(path, root)));
        // The one in a root can be among those that were left out.
        project.checkouts_left_out == 0 && asked.all(|path| !self.is_unread(path))
    }

    fn is_unread(&self, path: &str) -> bool {
        self.unread.iter().any(|folder| is_in(path, folder))
    }
}

fn is_in(path: &str, folder: &str) -> bool {
    Path::new(path).starts_with(folder)
}

/// One that was known, and that nobody can say anything about now.
fn unseen(mut before: Checkout) -> Checkout {
    before.is_seen = false;
    before.is_missing = false;
    before.attention = with_unreadable(before.attention);
    let message = "it was not seen this time, but it can still be there: Git did not tell all \
                   checkouts, or its folder could not be read";
    before.problems = vec![Error::new(ErrorCode::Unreadable, message)];
    before
}

/// What was known, with that it is not known now.
fn with_unreadable(mut reasons: Vec<Attention>) -> Vec<Attention> {
    reasons.retain(|reason| *reason != Attention::FolderMissing);
    reasons.push(Attention::Unreadable);
    reasons.sort();
    reasons.dedup();
    reasons
}

/// Keeps what was known of a checkout if the disk that it was on is not there.
fn remember(now: &mut Checkout, before: Checkout) {
    // The folder where that disk used to be can still be there, on this one.
    let was_elsewhere = before.is_other_disk == Some(true) && now.is_other_disk == Some(false);
    if now.is_missing && was_elsewhere {
        let message = "the disk that it was on is not there";
        now.problems
            .push(Error::new(ErrorCode::MissingFile, message));
        now.is_missing = false;
        now.is_seen = false;
    }
    if now.is_seen {
        return;
    }
    now.is_other_disk = before.is_other_disk;
    now.state = before.state;
    now.attention = with_unreadable(before.attention);
}

/// The main one first, and the others by their path.
fn sort(checkouts: &mut [Checkout]) {
    checkouts.sort_by(|a, b| (!a.is_main, &a.path).cmp(&(!b.is_main, &b.path)));
}

impl Listing {
    /// Leaves out what does not fit, and counts it. The main checkouts stay longest,
    /// then the ones that need attention, and then the ones with the newest commit.
    /// The tasks of a checkout go with it. The names of files with a conflict only get
    /// what is left after all that.
    pub fn fit(&mut self, tasks: &mut Tasks, room: &mut Room) -> Result<(), Error> {
        let mut checkouts = Vec::new();
        for (index, project) in self.projects.iter_mut().enumerate() {
            checkouts.extend(
                project
                    .checkouts
                    .drain(..)
                    .map(|checkout| (index, checkout)),
            );
        }
        let more = room.fit(&mut self.projects)?;
        self.projects_left_out = self.projects_left_out.saturating_add(more);
        checkouts.retain(|(index, _)| *index < self.projects.len());
        checkouts.sort_by_key(|(_, checkout)| {
            let first = checkout.attention.first().copied();
            let weight = first.map_or((true, Attention::Unreadable), |first| (false, first));
            (!checkout.is_main, weight, Reverse(checkout.last_commit_ms))
        });
        let mut all = vec![0; self.projects.len()];
        checkouts.iter().for_each(|(index, _)| all[*index] += 1);
        let before = std::mem::take(&mut tasks.checkouts);
        let known = before.iter().map(|tasks| (&tasks.checkout, tasks));
        let mut known: BTreeMap<_, _> = known.collect();
        let checkouts = checkouts.into_iter();
        let mut checkouts: Vec<_> = checkouts
            .map(|(index, checkout)| {
                let tasks = known.remove(&checkout.id).cloned();
                (index, checkout, tasks)
            })
            .collect();
        let names = checkouts.iter_mut().map(|(_, checkout, _)| {
            let files = checkout.conflicted_files();
            files.map(std::mem::take).unwrap_or_default()
        });
        let names: Vec<_> = names.collect();
        room.fit(&mut checkouts)?;
        for ((_, checkout, _), mut names) in checkouts.iter_mut().zip(names) {
            if let Some(files) = checkout.conflicted_files() {
                room.fit(&mut names)?;
                *files = names;
            }
        }
        for (index, checkout, own) in checkouts {
            tasks.checkouts.extend(own);
            all[index] -= 1;
            self.projects[index].checkouts.push(checkout);
        }
        tasks.checkouts.sort_by(|a, b| a.checkout.cmp(&b.checkout));
        let kept: BTreeSet<_> = tasks.checkouts.iter().map(|t| &t.checkout).collect();
        for gone in before.iter().filter(|t| !kept.contains(&t.checkout)) {
            tasks.elsewhere.add(gone.tasks, gone.running, gone.waiting);
        }
        for (project, gone) in self.projects.iter_mut().zip(all) {
            project.checkouts_left_out = project.checkouts_left_out.saturating_add(gone);
            sort(&mut project.checkouts);
        }
        Ok(())
    }

    /// How many projects and checkouts are not in here.
    pub fn left_out(&self) -> (u32, u32) {
        let checkouts = self.projects.iter().map(|p| p.checkouts_left_out);
        (self.projects_left_out, checkouts.sum())
    }
}

#[cfg(test)]
mod tests {
    use super::super::project::tests::checkout;
    use super::super::{CheckoutTasks, Elsewhere};
    use super::*;

    const ROOT: &str = "/disk/projects";

    fn root(real: Option<&str>) -> Root {
        Root {
            path: "/home/example/Projects".into(),
            real_path: real.map(str::to_owned),
            is_other_disk: real.map(|_| true),
        }
    }

    fn project(folder: &str) -> Project {
        let git_dir = format!("{folder}/.git");
        let mut main = checkout(folder);
        main.is_main = true;
        Project {
            id: ProjectId::of(&git_dir),
            name: folder.rsplit('/').next().unwrap().into(),
            git_dir,
            remote: None,
            checkouts: vec![main],
            checkouts_left_out: 0,
            is_seen: true,
            last_seen_ms: 5,
            problems: Vec::new(),
        }
    }

    fn known(folders: &[&str]) -> Listing {
        Listing {
            roots: vec![root(Some(ROOT))],
            projects: folders.iter().map(|folder| project(folder)).collect(),
            projects_left_out: 0,
            changes_since_scan: None,
        }
    }

    fn found(folders: &[&str], unread: &[&str]) -> Found {
        Found {
            roots: vec![root(Some(ROOT))],
            projects: folders.iter().map(|folder| project(folder)).collect(),
            unread: unread.iter().map(|path| path.to_string()).collect(),
            half_listed: BTreeSet::new(),
        }
    }

    fn names(listing: &Listing) -> Vec<(&str, bool)> {
        let projects = listing.projects.iter();
        projects.map(|p| (p.name.as_str(), p.is_seen)).collect()
    }

    #[test]
    fn a_project_only_disappears_if_its_place_was_read() {
        let before = known(&["/disk/projects/a/one", "/disk/projects/b/two"]);
        let after = found(&["/disk/projects/three"], &[]).join(before.clone());
        assert_eq!(names(&after), [("three", true)]);

        let half = found(&[], &["/disk/projects/a"]).join(before.clone());
        assert_eq!(names(&half), [("one", false)]);
        assert_eq!(half.projects[0].last_seen_ms, 5);
        // The name of a folder that only begins the same is another one.
        let other = found(&[], &["/disk/projects/a/on"]).join(before.clone());
        assert_eq!(names(&other), []);

        // It stays for as long as it is not known, and comes back.
        let still = found(&[], &[ROOT]).join(half);
        assert_eq!(names(&still), [("one", false)]);
        let back = found(&["/disk/projects/a/one"], &[]).join(still);
        assert_eq!(names(&back), [("one", true)]);
    }

    #[test]
    fn a_root_that_is_away_keeps_everything_in_it() {
        let before = known(&["/disk/projects/one"]);
        let mut away = found(&[], &[]);
        away.roots = vec![root(None)];
        let after = away.clone().join(before.clone());
        assert_eq!(names(&after), [("one", false)]);
        assert_eq!(after.roots, before.roots);

        // It was never there, so nobody knows what should be in it.
        away.roots[0].path = "/home/example/new".into();
        assert_eq!(names(&away.join(before)), [("one", false)]);
    }

    #[test]
    fn a_folder_that_nobody_asks_for_any_more_is_forgotten() {
        let before = known(&["/disk/projects/one"]);
        let mut other = found(&[], &["/other/x"]);
        other.roots[0].real_path = Some("/other".into());
        assert_eq!(names(&other.join(before)), []);
    }

    #[test]
    fn checkouts_from_before_stay_if_git_cannot_list_them() {
        let mut before = known(&["/disk/projects/one"]);
        before.projects[0].checkouts.push(checkout("/tmp/linked"));
        let mut slow = found(&["/disk/projects/one"], &[]);
        slow.projects[0].is_seen = false;
        slow.projects[0].problems = vec![Error::new(ErrorCode::TimedOut, "slow")];
        let after = slow.join(before);
        assert_eq!(names(&after), [("one", false)]);
        assert_eq!(after.projects[0].checkouts.len(), 2);
        assert_eq!(after.projects[0].problems.len(), 1);
    }

    #[test]
    fn a_checkout_on_a_disk_that_is_away_keeps_its_state() {
        let linked = |change: fn(&mut Checkout)| {
            let mut all = known(&["/disk/projects/one"]);
            let mut linked = checkout("/other/linked");
            linked.is_other_disk = Some(true);
            linked.attention = vec![Attention::Uncommitted];
            change(&mut linked);
            all.projects[0].checkouts.push(linked);
            all
        };
        let gone = |checkout: &mut Checkout| {
            (checkout.state, checkout.attention) = (None, vec![Attention::FolderMissing]);
            (checkout.is_missing, checkout.is_other_disk) = (true, Some(false));
        };
        let join = |now: fn(&mut Checkout), before| {
            let projects = linked(now).projects;
            let found = Found {
                projects,
                ..found(&[], &[])
            };
            let mut after = found.join(before);
            after.projects[0].checkouts.pop().unwrap()
        };
        // Only the empty folder of the disk is left, on this disk.
        let after = join(gone, linked(|_| {}));
        assert!(!after.is_missing && !after.is_seen && after.state.is_some());
        let expected = [Attention::Uncommitted, Attention::Unreadable];
        assert_eq!(after.attention, expected);
        assert_eq!(after.problems.len(), 1);
        // The next time it is still not there.
        let mut listing = linked(|_| {});
        listing.projects[0].checkouts[1] = after;
        let after = join(gone, listing);
        assert!(!after.is_missing && after.state.is_some());
        assert_eq!(after.attention, expected);

        // On this disk it is just gone.
        let after = join(gone, linked(|c| c.is_other_disk = Some(false)));
        assert!(after.is_missing && after.is_seen && after.state.is_none());
    }

    #[test]
    fn what_does_not_fit_is_counted_and_the_useful_ones_stay() {
        let mut listing = known(&["/disk/projects/one", "/disk/projects/two"]);
        for number in 0..50 {
            let mut more = checkout(&format!("/tmp/{number:02}"));
            more.last_commit_ms = Some(number);
            if number == 7 {
                more.attention = vec![Attention::Uncommitted];
            }
            listing.projects[1].checkouts.push(more);
        }
        let whole = listing.clone();
        let working = |path: &str, tasks| CheckoutTasks {
            checkout: checkout(path).id,
            tasks,
            running: 1,
            waiting: 0,
            last_active_ms: 5,
        };
        let elsewhere = |tasks, running| Elsewhere {
            tasks,
            running,
            waiting: 0,
        };
        let mut tasks = Tasks {
            checkouts: vec![working("/tmp/01", 3), working("/tmp/07", 4)],
            elsewhere: elsewhere(2, 0),
        };
        tasks.checkouts.sort_by(|a, b| a.checkout.cmp(&b.checkout));
        let all = tasks.clone();
        listing.fit(&mut tasks, &mut Room::default()).unwrap();
        assert_eq!((&listing, &tasks), (&whole, &all));

        // With little room left.
        let filled = |bytes: usize| {
            let mut room = Room::default();
            let mut other = vec!["x".repeat(768 * 1024 - bytes)];
            assert_eq!(room.fit(&mut other), Ok(0));
            room
        };
        listing.fit(&mut tasks, &mut filled(5000)).unwrap();
        assert_eq!(tasks.checkouts, [working("/tmp/07", 4)]);
        assert_eq!(tasks.elsewhere, elsewhere(5, 1));
        let two = &listing.projects[1];
        assert_eq!(two.checkouts.len() as u32 + two.checkouts_left_out, 51);
        assert_eq!(listing.left_out(), (0, two.checkouts_left_out));
        assert!(two.checkouts_left_out > 30);
        assert_eq!(listing.projects[0].checkouts.len(), 1);
        let paths: Vec<_> = two.checkouts.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths[..2], ["/disk/projects/two", "/tmp/07"]);
        assert_eq!(paths.last(), Some(&"/tmp/49"));

        listing.fit(&mut tasks, &mut filled(100)).unwrap();
        assert_eq!(listing.left_out(), (2, 0));
        assert_eq!(
            (tasks.checkouts.len(), tasks.elsewhere),
            (0, elsewhere(9, 2))
        );
    }

    #[test]
    fn names_of_files_with_a_conflict_take_the_place_of_nothing_else() {
        let mut listing = known(&["/disk/projects/one"]);
        for number in 0..60 {
            let mut more = checkout(&format!("/tmp/{number:02}"));
            let state = more.state.as_mut().unwrap();
            state.conflicted = 30;
            // Control characters take six times as much in the document.
            let name = |file: u32| format!("{file:02}{}", "\u{1}".repeat(400));
            state.conflicted_files = Some((0..20).map(name).collect());
            more.attention = vec![Attention::Conflicted];
            listing.projects[0].checkouts.push(more);
        }
        let whole = listing.clone();
        listing
            .fit(&mut Tasks::default(), &mut Room::default())
            .unwrap();
        assert_eq!(listing.left_out(), (0, 0));
        let checkouts = |listing: &Listing| listing.projects[0].checkouts.clone();
        let mut lengths = BTreeSet::new();
        for (now, before) in checkouts(&listing).iter().zip(checkouts(&whole)) {
            let (Some(now), Some(before)) = (&now.state, before.state) else {
                panic!("a state is gone");
            };
            assert_eq!(now.conflicted, before.conflicted);
            let Some(all) = before.conflicted_files else {
                assert_eq!(now.conflicted_files, None);
                continue;
            };
            // Without room there are no names, which is not the same as not known.
            let kept = now.conflicted_files.as_ref().unwrap();
            assert!(all.starts_with(kept));
            lengths.insert(kept.len());
        }
        assert!(lengths.contains(&20) && lengths.contains(&0), "{lengths:?}");
    }
}
