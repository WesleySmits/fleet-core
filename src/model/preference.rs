//! What a person wants of their projects: which ones count, which come first and
//! which checkout stands for one. `docs/projects.md` explains it for people.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Checkout, CheckoutId, Listing, Project, ProjectId, TargetId};
use crate::contract::Message;
use crate::error::{Error, ErrorCode};

/// The most that is kept for all computers together. What an undo puts back counts
/// too, so an undo always fits.
pub const MAX_PREFERENCES: usize = 1000;

/// So that a slip of the finger is not the start of the ID of another project.
const MIN_START: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectState {
    #[default]
    Active,
    /// It stays in sight, but asks for no attention.
    Parked,
    Hidden,
}

/// The default is what holds for a project that nobody said anything about.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preference {
    pub state: ProjectState,
    pub is_pinned: bool,
    /// The checkout that stands for the project. `None` is the main one.
    pub checkout: Option<CheckoutId>,
}

/// One thing that a command changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    State(ProjectState),
    Pinned(bool),
    Checkout(Option<CheckoutId>),
}

impl Preference {
    fn with(&self, edit: &Edit) -> Self {
        let mut new = self.clone();
        match edit {
            Edit::State(state) => new.state = *state,
            Edit::Pinned(is_pinned) => new.is_pinned = *is_pinned,
            Edit::Checkout(checkout) => new.checkout.clone_from(checkout),
        }
        new
    }
}

pub type ByProject = BTreeMap<ProjectId, Preference>;

/// The preferences for the projects of one computer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    /// Only those that differ from the default.
    projects: ByProject,
    /// What the last change replaced, also if that was the default. It is in the same
    /// file, so a change and its undo cannot get apart.
    undo: ByProject,
}

/// Everything that is stored, for this computer and the ones paired with it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Untrusted")]
pub struct Preferences {
    here: Kept,
    targets: BTreeMap<TargetId, Kept>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Untrusted {
    here: Kept,
    targets: BTreeMap<TargetId, Kept>,
}

impl Message for Preferences {
    const SCHEMA: &'static str = "fleet.project-preferences";
}

impl TryFrom<Untrusted> for Preferences {
    type Error = Error;

    fn try_from(Untrusted { here, targets }: Untrusted) -> Result<Self, Error> {
        let read = Self { here, targets };
        let default = Preference::default();
        let mut stored = read.kept().flat_map(|kept| kept.projects.values());
        if stored.any(|preference| *preference == default) {
            let message = "a preference says nothing";
            return Err(Error::new(ErrorCode::InvalidMessage, message));
        }
        drop(stored);
        read.check_size()?;
        Ok(read)
    }
}

/// What happened to one project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreferenceChange {
    pub project: ProjectId,
    /// `None` if the last list does not have it, or was not asked for.
    pub name: Option<String>,
    pub before: Preference,
    /// The same as `before` if it was so already.
    pub after: Preference,
}

impl Preferences {
    /// `None` is this computer.
    pub fn of(&self, computer: Option<&TargetId>) -> &ByProject {
        static NONE: ByProject = BTreeMap::new();
        match computer {
            None => &self.here.projects,
            Some(id) => self.targets.get(id).map_or(&NONE, |kept| &kept.projects),
        }
    }

    /// After an error the value is not fit to be stored.
    pub fn change(
        &mut self,
        computer: Option<&TargetId>,
        projects: &BTreeSet<ProjectId>,
        edit: &Edit,
    ) -> Result<Vec<PreferenceChange>, Error> {
        let known = self.of(computer);
        let new = projects.iter().map(|id| {
            let before = known.get(id).cloned().unwrap_or_default();
            (id.clone(), before.with(edit))
        });
        let new = new.collect();
        let changes = self.put(computer, new);
        let replaced = changes.iter().filter(|c| c.before != c.after);
        let replaced: ByProject = replaced
            .map(|c| (c.project.clone(), c.before.clone()))
            .collect();
        // What changes nothing leaves the change before it to undo.
        if !replaced.is_empty() {
            self.entry(computer).undo = replaced;
        }
        self.forget_empty();
        self.check_size()?;
        Ok(changes)
    }

