use std::env::var_os;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use fleet::error::{Error, ErrorCode};
use fleet::failure::{Began, Failure};
use fleet::measure::clock;
use fleet::monitor::{self, Job, Monitor, MonitorOutcome, MonitorState};
use fleet::store::{Store, state_root};
use lexopt::Arg;

use super::status::{ago, measure, sentence};
use super::{Reply, no_more, usage};

/// `fleet monitor` tells whether the system measures this computer by itself. `once` is
/// what the system then starts.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Failure> {
    let action = match args.next().map_err(usage)? {
        None => None,
        Some(Arg::Value(action)) => Some(action),
        Some(other) => return Err(usage(other.unexpected()).into()),
    };
    no_more(args)?;
    let root = state_root(|name| var_os(name))?;
    match action.as_ref().map(|action| action.to_str()) {
        None => {}
        Some(Some("start")) => {
            // What the system starts has to be able to use it.
            Store::open(&root)?;
            let (home, job) = (home()?, job(&root)?);
            monitor::start(&home, &job)?;
            return tell(&root).map_err(changing);
        }
        Some(Some("stop")) => {
            monitor::stop(&home()?)?;
            return tell(&root).map_err(changing);
        }
        Some(Some("once")) => return once(&Store::open(&root)?).map_err(Failure::told),
        Some(_) => return Err(usage("expected 'fleet monitor [start|stop|once]'").into()),
    }
    tell(&root).map_err(Failure::told)
}

/// After starting or stopping, which do only what is still to be done.
fn changing(error: Error) -> Failure {
    Failure::resumable(error, Began::Unknown)
}

fn tell(root: &Path) -> Result<Reply, Error> {
    let monitor = monitor::state(Store::open_existing(root)?.as_ref(), &home()?, clock)?;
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
fn job(root: &Path) -> Result<Job, Error> {
    let program = std::env::current_exe().map_err(|e| {
        let message = format!("cannot tell where this program is: {e}");
        Error::new(ErrorCode::Internal, message)
    })?;
    Ok(Job {
        program,
        root: root.to_owned(),
    })
}

fn once(store: &Store) -> Result<Reply, Error> {
    let run = monitor::once(store, measure, clock, monitor::asleep())?;
    let text = match run.outcome {
        MonitorOutcome::Measured => "This computer was measured.\n",
        MonitorOutcome::Recent => "This computer was measured just before, so not again.\n",
        MonitorOutcome::Slept => "This computer slept in the meantime, so nothing was stored.\n",
    }
    .to_owned();
    if let Some(error) = &run.history_error {
        // The system keeps this one, and not what is normal.
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr(),
            format_args!("{}\n", sentence(error)),
        );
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
