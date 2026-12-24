//! What happened to a step that was announced and not confirmed. The process
//! that took it is gone, so only the two names that it used can tell.

/// What one name holds, seen from a step that replaces one link by another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    Nothing,
    /// The link that the step starts from.
    From,
    /// The link that the step makes.
    To,
    /// Not ours.
    Other,
}

/// What to do before anything else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cleanup {
    Nothing,
    /// The temporary name holds one of our links. Remove it.
    Remove,
    /// The step moved an item of the user to the temporary name. Its own name is
    /// free or holds our new link, so it can go back.
    PutBack,
    /// The temporary name holds an item of the user, and there is no place to put
    /// it. Leave both.
    Leave,
}

/// What is certain after that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof {
    Made,
    NotMade,
    /// Somebody else changed the name. Nothing of ours is there.
    Unclear,
}

/// Settles one step. `has_from` and `has_to` tell whether there is a link before
/// and after it. A step that starts from nothing does not use the temporary name.
pub fn settle(has_from: bool, has_to: bool, name: Held, spare: Held) -> (Cleanup, Proof) {
    let is_from = name == Held::From || (name == Held::Nothing && !has_from);
    let is_to = name == Held::To || (name == Held::Nothing && !has_to);
    let seen = match (is_from, is_to) {
        (true, _) => Proof::NotMade,
        (_, true) => Proof::Made,
        _ => Proof::Unclear,
    };
    match spare {
        Held::Nothing => (Cleanup::Nothing, seen),
        // The two links changed places in one moment. So the one that is left
        // over tells what the name held, also if somebody took it since.
        Held::From if seen == Proof::Unclear => (Cleanup::Remove, Proof::Made),
        Held::To if seen == Proof::Unclear && has_from => (Cleanup::Remove, Proof::NotMade),
        Held::From | Held::To => (Cleanup::Remove, seen),
        Held::Other if !has_from => (Cleanup::Nothing, seen),
        Held::Other if is_to || name == Held::Nothing => (Cleanup::PutBack, Proof::NotMade),
        Held::Other => (Cleanup::Leave, seen),
    }
}