    /// Puts back the last change of this computer. After that there is nothing more.
    pub fn undo(&mut self, computer: Option<&TargetId>) -> Result<Vec<PreferenceChange>, Error> {
        let before = std::mem::take(&mut self.entry(computer).undo);
        if before.is_empty() {
            let message = "there is no change of a preference to undo; only the last one is kept";
            return Err(Error::new(ErrorCode::NothingToRollBack, message));
        }
        let changes = self.put(computer, before);
        self.forget_empty();
        Ok(changes)
    }

    fn forget_empty(&mut self) {
        self.targets.retain(|_, kept| *kept != Kept::default());
    }

    fn put(&mut self, computer: Option<&TargetId>, new: ByProject) -> Vec<PreferenceChange> {
        let known = &mut self.entry(computer).projects;
        let changes = new.into_iter().map(|(project, after)| {
            let before = match after == Preference::default() {
                true => known.remove(&project),
                false => known.insert(project.clone(), after.clone()),
            };
            PreferenceChange {
                project,
                name: None,
                before: before.unwrap_or_default(),
                after,
            }
        });
        changes.collect()
    }

    fn entry(&mut self, computer: Option<&TargetId>) -> &mut Kept {
        match computer {
            None => &mut self.here,
            Some(id) => self.targets.entry(id.clone()).or_default(),
        }
    }

    fn kept(&self) -> impl Iterator<Item = &Kept> {
        [&self.here].into_iter().chain(self.targets.values())
    }

    fn check_size(&self) -> Result<(), Error> {
        let sizes = self
            .kept()
            .map(|kept| kept.projects.len() + kept.undo.len());
        if sizes.sum::<usize>() <= MAX_PREFERENCES {
            return Ok(());
        }
        let message = format!(
            "there is room for {MAX_PREFERENCES} preferences of projects, with those that an \
             undo puts back; 'fleet projects activate', 'unpin' and 'prefer PROJECT' make room"
        );
        Err(Error::new(ErrorCode::MessageTooLarge, message))
    }
}

/// The project that a person means: by its ID, its name or the start of its ID.
/// `known` has preferences of projects that can be gone from the list.
pub fn find_project(
    listing: Option<&Listing>,
    known: &ByProject,
    text: &str,
) -> Result<ProjectId, Error> {
    let listed = || listing.into_iter().flat_map(|listing| &listing.projects);
    let ids: BTreeSet<_> = listed().map(|p| &p.id).chain(known.keys()).collect();
    let mut found: Vec<_> = ids.iter().filter(|id| id.as_str() == text).collect();
    if found.is_empty() {
        let is_named = |id: &&&ProjectId| listed().any(|p| p.id == ***id && p.name == text);
        found = ids.iter().filter(is_named).collect();
    }
    if found.is_empty() && text.len() >= MIN_START {
        found = ids
            .iter()
            .filter(|id| id.as_str().starts_with(text))
            .collect();
    }
    let message = match found[..] {
        [id] => return Ok((*id).clone()),
        [] => format!(
            "no project {text:?} in the last list, so nothing was changed; 'fleet projects \
             --refresh' looks again"
        ),
        _ => {
            let ids: Vec<_> = found.iter().map(|id| id.as_str()).collect();
            let ids = ids.join(", ");
            format!("{text:?} can be any of {ids}, so nothing was changed; give one of these IDs")
        }
    };
    Err(Error::new(ErrorCode::InvalidValue, message))
}

/// The checkout that a person means by its ID or path. The main one is the default,
/// so for that nothing has to be stored.
pub fn find_checkout(project: &Project, text: &str) -> Result<Option<CheckoutId>, Error> {
    let path = std::path::Path::new(text);
    let mut all = project.checkouts.iter();
    let found = all.find(|c| c.id.as_str() == text || std::path::Path::new(&c.path) == path);
    match found {
        Some(checkout) if checkout.is_missing || checkout.is_gone() => {
            let message = format!("the folder of the checkout {text:?} is not there");
            Err(Error::new(ErrorCode::InvalidValue, message))
        }
        Some(checkout) => Ok((!checkout.is_main).then(|| checkout.id.clone())),
        None => {
            let message = format!(
                "the project {} has no checkout {text:?} in the last list, so nothing was \
                 changed; expected its ID or full path",
                project.id
            );
            Err(Error::new(ErrorCode::InvalidValue, message))
        }
    }
}

