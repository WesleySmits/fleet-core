//! What all commands that look at a computer have in common: which one it is,
//! asking it, and showing how far it is.

use std::env::var_os;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{IsTerminal as _, Write as _, stderr};
use std::path::Path;

use fleet::error::{Error, quoted};
use fleet::look::{Here, Progress, Question, Seen, answer, paced};
use fleet::measure::clock;
use fleet::model::{Problem, Source, SourceState, TargetId};
use fleet::plan;
use fleet::remote::{self, LIMIT};
use fleet::store::state_root;
use lexopt::{Parser, ValueExt as _};

use super::status::{ago, sentence};
use super::{Reply, config, once, usage};

/// The options `--target` and `--config`.
#[derive(Default)]
pub struct Place {
    target: Option<TargetId>,
    config: Option<OsString>,
}

impl Place {
    pub fn target(&mut self, args: &mut Parser) -> Result<(), Error> {
        let value = args.value().map_err(usage)?;
        once(&mut self.target, "--target", value.parse().map_err(usage)?)
    }

    pub fn config(&mut self, args: &mut Parser) -> Result<(), Error> {
        let value = args.value().map_err(usage)?;
        once(&mut self.config, "--config", value)
    }
}

/// Asks this computer or the target, and makes a reply of the answer. If the
/// configuration cannot be used, the reply says that instead.
pub fn ask(
    place: Place,
    question: &Question,
    json: bool,
    reply: impl FnOnce(Seen, &str) -> Result<Reply, Error>,
) -> Result<Reply, Error> {
    let root = state_root(|name| var_os(name))?;
    let mut line = Line::new(json);
    let mut title = String::new();
    if let Some(target) = place.target {
        let checked = config::load(place.config)?;
        let Some(desired) = &checked.desired else {
            return config::reply(&checked);
        };
        title = format!("Target: {target}\n");
        if plan::target(desired, &target)?.route.is_some() {
            let seen = {
                // Another computer can say as much as it likes.
                let mut show = paced(|progress| {
                    line.show(&progress);
                    Ok(())
                });
                remote::look(&root, desired, &target, question, LIMIT, |progress| {
                    let _ = show(progress);
                })
            };
            line.clear();
            return reply(seen?, &title);
        }
        plan::is_here(&root, desired, &target)?;
    } else if place.config.is_some() {
        return Err(usage("--config is only for --target"));
    }
    let home = var_os("HOME");
    let here = Here {
        root: &root,
        home: home.as_deref().map(Path::new),
        clock,
    };
    let seen = {
        let mut show = paced(|progress| {
            line.show(&progress);
            Ok(())
        });
        answer(question, &here, &mut show)
    };
    line.clear();
    reply(seen?, &title)
}

/// How far it is, on one line that is written over each time. Only for a person at
/// a terminal who gets text.
struct Line {
    is_wanted: bool,
    is_shown: bool,
}

/// The columns that fit next to the numbers on a line of 80.
const MAX_AT: usize = 44;

/// The end of a text that takes at most this many columns. Any character that is
/// not plain counts as a wide one, so it can end up shorter.
fn end_of(text: &str, most: usize) -> &str {
    let mut used = 0;
    for (place, character) in text.char_indices().rev() {
        used += if character.is_ascii() { 1 } else { 2 };
        if used > most {
            return &text[place + character.len_utf8()..];
        }
    }
    text
}

impl Line {
    fn new(json: bool) -> Self {
        Self {
            is_wanted: !json && stderr().is_terminal(),
            is_shown: false,
        }
    }

    fn show(&mut self, progress: &Progress) {
        if !self.is_wanted {
            return;
        }
        let mut text = format!("\r\x1b[K{} items", progress.items);
        if progress.bytes > 0 {
            let _ = write!(text, ", {}", size(progress.bytes));
        }
        if let Some(at) = &progress.at {
            let at = quoted(at);
            let end = end_of(&at, MAX_AT);
            let cut = if end.len() < at.len() { "…" } else { "" };
            let _ = write!(text, "  {cut}{end}");
        }
        // If it cannot be shown, the work is no less useful.
        let _ = stderr().write_all(text.as_bytes());
        self.is_shown = true;
    }

    fn clear(&mut self) {
        if self.is_shown {
            let _ = stderr().write_all(b"\r\x1b[K");
        }
        self.is_shown = false;
    }
}

/// Bytes in the largest unit that leaves something before the point.
pub fn size(bytes: u64) -> String {
    let units = [("GiB", 30), ("MiB", 20), ("KiB", 10)];
    let unit = units.into_iter().find(|(_, bits)| bytes >> bits > 0);
    let Some((unit, bits)) = unit else {
        return format!("{bytes} bytes");
    };
    let tenths = (u128::from(bytes) * 10) >> bits;
    format!("{}.{} {unit}", tenths / 10, tenths % 10)
}

/// What there is to say about a source next to its data: nothing if it is
/// complete, and otherwise why it is not. `name` starts the sentence.
pub fn state<T>(name: &str, source: &Source<T>) -> String {
    let mut text = match source.state() {
        SourceState::Complete => return String::new(),
        SourceState::Partial => format!("{name}: not everything could be read\n"),
        SourceState::Absent => format!("{name}: not on this computer\n"),
        SourceState::Failed => format!("{name}: could not be read\n"),
    };
    for Problem { error, count } in source.problems() {
        let times = match count {
            1 => String::new(),
            count => format!(" ({count} times)"),
        };
        let _ = writeln!(text, "  {}{times}", sentence(error));
    }
    text
}

/// A moment on the clock of the computer that was asked.
pub fn since(now_ms: u64, at_ms: u64) -> String {
    ago(now_ms.checked_sub(at_ms))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_has_a_unit_that_fits() {
        for (bytes, shown) in [
            (0, "0 bytes"),
            (1023, "1023 bytes"),
            (1024, "1.0 KiB"),
            ((1 << 20) - 1, "1023.9 KiB"),
            (3 << 29, "1.5 GiB"),
            (u64::MAX, "17179869183.9 GiB"),
        ] {
            assert_eq!(size(bytes), shown);
        }
    }

    #[test]
    fn a_line_of_progress_is_cut_to_what_fits() {
        assert_eq!(end_of("/a/b", 4), "/a/b");
        assert_eq!(end_of("/a/bc", 4), "a/bc");
        assert_eq!(end_of("/a/日本", 4), "日本");
        assert_eq!(end_of("/a/日本", 5), "/日本");
        assert_eq!(end_of("日本", 3), "本");
    }
}
