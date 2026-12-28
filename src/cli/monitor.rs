use std::env::var_os;
use std::fmt::Write as _;
use std::path::PathBuf;

use fleet::error::{Error, ErrorCode};
use fleet::measure::clock;
use fleet::monitor::{self, Job, Monitor, MonitorOutcome, MonitorRun, MonitorState};
use fleet::store::{Store, state_root};
use lexopt::Arg;

use super::status::{ago, measure, sentence};
use super::{Reply, no_more, usage};

/// `fleet monitor` tells whether the system measures this computer by itself. `once` is
/// what the system then starts.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Error> {
    let action = match args.next().map_err(usage)? {
        None => None,
        Some(Arg::Value(action)) => Some(action),
        Some(other) => return Err(usage(other.unexpected())),
    };
    no_more(args)?;
    let root = state_root(|name| var_os(name))?;
    match action.as_ref().map(|action| action.to_str()) {
        None => {}
        Some(Some("start")) => {
            // What the system starts has to be able to use it.
            Store::open(&root)?;
            monitor::start(&home()?, &job(&root)?)?;
        }
        Some(Some("stop")) => monitor::stop(&home()?)?,
        Some(Some("once")) => return once(&Store::open(&root)?),
        Some(_) => return Err(usage("expected 'fleet monitor [start|stop|once]'")),
    }
    let monitor = monitor::state(Store::open_existing(&root)?.as_ref(), &home()?, clock)?;
    let mut reply = Reply::new(&monitor, text(&monitor))?;
    reply.exit = u8::from(monitor.problem.is_some());
    Ok(reply)
}

fn home() -> Result<PathBuf, Error> {
    let home = var_os("HOME").map(PathBuf::from);
    home.filter(|home| home.is_absolute()).ok_or_else(|| {
        let message = "HOME is not set to an absolute path";
        Error::new(ErrorCode::InvalidValue, message)
    })
}

/// This program. The system starts it without the variables of a terminal.
fn job(root: &std::path::Path) -> Result<Job, Error> {
    let program = std::env::current_exe().map_err(|e| {
        let message = format!("cannot tell where this program is: {e}");
        Error::new(ErrorCode::Internal, message)
    })?;
    let by_itself = state_root(|name| if name == "HOME" { var_os(name) } else { None }).ok();
    let is_elsewhere = by_itself.as_deref() != Some(root);
    Ok(Job {
        program,
        root: is_elsewhere.then(|| root.to_owned()),
    })
}

fn once(store: &Store) -> Result<Reply, Error> {
    let run = monitor::once(store, measure, clock, monitor::asleep())?;
    let mut text = match run.outcome {
        MonitorOutcome::Measured => "This computer was measured.\n",
        MonitorOutcome::Recent => "This computer was measured just before, so not again.\n",
        MonitorOutcome::Slept => "This computer slept in the meantime, so nothing was stored.\n",
    }
    .to_owned();
    let MonitorRun { history_error, .. } = &run;
    if let Some(error) = history_error {
        let _ = writeln!(text, "{}", sentence(error));
    }
    let mut reply = Reply::new(&run, text)?;
    reply.exit = u8::from(run.history_error.is_some());
    Ok(reply)
}

fn text(monitor: &Monitor) -> String {
    let every = format!("{} s", monitor.every_ms / 1000);
    let mut text = match monitor.state {
        MonitorState::Off => "This computer is not measured by itself. 'fleet monitor start' \
                              changes that.\n"
            .to_owned(),
        MonitorState::On => format!("This computer is measured every {every}.\n"),
        MonitorState::Incomplete => "It is not certain that this computer is measured.\n".into(),
        MonitorState::Foreign => "Fleet does not measure this computer by itself.\n".into(),
        MonitorState::Unknown => "Nobody can tell whether this computer is measured.\n".into(),
    };
    if let Some(problem) = &monitor.problem {
        let _ = writeln!(text, "{}", sentence(problem));
    }
    if monitor.state == MonitorState::On && monitor.needs_login == Some(true) {
        text += "Only while you are logged in, and not while it sleeps.\n";
    }
    if let Some(program) = &monitor.program {
        let _ = writeln!(text, "Program: {program}");
    }
    if let Some(last) = monitor.last_ms {
        let when = ago(monitor.now_ms.checked_sub(last));
        let _ = writeln!(text, "Last measurement: {when}");
    }
    text
}
