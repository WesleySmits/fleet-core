//! The preferences for projects, as they are stored on the computer where somebody
//! types. The decisions are in [`Preferences`].

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::Projects;
use crate::contract::{self, Message, Version};
use crate::error::{Error, ErrorCode};
use crate::model::{
    ByProject, Checkout, CheckoutId, Listing, Millis, Part, PreferenceChange, Preferences, Project,
    ProjectId, ProjectState, Source, SourceState, TargetId, Tasks,
};
use crate::status::{is_damage, load};
use crate::store::Store;

const FILE: &str = "projects/preferences.json";
const LOCK: &str = "project-preferences";

/// What `fleet projects` prints: what that computer knows, with what a person here
/// wants of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shown {
    pub now_ms: Millis,
    pub projects: Option<Source<Listing>>,
    pub tasks: Option<Source<Tasks>>,
    /// Those that differ from the default. `None` if they cannot be used, and then the
    /// error says why.
    pub preferences: Option<ByProject>,
    pub preferences_error: Option<Error>,
    /// For each project in the list, whether a person should look at it. `None` for one of
    /// which nobody knows, and for all together if there is no list or no room.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_attention: Option<BTreeMap<ProjectId, Option<bool>>>,
}

impl Message for Shown {
    const SCHEMA: &'static str = Projects::SCHEMA;
    /// 1.1 added the preferences, and 1.3 `needs_attention`, which counts them. They are
    /// never sent and are stored elsewhere, so [`Projects`] has neither. The rest is the
    /// same.
    const VERSION: Version = Projects::VERSION;
}

impl Shown {
    pub fn new(seen: Projects, preferences: Result<ByProject, Error>) -> Self {
        let (preferences, preferences_error) = match preferences {
            Ok(preferences) => (Some(preferences), None),
            Err(e) => (None, Some(e)),
        };
        let mut shown = Self {
            now_ms: seen.now_ms,
            projects: seen.projects,
            tasks: seen.tasks,
            preferences,
            preferences_error,
            needs_attention: None,
        };
        let listing = shown.projects.as_ref().and_then(Source::data);
        shown.needs_attention = listing.map(|listing| {
            let waiting = shown.waiting();
            let all = listing.projects.iter();
            all.map(|one| (one.id.clone(), shown.needs_attention(one, &waiting)))
                .collect()
        });
        // The list left room for what is around it, but not for the longest folders and all
        // the preferences too. The list itself matters more than this.
        if contract::encode(&shown).is_err() {
            shown.needs_attention = None;
        }
        shown
    }

    /// How many tasks wait for a person, for each checkout that has any task.
    fn waiting(&self) -> BTreeMap<&CheckoutId, u32> {
        let tasks = self.tasks.as_ref().and_then(Source::data);
        let tasks = tasks.into_iter().flat_map(|tasks| &tasks.checkouts);
        tasks.map(|one| (&one.checkout, one.waiting)).collect()
    }

    fn needs_attention(
        &self,
        project: &Project,
        waiting: &BTreeMap<&CheckoutId, u32>,
    ) -> Option<bool> {
        let mut ids = project.checkouts.iter().map(|one| &one.id);
        let is_waiting = ids.any(|id| waiting.get(id).is_some_and(|count| *count > 0));
        // If the preferences cannot be used, none are, as in the list for people.
        let wanted = self
            .preferences
            .as_ref()
            .and_then(|all| all.get(&project.id));
        let state = wanted.map_or(ProjectState::default(), |one| one.state);
        match Part::of(state, is_waiting, project.reason().is_some()) {
            Part::Attention => Some(true),
            Part::Hidden => Some(false),
            // Nothing of a parked project counts but its tasks.
            Part::Rest if !self.knows_checkouts(project) => None,
            Part::Rest | Part::Parked => self.knows_tasks(project).then_some(false),
        }
    }

