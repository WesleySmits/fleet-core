//! A text that somebody says yes to. It knows which parts change by themselves between
//! two looks, so that a yes to the one still counts for the other.

use std::fmt;

use fleet::error::{Error, ErrorCode};
use fleet::model::Digest;
use serde::Serialize;

use super::usage;

/// The hexadecimal digits of a yes.
const DIGITS: usize = 8;

/// What is shown, and what a yes is bound to: everything that did not go in with
/// [`Text::passing`], and what [`Text::bind`] adds. If you are not sure about a part, bind
/// it.
#[derive(Clone, Debug, Default)]
pub struct Text {
    shown: String,
    bound: String,
}

impl Text {
    /// Only for what is different each time while the change is the same: how long ago,
    /// a measured size, the ID of this run.
    pub fn passing(text: impl Into<String>) -> Self {
        Self {
            shown: text.into(),
            bound: String::new(),
        }
    }

    pub fn append(&mut self, other: &Self) {
        self.shown += &other.shown;
        self.bound += &other.bound;
    }

    /// Binds a yes to the whole of this without showing it. A text for people leaves things
    /// out: it cuts what is long, and gives a number of files where others can have come.
    pub fn bind(&mut self, whole: &impl Serialize) -> Result<(), Error> {
        let whole = serde_json::to_string(whole);
        self.bound += &whole.map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
        self.bound += "\n";
        Ok(())
    }

    pub fn shown(&self) -> &str {
        &self.shown
    }

    /// Whether a yes to the one is also a yes to the other.
    pub fn is_for_the_same(&self, other: &Self) -> bool {
        self.bound == other.bound
    }

    /// The code of a yes to exactly this, and to what the question says that it does.
    pub fn yes(&self, what: &str) -> Yes {
        let digest = Digest::of(format!("{what}\n{}", self.bound).as_bytes());
        Yes(digest.hex()[..DIGITS].to_owned())
    }
}

impl<T: Into<String>> From<T> for Text {
    fn from(text: T) -> Self {
        let shown = text.into();
        Self {
            bound: shown.clone(),
            shown,
        }
    }
}

impl std::ops::AddAssign<&str> for Text {
    fn add_assign(&mut self, text: &str) {
        self.shown += text;
        self.bound += text;
    }
}

impl fmt::Write for Text {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        *self += text;
        Ok(())
    }
}

/// The yes of a person to one text, as `--yes` passes it on. It is not a secret, and does
/// not prove that anybody was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Yes(String);

impl std::str::FromStr for Yes {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self, Error> {
        let is_digit = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if text.len() != DIGITS || !text.bytes().all(is_digit) {
            return Err(usage(
                "--yes: expected the code of 8 digits and letters that Fleet gave with the list",
            ));
        }
        Ok(Self(text.to_owned()))
    }
}

impl fmt::Display for Yes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yes_is_for_all_that_does_not_change_by_itself() {
        let text = |path: &str, age: &str| {
            let mut text = Text::from(format!("Delete {path}, "));
            text.append(&Text::passing(age));
            text += "for good\n";
            text
        };
        let one = text("/a", "1 minute ago ");
        assert_eq!(one.shown(), "Delete /a, 1 minute ago for good\n");
        let yes = one.yes("do this");
        assert_eq!(yes, text("/a", "2 minutes ago ").yes("do this"));
        assert_ne!(yes, text("/b", "1 minute ago ").yes("do this"));
        assert_ne!(yes, one.yes("do that"));
        assert_eq!(yes.to_string().parse::<Yes>().unwrap(), yes);
        // What nobody sees counts as much.
        let with = |more: &str| {
            let mut text = one.clone();
            text.bind(&more).unwrap();
            assert_eq!(text.shown(), one.shown());
            text.yes("do this")
        };
        assert_eq!(with("a"), with("a"));
        assert!(with("a") != with("b") && with("a") != yes);
    }

    #[test]
    fn a_code_has_one_form() {
        for text in ["", "yes", "1A2B3C4D", "1a2b3c4", "1a2b3c4d5", "1a2b3c4é"] {
            assert!(text.parse::<Yes>().is_err(), "{text}");
        }
    }
}