/// The checkout that stands for a project, and whether that is another one than the
/// person chose, because that one is not there.
pub fn standing<'a>(
    project: &'a Project,
    chosen: Option<&CheckoutId>,
) -> (Option<&'a Checkout>, bool) {
    let mut all = project.checkouts.iter();
    let found = chosen.and_then(|id| all.find(|c| c.id == *id && !c.is_missing && !c.is_gone()));
    let main = || project.checkouts.iter().find(|c| c.is_main);
    (found.or_else(main), chosen.is_some() && found.is_none())
}

/// Where a project is in the list, from top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Part {
    Attention,
    Rest,
    Parked,
    Hidden,
}

impl Part {
    /// Somebody who waits for an answer is not helped by a project that is parked.
    pub fn of(state: ProjectState, is_waiting: bool, has_reason: bool) -> Self {
        match state {
            ProjectState::Hidden => Self::Hidden,
            ProjectState::Parked if !is_waiting => Self::Parked,
            ProjectState::Active if !is_waiting && !has_reason => Self::Rest,
            _ => Self::Attention,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::project::tests::checkout;
    use super::super::{RunId, SinceScan, SinceState};
    use super::*;
    use crate::contract::{decode, encode};

    fn id(name: &str) -> ProjectId {
        ProjectId::of(name)
    }

    fn ids(names: &[&str]) -> BTreeSet<ProjectId> {
        names.iter().map(|name| id(name)).collect()
    }

    fn numbered(numbers: std::ops::Range<usize>) -> BTreeSet<ProjectId> {
        numbers.map(|number| id(&number.to_string())).collect()
    }

    fn project(folder: &str) -> Project {
        let mut main = checkout(folder);
        main.is_main = true;
        Project {
            id: id(folder),
            name: folder.rsplit('/').next().unwrap().into(),
            git_dir: format!("{folder}/.git"),
            remote: None,
            checkouts: vec![main, checkout(&format!("{folder}-side"))],
            checkouts_left_out: 0,
            is_seen: true,
            last_seen_ms: 5,
            problems: Vec::new(),
        }
    }

    const PARK: Edit = Edit::State(ProjectState::Parked);

    #[test]
    fn each_kind_of_change_can_be_undone_once() {
        let laptop: TargetId = "laptop".parse().unwrap();
        for computer in [None, Some(&laptop)] {
            for wanted in [
                PARK,
                Edit::State(ProjectState::Hidden),
                Edit::State(ProjectState::Active),
                Edit::Pinned(true),
                Edit::Pinned(false),
                Edit::Checkout(Some(CheckoutId::of("/srv/b"))),
                Edit::Checkout(None),
            ] {
                // One of the two has every kind of preference already.
                let mut all = Preferences::default();
                for wanted in [
                    PARK,
                    Edit::Pinned(true),
                    Edit::Checkout(Some(CheckoutId::of("/srv/a"))),
                ] {
                    all.change(computer, &ids(&["shop"]), &wanted).unwrap();
                }
                let before = all.of(computer).clone();
                let both = ids(&["shop", "notes"]);
                let changes = all.change(computer, &both, &wanted).unwrap();
                assert_eq!(changes.len(), 2);
                for change in &changes {
                    assert_eq!(change.after, change.before.with(&wanted));
                }
                let changed = changes.iter().any(|c| c.before != c.after);
                assert!(changed || wanted == PARK, "{wanted:?}");
                all.undo(computer).unwrap();
                assert_eq!(*all.of(computer), before, "{wanted:?}");
                let again = all.undo(computer).unwrap_err();
                assert_eq!(again.code, ErrorCode::NothingToRollBack);
            }
        }
    }

    #[test]
    fn a_change_that_changes_nothing_keeps_the_last_undo() {
        let mut all = Preferences::default();
        all.change(None, &ids(&["shop"]), &PARK).unwrap();
        let stored = all.clone();
        let laptop: TargetId = "laptop".parse().unwrap();
        let active = Edit::State(ProjectState::Active);
        all.change(Some(&laptop), &ids(&["shop"]), &active).unwrap();
        let changes = all.change(None, &ids(&["shop"]), &PARK).unwrap();
        assert_eq!(changes[0].before, changes[0].after);
        assert_eq!(all, stored);
        all.undo(None).unwrap();
        assert_eq!(all, Preferences::default());
    }

    #[test]
    fn each_computer_has_its_own_preferences_and_undo() {
        let laptop: TargetId = "laptop".parse().unwrap();
        let mut all = Preferences::default();
        all.change(Some(&laptop), &ids(&["shop"]), &PARK).unwrap();
        assert!(all.of(None).is_empty());
        all.change(None, &ids(&["shop"]), &Edit::Pinned(true))
            .unwrap();
        all.undo(Some(&laptop)).unwrap();
        assert!(all.of(Some(&laptop)).is_empty() && all.targets.is_empty());
        assert!(all.of(None)[&id("shop")].is_pinned);
    }

    #[test]
    fn when_it_is_full_nothing_is_dropped_and_room_can_be_made() {
        let laptop: TargetId = "laptop".parse().unwrap();
        let half = MAX_PREFERENCES / 2;
        let mut all = Preferences::default();
        all.change(Some(&laptop), &numbered(0..half / 2), &PARK)
            .unwrap();
        all.change(None, &numbered(0..half / 2), &PARK).unwrap();
        assert_eq!(
            decode::<Preferences>(&encode(&all).unwrap()),
            Ok(all.clone())
        );
        let one_more = numbered(half..half + 1);
        // The new undo is smaller, so this one still fits.
        all.change(None, &one_more, &PARK).unwrap();
        let too_many = numbered(half..MAX_PREFERENCES);
        let refused = all.clone().change(None, &too_many, &PARK).unwrap_err();
        assert_eq!(refused.code, ErrorCode::MessageTooLarge);
        let active = Edit::State(ProjectState::Active);
        all.change(None, &numbered(0..half / 2), &active).unwrap();
        all.undo(None).unwrap();
        assert_eq!(all.of(None).len(), half / 2 + 1);
    }

    #[test]
    fn a_file_that_fleet_cannot_have_written_is_refused() {
        let mut all = Preferences::default();
        all.change(None, &ids(&["shop"]), &PARK).unwrap();
        let text = String::from_utf8(encode(&all).unwrap()).unwrap();
        assert!(decode::<Preferences>(text.as_bytes()).is_ok());
        for (from, to) in [
            ("\"parked\"", "\"active\""),
            ("\"parked\"", "\"asleep\""),
            ("\"is_pinned\":false", "\"is_pinned\":false,\"note\":1"),
            ("\"targets\":{}", "\"targets\":{\"../x\":{}}"),
            (id("shop").as_str(), "shop"),
        ] {
            assert!(text.contains(from), "{from}");
            let error = decode::<Preferences>(text.replacen(from, to, 1).as_bytes());
            assert_eq!(error.unwrap_err().code, ErrorCode::InvalidMessage, "{to}");
        }
        // One more than there can be.
        let mut full = Preferences::default();
        full.here.projects = numbered(0..MAX_PREFERENCES + 1)
            .into_iter()
            .map(|id| (id, Preference::default().with(&PARK)))
            .collect();
        assert!(decode::<Preferences>(&encode_unchecked(&full)).is_err());
    }

    fn encode_unchecked(all: &Preferences) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": Preferences::SCHEMA,
            "version": {"major": 1, "minor": 0},
            "data": all,
        }))
        .unwrap()
    }

    #[test]
    fn a_name_has_to_mean_one_project() {
        let (shop, other) = (project("/srv/a/shop"), project("/srv/b/shop"));
        let mut notes = project("/srv/notes");
        // A name can look like the ID of another one.
        notes.name = shop.id.as_str()[..5].into();
        let listing = Listing {
            roots: Vec::new(),
            projects: vec![shop.clone(), other.clone(), notes.clone()],
            projects_left_out: 0,
            changes_since_scan: None,
        };
        let gone = id("/srv/gone");
        let known = ByProject::from([(gone.clone(), Preference::default())]);
        let find = |text: &str| find_project(Some(&listing), &known, text);
        assert_eq!(find(shop.id.as_str()), Ok(shop.id.clone()));
        assert_eq!(find(&shop.id.as_str()[..11]), Ok(shop.id.clone()));
        assert_eq!(find(&notes.name), Ok(notes.id.clone()));
        assert_eq!(find(&other.id.as_str()[..4]), Ok(other.id.clone()));
        assert!(find(&other.id.as_str()[..3]).is_err());
        // A whole ID goes before a name.
        let mut same = listing.clone();
        same.projects[2].name = shop.id.to_string();
        let found = find_project(Some(&same), &known, shop.id.as_str());
        assert_eq!(found, Ok(shop.id.clone()));
        // Its preferences can still be taken away.
        assert_eq!(find(gone.as_str()), Ok(gone.clone()));

        let double = find("shop").unwrap_err().to_string();
        assert!(double.contains(shop.id.as_str()) && double.contains(other.id.as_str()));
        for unknown in ["", "sho", "SHOP", "\u{1b}[2J"] {
            let error = find(unknown).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidValue);
            assert!(!error.to_string().contains('\u{1b}'));
        }
        assert!(find_project(None, &ByProject::new(), "shop").is_err());
    }

    #[test]
    fn a_checkout_that_is_gone_leaves_the_main_one() {
        let mut shop = project("/srv/shop");
        let (main, side) = (shop.checkouts[0].clone(), shop.checkouts[1].clone());
        assert_eq!(find_checkout(&shop, &main.path), Ok(None));
        for text in ["/srv/shop-side", "/srv/shop-side/", side.id.as_str()] {
            assert_eq!(find_checkout(&shop, text), Ok(Some(side.id.clone())));
        }
        assert!(find_checkout(&shop, "shop-side").is_err());
        assert_eq!(standing(&shop, None), (Some(&main), false));
        assert_eq!(standing(&shop, Some(&side.id)), (Some(&side), false));
        // Its disk is away, so what is known of it still holds.
        shop.checkouts[1].is_seen = false;
        assert!(!standing(&shop, Some(&side.id)).1);
        shop.checkouts[1].is_missing = true;
        assert_eq!(standing(&shop, Some(&side.id)), (Some(&main), true));
        assert!(find_checkout(&shop, side.id.as_str()).is_err());
        shop.checkouts[1].is_missing = false;
        assert!(find_checkout(&shop, side.id.as_str()).is_ok());
        shop.checkouts[1].since_scan = Some(SinceScan {
            state: SinceState::Gone,
            at_ms: 1,
            run: RunId::from_random([1; 16]),
        });
        assert_eq!(standing(&shop, Some(&side.id)), (Some(&main), true));
        assert!(find_checkout(&shop, side.id.as_str()).is_err());
        shop.checkouts.clear();
        assert_eq!(standing(&shop, Some(&side.id)), (None, true));
    }

    #[test]
    fn only_a_person_who_waits_gets_a_parked_project_to_the_top() {
        use ProjectState::*;
        for (state, is_waiting, has_reason, part) in [
            (Active, false, false, Part::Rest),
            (Active, false, true, Part::Attention),
            (Active, true, true, Part::Attention),
            (Parked, false, true, Part::Parked),
            (Parked, false, false, Part::Parked),
            (Parked, true, true, Part::Attention),
            (Hidden, true, true, Part::Hidden),
            (Hidden, false, false, Part::Hidden),
        ] {
            assert_eq!(Part::of(state, is_waiting, has_reason), part);
        }
    }
}
