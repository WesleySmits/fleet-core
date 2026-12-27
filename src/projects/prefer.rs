//! The preferences for projects, as they are stored on the computer where somebody
//! types. The decisions are in [`Preferences`].

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::Projects;
use crate::contract::{self, Message, Version};
use crate::error::{Error, ErrorCode};
use crate::model::{
    ByProject, Listing, Millis, PreferenceChange, Preferences, Source, TargetId, Tasks,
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
}

impl Message for Shown {
    const SCHEMA: &'static str = Projects::SCHEMA;
    /// 1.1 added the preferences. They are never sent and are stored elsewhere, so
    /// [`Projects`] does not have them. The rest is the same.
    const VERSION: Version = Projects::VERSION;
}

impl Shown {
    pub fn new(seen: Projects, preferences: Result<ByProject, Error>) -> Self {
        let (preferences, preferences_error) = match preferences {
            Ok(preferences) => (Some(preferences), None),
            Err(e) => (None, Some(e)),
        };
        Self {
            now_ms: seen.now_ms,
            projects: seen.projects,
            tasks: seen.tasks,
            preferences,
            preferences_error,
        }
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
/// fails, or its result cannot be stored, everything stays as it is.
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
    if read(&store)? != wanted {
        let message = "the stored preferences are not the ones that were just written";
        return Err(Error::new(ErrorCode::Internal, message));
    }
    Ok(changes)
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