/// Settles one step in which a folder or file of the user and a link of ours change
/// places in one moment: `name`, and a place in the state folder that nothing else uses.
/// `From` is that folder or file here and `To` is the link, in both directions. `takes`
/// tells that the step brings the folder or file to the state folder.
pub fn settle_kept(takes: bool, name: Held, place: Held) -> (Cleanup, Proof) {
    let (taken, not_taken) = match takes {
        true => (Proof::Made, Proof::NotMade),
        false => (Proof::NotMade, Proof::Made),
    };
    match (place, name) {
        (Held::From, _) => (Cleanup::Nothing, taken),
        (Held::To, _) => (Cleanup::Remove, not_taken),
        // Somebody else moved it away.
        (Held::Nothing, Held::To) => (Cleanup::Nothing, Proof::Unclear),
        (Held::Nothing, _) => (Cleanup::Nothing, not_taken),
        // It got the name just before the step, so it was moved in the place of what
        // had to be.
        (Held::Other, Held::Nothing | Held::To) if takes => (Cleanup::PutBack, not_taken),
        (Held::Other, Held::From) if !takes => (Cleanup::PutBack, taken),
        (Held::Other, _) => (Cleanup::Leave, Proof::Unclear),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Cleanup::{Leave, PutBack, Remove};
    use Held::{From, Other, To};
    use Proof::{Made, NotMade, Unclear};

    const NONE: Held = Held::Nothing;
    const KEEP: Cleanup = Cleanup::Nothing;

    /// Every combination: rows by the name, and in a row by the temporary name.
    #[test]
    fn two_names_tell_what_happened() {
        let spares = [NONE, From, To, Other];
        let replace = [
            // The user removed the link: before the step or after it.
            (
                NONE,
                [
                    (KEEP, Unclear),
                    (Remove, Made),
                    (Remove, NotMade),
                    (PutBack, NotMade),
                ],
            ),
            (
                From,
                [
                    (KEEP, NotMade),
                    (Remove, NotMade),
                    (Remove, NotMade),
                    (Leave, NotMade),
                ],
            ),
            (
                To,
                [
                    (KEEP, Made),
                    (Remove, Made),
                    (Remove, Made),
                    (PutBack, NotMade),
                ],
            ),
            (
                Other,
                [
                    (KEEP, Unclear),
                    (Remove, Made),
                    (Remove, NotMade),
                    (Leave, Unclear),
                ],
            ),
        ];
        // Not used: there is no such link, so nothing can be recognized as it.
        let create = [
            (
                NONE,
                [
                    (KEEP, NotMade),
                    (Remove, NotMade),
                    (Remove, NotMade),
                    (KEEP, NotMade),
                ],
            ),
            (
                To,
                [(KEEP, Made), (Remove, Made), (Remove, Made), (KEEP, Made)],
            ),
            (
                Other,
                [
                    (KEEP, Unclear),
                    (Remove, Made),
                    (Remove, Unclear),
                    (KEEP, Unclear),
                ],
            ),
        ];
        let remove = [
            (
                NONE,
                [
                    (KEEP, Made),
                    (Remove, Made),
                    (Remove, Made),
                    (PutBack, NotMade),
                ],
            ),
            (
                From,
                [
                    (KEEP, NotMade),
                    (Remove, NotMade),
                    (Remove, NotMade),
                    (Leave, NotMade),
                ],
            ),
            (
                Other,
                [
                    (KEEP, Unclear),
                    (Remove, Made),
                    (Remove, NotMade),
                    (Leave, Unclear),
                ],
            ),
        ];
        for (has_from, has_to, rows) in [
            (true, true, &replace[..]),
            (false, true, &create[..]),
            (true, false, &remove[..]),
        ] {
            for (name, expected) in rows {
                for (spare, expected) in spares.into_iter().zip(expected) {
                    let settled = settle(has_from, has_to, *name, spare);
                    assert_eq!(settled, *expected, "{has_from} {has_to} {name:?} {spare:?}");
                }
            }
        }
    }

    /// Every combination again: rows by the name, and in a row by the state folder.
    #[test]
    fn two_places_tell_where_a_folder_of_the_user_is() {
        let places = [NONE, From, To, Other];
        let take = [
            (
                NONE,
                [
                    (KEEP, NotMade),
                    (KEEP, Made),
                    (Remove, NotMade),
                    (PutBack, NotMade),
                ],
            ),
            (
                From,
                [
                    (KEEP, NotMade),
                    (KEEP, Made),
                    (Remove, NotMade),
                    (Leave, Unclear),
                ],
            ),
            (
                To,
                [
                    (KEEP, Unclear),
                    (KEEP, Made),
                    (Remove, NotMade),
                    (PutBack, NotMade),
                ],
            ),
            (
                Other,
                [
                    (KEEP, NotMade),
                    (KEEP, Made),
                    (Remove, NotMade),
                    (Leave, Unclear),
                ],
            ),
        ];
        let give = [
            (
                NONE,
                [
                    (KEEP, Made),
                    (KEEP, NotMade),
                    (Remove, Made),
                    (Leave, Unclear),
                ],
            ),
            (
                From,
                [
                    (KEEP, Made),
                    (KEEP, NotMade),
                    (Remove, Made),
                    (PutBack, NotMade),
                ],
            ),
            (
                To,
                [
                    (KEEP, Unclear),
                    (KEEP, NotMade),
                    (Remove, Made),
                    (Leave, Unclear),
                ],
            ),
            (
                Other,
                [
                    (KEEP, Made),
                    (KEEP, NotMade),
                    (Remove, Made),
                    (Leave, Unclear),
                ],
            ),
        ];
        for (takes, rows) in [(true, take), (false, give)] {
            for (name, expected) in rows {
                for (place, expected) in places.into_iter().zip(expected) {
                    let settled = settle_kept(takes, name, place);
                    assert_eq!(settled, expected, "{takes} {name:?} {place:?}");
                    // Only our own link is ever removed.
                    assert_eq!(settled.0 == Remove, place == To);
                }
            }
        }
    }

    /// What one table row could hide: these hold for all of them.
    #[test]
    fn nothing_of_the_user_is_removed_or_called_ours() {
        for (has_from, has_to) in [(true, true), (false, true), (true, false)] {
            for name in [NONE, From, To, Other] {
                for spare in [NONE, From, To, Other] {
                    let (cleanup, proof) = settle(has_from, has_to, name, spare);
                    assert_eq!(cleanup == Remove, matches!(spare, From | To));
                    if name == Other && matches!(spare, NONE | Other) {
                        assert_eq!(proof, Unclear, "{spare:?}");
                    }
                    if cleanup == PutBack {
                        assert!(spare == Other && matches!(name, NONE | To));
                    }
                }
            }
        }
    }
}
