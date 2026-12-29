//! The commands of `fleet projects` that change what a person wants of a project.
//! They change nothing in the project and nothing on another computer.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use fleet::error::{Error, ErrorCode, printable};
use fleet::failure::{Began, Failure};
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::{
    CheckoutId, Edit, Listing, Preference, PreferenceChange, ProjectId, ProjectState, TargetId,
    find_checkout, find_project,
};
use fleet::projects::prefer::{Changed, change, stored};

use super::look::{Place, Spot, look};
use super::{Reply, usage};

pub fn run(place: Place, verb: &str, words: &[String], json: bool) -> Result<Reply, Failure> {
    let edit = match verb {
        "park" => Edit::State(ProjectState::Parked),
        "hide" => Edit::State(ProjectState::Hidden),
        "activate" => Edit::State(ProjectState::Active),
        "pin" => Edit::Pinned(true),
        "unpin" => Edit::Pinned(false),
        "prefer" => return prefer(place, words, json),
        "undo" if words.is_empty() => return undo(place),
        "undo" => return Err(usage("'fleet projects undo' takes no project").into()),
        _ => return Err(usage(format!("unknown command 'projects {verb}'")).into()),
    };
    if words.is_empty() {
        return Err(usage(format!("expected 'fleet projects {verb} PROJECT...'")).into());
    }
    place.find(|root, spot, title| {
        let list = list(root, &spot, json)?;
        apply(root, spot.other(), title, &list, words, &edit)
    })
}

fn prefer(place: Place, words: &[String], json: bool) -> Result<Reply, Failure> {
    let (project, checkout) = match words {
        [project, checkout] => (project, checkout),
        // Back to the main one. That needs no list, so also if the project is gone.
        [_] => {
            return place.find(|root, spot, title| {
                let list = list(root, &spot, json)?;
                let edit = Edit::Checkout(None);
                apply(root, spot.other(), title, &list, words, &edit)
            });
        }
        _ => {
            let message = "expected 'fleet projects prefer PROJECT [CHECKOUT]'";
            return Err(usage(message).into());
        }
    };
    place.find(|root, spot, title| {
        let list = list(root, &spot, json)?;
        let known = stored(root, spot.other())?;
        let id = find_project(Some(&list), &known, project)?;
        let real = match spot.other() {
            None => std::fs::canonicalize(checkout).ok(),
            Some(_) => None,
        };
        // The list has paths without links. Of another computer nobody here knows them.
        let real = real.as_deref().and_then(Path::to_str).unwrap_or(checkout);
        let Some(project) = list.projects.iter().find(|p| p.id == id) else {
            let message = format!("the project {id} is not in the last list");
            return Err(Error::new(ErrorCode::InvalidValue, message).into());
        };
        let chosen = find_checkout(project, checkout).or_else(|_| find_checkout(project, real))?;
        let words = [id.to_string()];
        apply(
            root,
            spot.other(),
            title,
            &list,
            &words,
            &Edit::Checkout(chosen),
        )
    })
}

/// It needs no list, so it also works if the project or the other computer is gone.
fn undo(place: Place) -> Result<Reply, Failure> {
    place.find(|root, spot, title| {
        let computer = spot.other();
        // Once more would undo the change before it too.
        let changing = |e| changing(e, false);
        let changes = change(root, |all| all.undo(computer)).map_err(changing)?;
        // Only to show names. Another computer is not asked for that.
        let list = match computer {
            None => list(root, &spot, true).unwrap_or_default(),
            Some(_) => Listing::default(),
        };
        reply(computer, title, changes, &list, false).map_err(changing)
    })
}

/// What was stored when somebody looked last.
fn list(root: &Path, spot: &Spot<'_>, json: bool) -> Result<Listing, Error> {
    let question = |_: Option<&_>| Question::Projects {
        refresh: false,
        roots: Vec::new(),
    };
    let Seen::Projects(seen) = look(root, spot, question, json)? else {
        return Err(mixed_up());
    };
    let list = seen.projects.and_then(|source| source.data().cloned());
    Ok(list.unwrap_or_default())
}