    /// Whether each of its checkouts is as the look saw it, or gone. One that got its changes back
    /// from a backup was clean then, and is not now.
    fn knows_checkouts(&self, project: &Project) -> bool {
        let listing = self.projects.as_ref().and_then(Source::data);
        let changes = listing.and_then(|listing| listing.changes_since_scan.as_ref());
        let is_other = |one: &Checkout| one.since_scan.is_some() && !one.is_gone();
        changes.is_none_or(|changes| changes.error.is_none())
            && !project.checkouts.iter().any(is_other)
    }

    /// Whether every task of it that waits would be in the list.
    fn knows_tasks(&self, project: &Project) -> bool {
        self.tasks
            .as_ref()
            .is_some_and(|tasks| match tasks.state() {
                // Nobody uses the app there.
                SourceState::Absent => true,
                // One of a checkout that is not in the list is somewhere else.
                SourceState::Complete => {
                    let elsewhere = tasks.data().map_or(0, |tasks| tasks.elsewhere.waiting);
                    project.is_known() || elsewhere == 0
                }
                SourceState::Partial | SourceState::Failed => false,
            })
    }

    /// Whether something as a whole could not be read.
    pub fn has_failed(&self) -> bool {
        self.projects.as_ref().is_some_and(Source::has_failed)
            || self.tasks.as_ref().is_some_and(Source::has_failed)
            || self.preferences_error.is_some()
    }
}

/// The answer to a command that changes preferences.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Changed {
    /// `None` for this computer.
    pub target: Option<TargetId>,
    /// By ID.
    pub changes: Vec<PreferenceChange>,
    /// Whether an undo now puts back exactly these changes.
    pub can_undo: bool,
}

impl Message for Changed {
    const SCHEMA: &'static str = "fleet.projects-changed";
}

/// The preferences for one computer. Only reads.
pub fn stored(root: &Path, computer: Option<&TargetId>) -> Result<ByProject, Error> {
    let all = match Store::open_existing(root)? {
        Some(store) => read(&store)?,
        None => Preferences::default(),
    };
    Ok(all.of(computer).clone())
}

/// Lets `work` change what is stored at that moment, and gives what it did. If it
/// fails, or its result cannot be stored, everything stays as it is. Only after `Internal`
/// and `NotDurable` it can be written.
pub fn change(
    root: &Path,
    work: impl FnOnce(&mut Preferences) -> Result<Vec<PreferenceChange>, Error>,
) -> Result<Vec<PreferenceChange>, Error> {
    let store = Store::open(root)?;
    let _lock = store.lock(LOCK)?;
    let mut wanted = read(&store)?;
    let changes = work(&mut wanted)?;
    // Also if nothing changed: an earlier command can have been stopped before it was
    // sure that the disk has it.
    store.replace(FILE, &contract::encode(&wanted)?)?;
    // The answer says what is there, not what should be.
    let message = match read(&store) {
        Ok(now) if now == wanted => return Ok(changes),
        Ok(_) => "the stored preferences are not the ones that were just written".into(),
        Err(e) => format!("the preferences were written and cannot be read back: {e}"),
    };
    Err(Error::new(ErrorCode::Internal, message))
}

