//! Questions that only a person can answer. They go to standard error, so that
//! `--json` stays one document on standard output.

use std::io::{self, IsTerminal as _, Write as _, stderr, stdin};

use fleet::error::{Error, ErrorCode};
use rustix::termios::{QueueSelector, tcflush};

fn failed(e: impl Into<io::Error>) -> Error {
    let e = e.into();
    Error::new(ErrorCode::Internal, format!("the terminal: {e}"))
}

/// An error if there is nobody to ask.
fn need_person() -> Result<(), Error> {
    if stdin().is_terminal() && stderr().is_terminal() {
        return Ok(());
    }
    let message = "a person has to do this: run it in a terminal, without redirecting its input \
                   or errors";
    Err(Error::new(ErrorCode::ApprovalRequired, message))
}

pub fn show(text: &str) -> Result<(), Error> {
    stderr().write_all(text.as_bytes()).map_err(failed)
}

/// Shows the text and waits for a `yes`. An error if it is anything else.
pub fn approve(text: &str, what: &str) -> Result<(), Error> {
    need_person()?;
    show(&format!("{text}\n"))?;
    // What was typed or pasted before the question is not an answer to it.
    tcflush(stdin(), QueueSelector::IFlush).map_err(failed)?;
    show(&format!(
        "Type yes to {what}. Anything else changes nothing: "
    ))?;
    let mut answer = String::new();
    stdin().read_line(&mut answer).map_err(failed)?;
    match answer == "yes\n" {
        true => Ok(()),
        false => {
            let message = "the answer was not yes, so nothing was changed";
            Err(Error::new(ErrorCode::NotApproved, message))
        }
    }
}
