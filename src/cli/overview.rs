use std::fmt::Write as _;
use std::path::Path;

use fleet::error::Error;
use fleet::measure::clock;
use fleet::model::{Desired, Millis};
use fleet::overview::{self, Computer, Known};
use fleet::remote::STATUS_LIMIT;

use super::status::{ago, amount, measure, percentage};
use super::{Reply, print};

/// `fleet status --all`. As text, a refresh shows each computer as soon as it is
/// known. A document can only be whole, so with `json` it comes at the end.
pub fn reply(root: &Path, desired: &Desired, refresh: bool, json: bool) -> Result<Reply, Error> {
    if !refresh {
        let overview = overview::stored(root, desired, clock)?;
        let computers = overview.computers.iter();
        let mut text: String = computers.map(|c| block(c, overview.now_ms)).collect();
        if overview.computers.iter().any(would_help) {
            text += "Run 'fleet status --all --refresh' to measure now.\n";
        }
        return Reply::new(&overview, text);
    }
    let mut shown = Ok(());
    let show = |computer: &Computer| {
        // If nobody reads any more, the rest is still measured and stored.
        if !json && shown.is_ok() {
            shown = print(&block(computer, clock()));
        }
    };
    let overview = overview::refresh(root, desired, STATUS_LIMIT, measure, clock, show)?;
    shown?;
    let mut reply = Reply::new(&overview, String::new())?;
    reply.exit = u8::from(!overview.computers.iter().all(Computer::is_measured));
    Ok(reply)
}

/// Whether there is something that a measurement could make better, and that no
/// failure explains.
fn would_help(computer: &Computer) -> bool {
    fn is_behind<T>(known: &Known<T>) -> bool {
        let reading = &known.reading;
        reading.failure.is_none() && (known.is_old || reading.last_good.is_none())
    }
    computer.error.is_none()
        && (is_behind(&computer.cpu) || is_behind(&computer.memory) || is_behind(&computer.disk))
}

/// One computer as text.
fn block(computer: &Computer, now: Millis) -> String {
    let mut text = match (&computer.target, computer.is_here) {
        (Some(id), true) => format!("{id} (this computer)\n"),
        (Some(id), false) => format!("{id}\n"),
        (None, _) => "this computer\n".into(),
    };
    if let Some(error) = &computer.error {
        let _ = writeln!(text, "  error: {error}");
    }
    if let Some(error) = &computer.lost {
        let _ = writeln!(text, "  The values from before are gone: {error}");
    }
    text + &values(computer, now)
}

/// The three values, and when they were measured. What is the same for all of them
/// is said once.
fn values(computer: &Computer, now: Millis) -> String {
    let lines = [
        line("CPU", &computer.cpu, now, |cpu| {
            percentage(u16::from(*cpu).into())
        }),
        line("Memory", &computer.memory, now, amount),
        line("Disk", &computer.disk, now, amount),
    ];
    let [(_, note), rest @ ..] = &lines;
    let is_shared = rest.iter().all(|(_, other)| other == note);
    let is_empty = note.is_none() && is_shared;
    match (is_empty, computer.error.is_some()) {
        (true, true) => return String::new(),
        (true, false) => return "  not measured yet\n".into(),
        _ => {}
    }
    let told = |note: &Option<String>| note.clone().unwrap_or("not measured yet".into());
    let mut text = String::new();
    for (value, note) in &lines {
        let _ = writeln!(text, "  {value}");
        if !is_shared {
            let _ = writeln!(text, "    {}", told(note));
        }
    }
    if is_shared {
        let _ = writeln!(text, "  {}", told(note));
    }
    text
}

/// A value, and what there is to say about when it was measured. Nothing if nobody
/// ever tried.
fn line<T>(
    name: &str,
    known: &Known<T>,
    now: Millis,
    print: impl Fn(&T) -> String,
) -> (String, Option<String>) {
    let good = known.reading.last_good.as_ref();
    let value = good.map_or("-".into(), |good| print(&good.value));
    let mark = if known.is_old { "OLD" } else { "" };
    let value = format!("{name:<8}{value:<30}{mark}").trim_end().to_owned();
    let measured = good.map(|_| format!("measured {}", ago(known.age_ms)));
    let failed = known.reading.failure.as_ref().map(|failure| {
        let when = ago(now.checked_sub(failure.failed_at_ms));
        format!("The last attempt, {when}, failed: {}", failure.error)
    });
    let parts: Vec<_> = measured.into_iter().chain(failed).collect();
    let note = (!parts.is_empty()).then(|| parts.join(". "));
    (value, note)
}