/// Nobody can make these again, so a damaged file is never replaced.
fn read(store: &Store) -> Result<Preferences, Error> {
    let stored = load::<Preferences>(store, FILE).map_err(|e| match is_damage(e.code) {
        true => {
            let message = format!(
                "{e}; Fleet does not replace it. Move {} away to begin without preferences",
                store.at(FILE)
            );
            Error::new(e.code, message)
        }
        false => e,
    });
    Ok(stored?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Room, encode};
    use crate::model::{
        Attention, ChangesSinceScan, CheckoutTasks, Elsewhere, MAX_PREFERENCES, Preference,
        Problems,
        ProjectState::{Active, Hidden, Parked},
        Root, RunId, SinceScan, SinceState,
    };
    use crate::projects::MAX_ROOTS;

    fn project(name: &str) -> Project {
        let mut main = crate::model::invented_checkout(&format!("/home/example/{name}"));
        main.is_main = true;
        Project {
            id: ProjectId::of(name),
            name: name.into(),
            git_dir: format!("/home/example/{name}/.git"),
            remote: None,
            checkouts: vec![main],
            checkouts_left_out: 0,
            is_seen: true,
            last_seen_ms: 1,
            problems: Vec::new(),
        }
    }

    fn known(projects: Vec<Project>, tasks: Option<Source<Tasks>>) -> Projects {
        let listing = Listing {
            roots: Vec::new(),
            projects,
            projects_left_out: 0,
            changes_since_scan: None,
        };
        Projects {
            now_ms: 2,
            projects: Some(Source::new(1, listing, Problems::default())),
            tasks,
        }
    }

    fn error() -> Error {
        Error::new(ErrorCode::Unreadable, "for people")
    }

    /// With this many tasks that wait in the checkout of that project, and somewhere else.
    fn tasks(at: &Project, waiting: u32, elsewhere: u32) -> Tasks {
        let mut other = Elsewhere::default();
        other.add(elsewhere, 0, elsewhere);
        Tasks {
            checkouts: vec![CheckoutTasks {
                checkout: at.checkouts[0].id.clone(),
                tasks: 1,
                running: 0,
                waiting,
                last_active_ms: 1,
            }],
            elsewhere: other,
        }
    }

    fn wants(state: ProjectState) -> Preference {
        Preference {
            state,
            ..Preference::default()
        }
    }

    /// A removal that was stopped halfway does not leave a project that is fine.
    #[test]
    fn nobody_knows_if_a_project_is_fine_after_something_with_an_unknown_end() {
        let judged = |state, error, wanted| {
            let mut one = project("shop");
            one.checkouts[0].since_scan = Some(SinceScan {
                state,
                at_ms: 1,
                run: RunId::from_random([1; 16]),
            });
            let quiet = Source::new(1, tasks(&one, 0, 0), Problems::default());
            let mut seen = known(vec![one.clone()], Some(quiet));
            let listing = seen.projects.as_mut().unwrap().data_mut().unwrap();
            listing.changes_since_scan = Some(ChangesSinceScan {
                is_changed: true,
                error,
            });
            let shown = Shown::new(seen, Ok([(one.id.clone(), wants(wanted))].into()));
            shown.needs_attention.unwrap()[&one.id]
        };
        assert_eq!(judged(SinceState::Gone, None, Active), Some(false));
        assert_eq!(judged(SinceState::Changed, None, Active), None);
        assert_eq!(judged(SinceState::Unknown, None, Active), None);
        assert_eq!(judged(SinceState::Gone, Some(error()), Active), None);
        assert_eq!(judged(SinceState::Unknown, None, Parked), Some(false));
        assert_eq!(judged(SinceState::Unknown, None, Hidden), Some(false));
    }

    #[test]
    fn a_project_needs_attention_or_not_or_nobody_knows() {
        let fine = project("shop");
        let with = |change: fn(&mut Project)| {
            let mut changed = fine.clone();
            change(&mut changed);
            changed
        };
        let unpushed = with(|one| one.checkouts[0].attention.push(Attention::Unpushed));
        let unseen = with(|one| one.is_seen = false);
        let broken = with(|one| one.problems.push(error()));
        let cut = with(|one| one.checkouts_left_out = 1);
        let whole = |tasks| Source::new(1, tasks, Problems::default());
        let quiet = Some(whole(tasks(&fine, 0, 0)));
        let waits = Some(whole(tasks(&fine, 1, 0)));
        let elsewhere = Some(whole(tasks(&fine, 0, 1)));
        let absent = Some(Source::absent(1, error()));
        let failed = Some(Source::without(1, error()));
        let partial = |waiting| Some(whole(tasks(&fine, waiting, 0)).with(error()));
        for (name, project, tasks, state, expected) in [
            ("fine", &fine, &quiet, Active, Some(false)),
            ("no app", &fine, &absent, Active, Some(false)),
            ("a reason", &unpushed, &quiet, Active, Some(true)),
            (
                "a reason, no tasks known",
                &unpushed,
                &failed,
                Active,
                Some(true),
            ),
            ("from before", &unseen, &quiet, Active, Some(true)),
            ("a problem", &broken, &quiet, Active, Some(true)),
            ("not whole", &cut, &quiet, Active, Some(true)),
            ("a task", &fine, &waits, Active, Some(true)),
            ("tasks not known", &fine, &failed, Active, None),
            ("nobody looked", &fine, &None, Active, None),
            ("some tasks known", &fine, &partial(0), Active, None),
            ("one of those waits", &fine, &partial(1), Active, Some(true)),
            ("a task elsewhere", &fine, &elsewhere, Active, Some(false)),
            ("parked", &unpushed, &quiet, Parked, Some(false)),
            ("parked with a task", &fine, &waits, Parked, Some(true)),
            ("parked, tasks not known", &fine, &failed, Parked, None),
            ("parked, not whole", &cut, &quiet, Parked, Some(false)),
            ("its task can be left out", &cut, &elsewhere, Parked, None),
            ("its task can be older", &unseen, &elsewhere, Parked, None),
            ("its task can be unread", &broken, &elsewhere, Parked, None),
            ("not its task", &unpushed, &elsewhere, Parked, Some(false)),
            ("hidden", &unpushed, &waits, Hidden, Some(false)),
            (
                "hidden, tasks not known",
                &fine,
                &failed,
                Hidden,
                Some(false),
            ),
        ] {
            let seen = known(vec![project.clone()], tasks.clone());
            let shown = Shown::new(seen, Ok([(project.id.clone(), wants(state))].into()));
            let expected = BTreeMap::from([(project.id.clone(), expected)]);
            assert_eq!(shown.needs_attention, Some(expected), "{name}");
        }
        // Without the preferences it counts as one that nobody parked or hid.
        let seen = known(vec![unpushed.clone()], quiet);
        let shown = Shown::new(seen, Err(error()));
        assert_eq!(shown.needs_attention.unwrap()[&unpushed.id], Some(true));
        // And without a list there is nothing to say.
        let mut seen = known(Vec::new(), None);
        seen.projects = Some(Source::without(1, error()));
        assert_eq!(Shown::new(seen, Ok(ByProject::new())).needs_attention, None);
    }

    /// Projects without a checkout are the smallest, so of these the most fit.
    #[test]
    fn there_is_room_for_the_most_projects_with_the_most_preferences() {
        let numbered = |number: usize| {
            let mut one = project(&number.to_string());
            one.git_dir = "/".into();
            one.checkouts.clear();
            one
        };
        let mut projects: Vec<_> = (0..20_000).map(numbered).collect();
        assert!(Room::default().fit(&mut projects).unwrap() > 0);
        let mut wanted = wants(Parked);
        wanted.checkout = Some(CheckoutId::of("/"));
        let ids = (0..MAX_PREFERENCES).map(|number| ProjectId::of(&format!("away {number}")));
        let wanted: ByProject = ids.map(|id| (id, wanted.clone())).collect();
        let count = projects.len();
        let shown = Shown::new(known(projects.clone(), None), Ok(wanted.clone()));
        assert_eq!(shown.needs_attention.as_ref().unwrap().len(), count);
        encode(&shown).unwrap();
        // With the longest folders there is only room for the rest.
        let mut seen = known(projects, None);
        let mut long = 1;
        let shown = loop {
            let path = format!("/{}", "a".repeat(long * 1000));
            let root = Root {
                real_path: Some(path.clone()),
                path,
                is_other_disk: Some(false),
            };
            let listing = seen.projects.as_mut().unwrap().data_mut().unwrap();
            listing.roots = vec![root; MAX_ROOTS];
            let shown = Shown::new(seen.clone(), Ok(wanted.clone()));
            if shown.needs_attention.is_none() {
                break shown;
            }
            long += 1;
        };
        encode(&shown).unwrap();
    }
}
