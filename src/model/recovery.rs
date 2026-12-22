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
