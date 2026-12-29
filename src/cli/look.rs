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
use fleet::model::{
    ChangesSinceScan, Desired, DesiredTarget, Problem, SinceScan, SinceState, Source, SourceState,
    TargetId,
};
use fleet::placed::Places;
use fleet::plan;
use fleet::remote::{self, LIMIT};
use fleet::store::state_root;
use lexopt::{Parser, ValueExt as _};

use super::status::{ago, sentence, span};
use super::{Reply, config, once, usage};

/// The options `--target` and `--config`.
#[derive(Default)]
pub struct Place {
    target: Option<TargetId>,
    config: Option<OsString>,
}

impl Place {
    pub fn has_target(&self) -> bool {
        self.target.is_some()
    }

    pub fn has_config(&self) -> bool {
        self.config.is_some()
    }

    pub fn target(&mut self, args: &mut Parser) -> Result<(), Error> {
        let value = args.value().map_err(usage)?;
        once(&mut self.target, "--target", value.parse().map_err(usage)?)
    }

    pub fn config(&mut self, args: &mut Parser) -> Result<(), Error> {
        let value = args.value().map_err(usage)?;
        once(&mut self.config, "--config", value)
    }
}

/// The computer that a command is about, with what the configuration says about it.
pub enum Spot<'a> {
    /// `None` without `--target`.
    Here(Option<&'a DesiredTarget>),
    There(&'a Desired, &'a TargetId, &'a DesiredTarget),
}

impl<'a> Spot<'a> {
    /// The other computer, and `None` for this one, whatever name it has.
    pub fn other(&self) -> Option<&'a TargetId> {
        match self {
            Self::Here(_) => None,
            Self::There(_, target, _) => Some(target),
        }
    }
}

impl Place {
    /// Does the work for the right computer. It gets the state folder of this one, and
    /// the first line of a text. If the configuration cannot be used, the reply says
    /// that instead.
    pub fn find<E: From<Error>>(
        self,
        work: impl FnOnce(&Path, Spot<'_>, &str) -> Result<Reply, E>,
    ) -> Result<Reply, E> {
        if self.target.is_some() {
            return self.find_with_config(|root, spot, title, _| work(root, spot, title));
        }
        if self.config.is_some() {
            return Err(usage("--config is only for --target").into());
        }
        let root = state_root(|name| var_os(name))?;
        work(&root, Spot::Here(None), "")
    }

    /// The same for work that needs the configuration, also without `--target`.
    pub fn find_with_config<E: From<Error>>(
        self,
        work: impl FnOnce(&Path, Spot<'_>, &str, &Desired) -> Result<Reply, E>,
    ) -> Result<Reply, E> {
        let root = state_root(|name| var_os(name))?;
        let checked = config::load(self.config)?;
        let Some(desired) = &checked.desired else {
            return Ok(config::reply(&checked)?);
        };
        let Some(target) = self.target else {
            return work(&root, Spot::Here(None), "", desired);
        };
        let title = format!("Target: {target}\n");
        let about = plan::target(desired, &target)?;
        if about.route.is_some() {
            let there = Spot::There(desired, &target, about);
            return work(&root, there, &title, desired);
        }
        plan::is_here(&root, desired, &target)?;
        work(&root, Spot::Here(Some(about)), &title, desired)
    }
}

/// Asks this computer or the target, and makes a reply of the answer.
pub fn ask(
    place: Place,
    question: &Question,
    json: bool,
    reply: impl FnOnce(Seen, &str) -> Result<Reply, Error>,
) -> Result<Reply, Error> {
    place.find(|root, spot, title| {
        let seen = look(root, &spot, |_| question.clone(), json)?;
        reply(seen, title)
    })
}

/// Asks the computer that was found. The question can depend on what the configuration
/// says about the target. Without `--target` it gets `None`.
pub fn look(
    root: &Path,
    spot: &Spot<'_>,
    question: impl FnOnce(Option<&DesiredTarget>) -> Question,
    json: bool,
) -> Result<Seen, Error> {
    look_in(root, spot, None, question, json)
}

/// The same for a question about what is placed. `places` is only for this computer: another
/// one knows where that is.
pub fn look_in(
    root: &Path,
    spot: &Spot<'_>,
    places: Option<&Places>,
    question: impl FnOnce(Option<&DesiredTarget>) -> Question,
    json: bool,
) -> Result<Seen, Error> {
    let mut line = Line::new(json);
    let seen = match spot {
        Spot::There(desired, target, about) => {
            let mut heard = line.heard();
            let question = question(Some(about));
            remote::look(root, desired, target, &question, LIMIT, &mut heard)
        }
        Spot::Here(about) => {
            let home = var_os("HOME");
            let here = Here {
                root,
                home: home.as_deref().map(Path::new),
                clock,
                places,
            };
            let mut show = line.heard();
            let mut show = |progress| {
                show(progress);
                Ok(())
            };
            answer(&question(*about), &here, &mut show)
        }
    };
    line.clear();
    seen
}

/// How far it is, on one line that is written over each time. Only for a person at
/// a terminal who gets text.
pub struct Line {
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
    pub fn new(json: bool) -> Self {
        Self {
            is_wanted: !json && stderr().is_terminal(),
            is_shown: false,
        }
    }

    fn show(&mut self, progress: &Progress) {
        if !self.is_wanted {
            return;
        }
        let mut text = "\r\x1b[K".to_owned();
        if progress.items > 0 {
            let _ = write!(text, "{} items", progress.items);
        }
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

    /// Shows it now and then. Another computer can say as much as it likes.
    pub fn heard(&mut self) -> impl FnMut(Progress) {
        let mut show = paced(|progress| {
            self.show(&progress);
            Ok(())
        });
        move |progress| {
            let _ = show(progress);
        }
    }

    pub fn clear(&mut self) {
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

/// Exactly this wide, and with a sign if something is gone.
pub fn fit(text: &str, width: usize) -> String {
    match text.chars().count() > width {
        true => text.chars().take(width - 1).chain(['…']).collect(),
        false => format!("{text:<width$}"),
    }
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

/// What Fleet did to one thing after the scan, to put behind its name.
pub fn mark(since_scan: Option<&SinceScan>) -> &'static str {
    match since_scan.map(|one| one.state) {
        None => "",
        Some(SinceState::Gone) => "  (gone since then)",
        Some(SinceState::Changed) => "  (changed since then)",
        Some(SinceState::Unknown) => "  (not certain since then)",
    }
}

/// The same for the list as a whole.
pub fn changes(changes_since_scan: Option<&ChangesSinceScan>) -> String {
    let Some(ChangesSinceScan { is_changed, error }) = changes_since_scan else {
        return String::new();
    };
    let mut text = String::new();
    if *is_changed {
        text += "\nFleet changed something here after this look, or can have. The totals are from \
                 before that; --refresh looks again.\n";
    }
    if let Some(e) = error {
        let _ = writeln!(
            text,
            "\nNobody can tell all that Fleet did here after this look:\n  {}",
            sentence(e)
        );
    }
    text
}

/// A moment on the clock of the computer that was asked.
pub fn since(now_ms: u64, at_ms: u64) -> String {
    ago(now_ms.checked_sub(at_ms))
}

/// A moment that is still to come on that clock.
pub fn until(now_ms: u64, at_ms: u64) -> String {
    match at_ms.checked_sub(now_ms) {
        Some(left) => format!("in {}", span(left)),
        None => "now".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_that_is_too_long_shows_that() {
        assert_eq!(fit("één", 4), "één ");
        assert_eq!(fit("één twee", 4), "één…");
    }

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
