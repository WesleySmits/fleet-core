use std::cmp::Reverse;
use std::fmt::Write as _;

use fleet::error::{Error, printable};
use fleet::look::{Question, Seen, mixed_up};
use fleet::processes::{List, Process, Processes};
use lexopt::{Arg, ValueExt as _};

use super::look::{Place, ask, fit, since, size, state};
use super::{Reply, once, usage};

/// How many people see without `--all`.
const SHOWN: usize = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
enum By {
    Cpu,
    Memory,
}

/// `fleet processes`.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut is_all, mut by) = (Place::default(), false, None);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Long("all") => is_all = true,
            Arg::Long("by") => {
                let value = args.value().map_err(usage)?.string().map_err(usage)?;
                let value = match &*value {
                    "cpu" => By::Cpu,
                    "memory" => By::Memory,
                    _ => return Err(usage("--by takes cpu or memory")),
                };
                once(&mut by, "--by", value)?;
            }
            other => return Err(usage(other.unexpected())),
        }
    }
    let by = by.unwrap_or(By::Cpu);
    ask(place, &Question::Processes, json, |seen, title| {
        let Seen::Processes(seen) = seen else {
            return Err(mixed_up());
        };
        let text = title.to_owned() + &text(&seen, by, is_all);
        let mut reply = Reply::new(&seen, text)?;
        reply.exit = u8::from(seen.processes.has_failed());
        Ok(reply)
    })
}

fn text(seen: &Processes, by: By, is_all: bool) -> String {
    let mut text = String::new();
    if let Some(list) = seen.processes.data() {
        table(&mut text, list, by, is_all, seen.now_ms);
    }
    text + &state("Processes", &seen.processes)
}

fn table(text: &mut String, list: &List, by: By, is_all: bool, now_ms: u64) {
    let mut rows: Vec<&Process> = list.processes.iter().collect();
    if by == By::Memory {
        rows.sort_by_key(|process| Reverse(process.memory_bytes));
    }
    let shown = if is_all { rows.len() } else { SHOWN };
    let _ = writeln!(
        text,
        "{:>7}  {} {:>7}  {:>10}  {} Started",
        "PID",
        fit("User", 14),
        "CPU",
        "Memory",
        fit("Name", 20)
    );
    for process in rows.iter().take(shown) {
        let user = process.user.as_deref().map(printable);
        let cpu = process
            .cpu_permille
            .map(|cpu| format!("{}.{}%", cpu / 10, cpu % 10));
        let started = process.started_at_ms.map(|at| since(now_ms, at));
        let _ = writeln!(
            text,
            "{:>7}  {} {:>7}  {:>10}  {} {}",
            process.pid,
            fit(&user.unwrap_or_else(|| process.uid.to_string()), 14),
            cpu.unwrap_or_else(|| "?".into()),
            size(process.memory_bytes),
            fit(&printable(&process.name), 20),
            started.unwrap_or_else(|| "?".into()),
        );
    }
    if let Some(hidden) = rows.len().checked_sub(shown).filter(|hidden| *hidden > 0) {
        let what = match by {
            By::Cpu => "the processor",
            By::Memory => "memory",
        };
        let _ = writeln!(
            text,
            "\n{hidden} more use less of {what}. --all shows them, --by cpu or memory sorts them."
        );
    }
}
