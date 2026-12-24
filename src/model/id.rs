use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorCode};

const MAX_NAME: usize = 63;

/// Lowercase ASCII letters, digits and single hyphens. This leaves no room for
/// path separators, shell characters, or two names that only look different.
pub(super) fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_NAME
        && text.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// The most of this text that can be a name. Empty if it has nothing for one.
pub fn fitting(text: &str) -> String {
    let text = text.to_ascii_lowercase();
    let words = text.split(|c: char| !c.is_ascii_alphanumeric());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let mut name = words.join("-");
    name.truncate(MAX_NAME);
    name.truncate(name.trim_end_matches('-').len());
    name
}

/// The name under which a program looks for its instructions, such as `AGENTS.md`.
/// Only upper case, because a Mac disk that ignores case has room for one spelling.
fn is_instruction_file(text: &str) -> bool {
    text.len() <= MAX_NAME
        && text
            .strip_suffix(".md")
            .is_some_and(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_uppercase()))
}

fn is_link_name(text: &str) -> bool {
    is_name(text) || is_instruction_file(text)
}

fn is_package_name(text: &str) -> bool {
    text.split_once('/')
        .is_some_and(|(publisher, name)| is_name(publisher) && is_name(name))
}

fn is_hex_id(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Defines a string type that cannot hold an invalid value, however it is made.
macro_rules! text_type {
    ($(#[$doc:meta])* $name:ident, $valid:path, $expected:literal) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = Error;

            fn from_str(text: &str) -> Result<Self, Error> {
                Self::try_from(text.to_owned())
            }
        }

        impl TryFrom<String> for $name {
            type Error = Error;

            fn try_from(text: String) -> Result<Self, Error> {
                if $valid(&text) {
                    Ok(Self(text))
                } else {
                    Err(Error::new(ErrorCode::InvalidValue, concat!("expected ", $expected)))
                }
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}
pub(super) use text_type;

text_type!(
    /// Who a resource belongs to. One person today, a team later.
    OwnerId, is_name, "an owner name of lowercase letters, digits and hyphens"
);
text_type!(
    /// Who performs an action.
    ActorId, is_name, "an actor name of lowercase letters, digits and hyphens"
);
text_type!(
    /// A computer that Fleet manages.
    TargetId, is_name, "a target name of lowercase letters, digits and hyphens"
);
text_type!(
    /// A program that uses skills, such as an AI agent.
    ProductId, is_name, "a product name of lowercase letters, digits and hyphens"
);
text_type!(
    /// `publisher/name`, both in lowercase letters, digits and hyphens.
    PackageName, is_package_name, "a package name like publisher/name"
);
text_type!(
    /// The name of a link in a skills folder, or of a link to an instruction file.
    LinkName, is_link_name,
    "a link name of lowercase letters, digits and hyphens, or one like AGENTS.md"
);
text_type!(
    /// One planned change. The plan, its execution, its evidence and its
    /// restore instructions all share this identifier, so asking twice for the
    /// same run can never become two changes.
    RunId, is_hex_id, "a run ID of 32 lowercase hexadecimal digits"
);

text_type!(
    /// One installation of Fleet. A target name can move to another computer or
    /// come back after a reinstall; this value cannot.
    InstanceId, is_hex_id, "an instance ID of 32 lowercase hexadecimal digits"
);

text_type!(
    /// One pairing of two computers. Pairing them again gives another one.
    PairingId, is_hex_id, "a pairing ID of 32 lowercase hexadecimal digits"
);

impl PackageName {
    /// The name without its publisher, under which a skill is linked.
    pub fn link_name(&self) -> &str {
        self.0.split_once('/').map_or(&self.0, |(_, name)| name)
    }

    pub fn link(&self) -> LinkName {
        LinkName(self.link_name().to_owned())
    }
}

impl LinkName {
    /// Whether this is a link to one file with instructions, and not to the folder of a
    /// skill.
    pub fn is_instructions(&self) -> bool {
        is_instruction_file(&self.0)
    }
}

/// The caller supplies the randomness; this module has no access to it.
impl RunId {
    pub fn from_random(bytes: [u8; 16]) -> Self {
        Self(hex(bytes))
    }
}

impl InstanceId {
    pub fn from_random(bytes: [u8; 16]) -> Self {
        Self(hex(bytes))
    }
}

impl PairingId {
    pub fn from_random(bytes: [u8; 16]) -> Self {
        Self(hex(bytes))
    }
}

fn hex(bytes: [u8; 16]) -> String {
    format!("{:032x}", u128::from_be_bytes(bytes))
}

/// The exact installation that something happens on.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub id: TargetId,
    pub instance: InstanceId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActorKind {
    Human,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actor {
    pub kind: ActorKind,
    pub id: ActorId,
}

impl Actor {
    /// This owner in person.
    pub fn person(owner: &OwnerId) -> Result<Self, Error> {
        Ok(Self {
            kind: ActorKind::Human,
            id: owner.as_str().parse()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_leave_no_room_for_paths_shells_or_lookalikes() {
        for good in ["desk", "a", "build-2", &"a".repeat(63)] {
            assert!(good.parse::<TargetId>().is_ok(), "{good}");
        }
        for bad in [
            "",
            "-a",
            "a-",
            "a--b",
            "A",
            "a b",
            "a/b",
            "..",
            "a.b",
            "a\n",
            "a;b",
            "dé",
            "a_b",
            &"a".repeat(64),
        ] {
            assert!(bad.parse::<TargetId>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn any_text_becomes_a_name_or_nothing() {
        for (text, name) in [
            ("Alice", "alice"),
            ("alice.b_Example--2 ", "alice-b-example-2"),
            ("Élise", "lise"),
            ("-é/", ""),
        ] {
            assert_eq!(fitting(text), name);
        }
        let long = fitting(&format!("{} {}", "a".repeat(62), "b".repeat(9)));
        assert_eq!(long, "a".repeat(62));
        assert!(is_name(&long));
    }

    #[test]
    fn package_names_have_exactly_one_publisher() {
        assert!("example/format-note".parse::<PackageName>().is_ok());
        for bad in ["format-note", "a/b/c", "/b", "a/", "../b", "a/.."] {
            assert!(bad.parse::<PackageName>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_link_is_named_like_a_skill_or_like_an_instruction_file() {
        for (name, is_instructions) in [("format-note", false), ("CLAUDE.md", true)] {
            let name: LinkName = name.parse().unwrap();
            assert_eq!(name.is_instructions(), is_instructions);
        }
        for bad in [
            ".md",
            "claude.md",
            "Claude.md",
            "CLAUDE.MD",
            "CLAUDE",
            "A-B.md",
            "A1.md",
            "A.B.md",
            "../A.md",
            &format!("{}.md", "A".repeat(61)),
        ] {
            assert!(bad.parse::<LinkName>().is_err(), "{bad}");
        }
    }

    #[test]
    fn run_ids_keep_leading_zeros() {
        let id = RunId::from_random([0; 16]);
        assert_eq!(id.as_str(), "0".repeat(32));
        assert_eq!(id.as_str().parse::<RunId>().unwrap(), id);
        // On a disk that ignores case, two spellings would be one folder.
        for bad in [
            "A".repeat(32),
            "a".repeat(31),
            "a".repeat(33),
            "g".repeat(32),
        ] {
            assert!(bad.parse::<RunId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn invalid_text_is_refused_when_read_from_json() {
        assert!(serde_json::from_str::<TargetId>("\"../etc\"").is_err());
    }
}