/// Finds all projects before it changes one.
fn apply(
    root: &Path,
    computer: Option<&TargetId>,
    title: &str,
    list: &Listing,
    words: &[String],
    edit: &Edit,
) -> Result<Reply, Failure> {
    let known = stored(root, computer)?;
    let projects = words
        .iter()
        .map(|text| find_project(Some(list), &known, text));
    let projects = projects.collect::<Result<_, Error>>()?;
    let changing = |e| changing(e, true);
    let changes = change(root, |all| all.change(computer, &projects, edit)).map_err(changing)?;
    let can_undo = changes.iter().any(|c| c.before != c.after);
    reply(computer, title, changes, list, can_undo).map_err(changing)
}

/// It is written at once. Only these two codes can come after that.
fn changing(error: Error, can_repeat: bool) -> Failure {
    match error.code {
        ErrorCode::Internal | ErrorCode::NotDurable => {
            Failure::during(error, Began::Unknown, can_repeat)
        }
        _ => error.into(),
    }
}

fn reply(
    computer: Option<&TargetId>,
    title: &str,
    mut changes: Vec<PreferenceChange>,
    list: &Listing,
    can_undo: bool,
) -> Result<Reply, Error> {
    let names: BTreeMap<&ProjectId, &String> =
        list.projects.iter().map(|p| (&p.id, &p.name)).collect();
    let mut text = title.to_owned();
    for change in &mut changes {
        change.name = names.get(&change.project).map(|name| (*name).clone());
        // The name comes last, because it can hold anything.
        let name = change.name.as_deref().unwrap_or("(not in the last list)");
        let _ = writeln!(
            text,
            "{}: {}  {}",
            change.project,
            difference(&change.before, &change.after),
            printable(name)
        );
    }
    if can_undo {
        let which = computer.map_or(String::new(), |id| format!(" --target {id}"));
        let _ = writeln!(text, "Undo: fleet projects undo{which}");
    }
    let changed = Changed {
        target: computer.cloned(),
        changes,
        can_undo,
    };
    Reply::new(&changed, text)
}

fn difference(before: &Preference, after: &Preference) -> String {
    let state = |state| match state {
        ProjectState::Active => "active",
        ProjectState::Parked => "parked",
        ProjectState::Hidden => "hidden",
    };
    let pinned = |is_pinned| if is_pinned { "pinned" } else { "not pinned" };
    let checkout = |id: &Option<CheckoutId>| match id {
        Some(id) => format!("checkout {id}"),
        None => "main checkout".to_owned(),
    };
    let pairs = [
        (state(before.state).into(), state(after.state).into()),
        (
            pinned(before.is_pinned).into(),
            pinned(after.is_pinned).into(),
        ),
        (checkout(&before.checkout), checkout(&after.checkout)),
    ];
    let pairs = pairs.into_iter().filter(|(before, after)| before != after);
    let changes: Vec<String> = pairs.map(|(a, b)| format!("{a} -> {b}")).collect();
    match changes.is_empty() {
        true => "was so already".into(),
        false => changes.join(", "),
    }
}

#[cfg(test)]
mod tests {
    use fleet::failure::Action;

    use super::*;

    /// Twice the same choice is one choice, and twice an undo is two.
    #[test]
    fn an_undo_that_may_be_written_is_not_repeated() {
        for code in [ErrorCode::Internal, ErrorCode::NotDurable] {
            for can_repeat in [true, false] {
                let failure = changing(Error::new(code, "why"), can_repeat);
                let began = Began::Unknown;
                assert_eq!(failure.action, Some(Action { began, can_repeat }));
            }
        }
        let failure = changing(Error::new(ErrorCode::InvalidValue, "why"), false);
        assert_eq!(failure.action, Some(Action::after(ErrorCode::InvalidValue)));
    }
}
