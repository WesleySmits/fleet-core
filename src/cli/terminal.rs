//! Questions that only a person can answer. They go to standard error, so that
//! `--json` stays one document on standard output.

use std::io::{self, IsTerminal as _, Write as _, stderr, stdin};

use fleet::error::{Error, ErrorCode};
use rustix::process::{Signal, getpid, kill_process};
use rustix::termios::{
    LocalModes, OptionalActions, QueueSelector, SpecialCodeIndex, Termios, tcflush, tcgetattr,
    tcsetattr,
};

/// More than any answer needs.
const MAX_TYPED: usize = 200;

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
    // How far it was can still be on this line.
    show(&format!("\r\x1b[K{text}\n"))?;
    // What was typed or pasted before the question is not an answer to it.
    tcflush(stdin(), QueueSelector::IFlush).map_err(failed)?;
    show(&format!(
        "Type yes to {what}. Anything else changes nothing: "
    ))?;
    let mut answer = String::new();
    stdin().read_line(&mut answer).map_err(failed)?;
    match answer == "yes\n" {
        true => Ok(()),
        false => Err(no_answer("the answer was not yes")),
    }
}

fn no_answer(why: &str) -> Error {
    let message = format!("{why}, so nothing was changed");
    Error::new(ErrorCode::NotApproved, message)
}

/// Puts the terminal back as it was, also after an error.
struct Restore(Termios);

impl Drop for Restore {
    fn drop(&mut self) {
        let _ = tcsetattr(stdin(), OptionalActions::Now, &self.0);
    }
}

/// Asks for something that must not be seen. The terminal shows nothing of it.
pub fn hidden(question: &str) -> Result<String, Error> {
    need_person()?;
    let mut settings = tcgetattr(stdin()).map_err(failed)?;
    let restore = Restore(settings.clone());
    // Ctrl-C arrives as a key, because as a signal it would end this process
    // before it can put the terminal back.
    settings.local_modes -= LocalModes::ICANON
        | LocalModes::ECHO
        | LocalModes::ECHONL
        | LocalModes::ISIG
        | LocalModes::IEXTEN;
    settings.special_codes[SpecialCodeIndex::VMIN] = 1;
    settings.special_codes[SpecialCodeIndex::VTIME] = 0;
    // Also drops what was typed before the question.
    tcsetattr(stdin(), OptionalActions::Flush, &settings).map_err(failed)?;
    show(question)?;
    let typed = keys();
    drop(restore);
    show("\n")?;
    match typed? {
        Typed::Line(text) => Ok(text),
        Typed::Nothing => Err(no_answer("nothing was typed")),
        Typed::Stop => {
            // What Ctrl-C does everywhere else.
            let _ = kill_process(getpid(), Signal::INT);
            Err(no_answer("it was stopped"))
        }
    }
}

enum Typed {
    Line(String),
    Nothing,
    Stop,
}

fn keys() -> Result<Typed, Error> {
    let mut typed = Vec::new();
    loop {
        let mut key = [0];
        // Not through the buffer of the standard library, which would keep a copy.
        let count = match rustix::io::read(stdin(), &mut key) {
            Err(rustix::io::Errno::INTR) => continue,
            result => result.map_err(failed)?,
        };
        match key[0] {
            _ if count == 0 => return Ok(Typed::Nothing),
            b'\r' | b'\n' => {
                return Ok(match typed.is_empty() {
                    true => Typed::Nothing,
                    false => Typed::Line(String::from_utf8_lossy(&typed).into_owned()),
                });
            }
            // Ctrl-C and Ctrl-\.
            0x03 | 0x1c => return Ok(Typed::Stop),
            // Ctrl-D.
            0x04 => return Ok(Typed::Nothing),
            // Backspace, which is one of two keys.
            0x08 | 0x7f => drop(typed.pop()),
            // Ctrl-U.
            0x15 => typed.clear(),
            0..0x20 => {}
            key if typed.len() < MAX_TYPED => typed.push(key),
            _ => {}
        }
    }
}
