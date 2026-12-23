use std::fmt::Write as _;

use fleet::computer::Computer;
use fleet::error::{Error, printable};
use fleet::look::{Question, Seen};
use lexopt::Arg;

use super::look::{Place, ask, since, size, state};
use super::{Reply, usage};

/// `fleet computer`. The exit code is 1 if a source as a whole could not be read.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let mut place = Place::default();
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    ask(place, &Question::Computer, json, |seen, title| {
        let Seen::Computer(computer) = seen else {
            return Err(fleet::look::mixed_up());
        };
        let mut reply = Reply::new(&computer, title.to_owned() + &text(&computer))?;
        reply.exit = u8::from(computer.system.has_failed() || computer.hardware.has_failed());
        Ok(reply)
    })
}

/// Whatever is known of the two.
fn with(first: Option<impl ToString>, second: Option<String>) -> Option<String> {
    let all: Vec<_> = first
        .map(|first| first.to_string())
        .into_iter()
        .chain(second)
        .collect();
    Some(all.join(" ")).filter(|text| !text.is_empty())
}

fn text(computer: &Computer) -> String {
    let mut text = String::new();
    let mut line = |name: &str, value: Option<String>| {
        let value = value.map_or("unknown".into(), |value| printable(&value));
        let _ = writeln!(text, "{name:<11}{value}");
    };
    if let Some(system) = computer.system.data() {
        line("Computer", system.host.clone());
        let build = system.build.as_ref();
        line(
            "System",
            with(system.name.as_ref(), build.map(|b| format!("({b})"))),
        );
        line("Kernel", Some(system.kernel.clone()));
        let started = system.started_at_ms;
        line("Started", started.map(|at| since(computer.now_ms, at)));
    }
    if let Some(hardware) = computer.hardware.data() {
        line("Model", hardware.model.clone());
        line("Processor", hardware.processor.clone());
        let physical = hardware.physical_cores;
        let physical = physical.map(|count| format!("({count} physical)"));
        line("Cores", with(hardware.logical_cores, physical));
        line("Memory", hardware.memory_bytes.map(size));
    }
    text += &state("System", &computer.system);
    text += &state("Hardware", &computer.hardware);
    text
}
