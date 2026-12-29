use std::env::var_os;
use std::fmt::Write as _;

use fleet::error::Error;
use fleet::measure::clock;
use fleet::operations::{Operations, State, operations};
use fleet::store::{Store, state_root};

use super::{Reply, no_more, operate, status};

/// `fleet operations`. Reads only, asks no other computer, and makes nothing.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    no_more(args)?;
    let root = state_root(|name| var_os(name))?;
    let all = match Store::open_existing(&root)? {
        Some(store) => operations(&store, clock())?,
        None => Operations {
            now_ms: clock(),
            operations: Vec::new(),
            older: Vec::new(),
            omitted: 0,
        },
    };
    Reply::new(&all, shown(&all))
}

fn shown(all: &Operations) -> String {
    let mut text = String::new();
    for one in &all.operations {
        let _ = write!(text, "{}", one.run);
        if let Some(at) = one.at_ms {
            let _ = write!(text, "  {}", status::ago(all.now_ms.checked_sub(at)));
        }
        if let Some(target) = &one.target {
            let _ = write!(text, " on {target}");
        }
        text += match one.state {
            State::Unfinished => ": it still goes on, or it was stopped\n",
            State::Unknown => ": nobody could tell how it ended\n",
            State::NoAnswer => ": this computer did not hear how it ended\n",
            State::Unreadable => ": what is stored about it cannot be used\n",
        };
        if let Some(e) = &one.error {
            let _ = writeln!(text, "  {}: {e}", e.code);
        }
        for step in &one.steps {
            let _ = write!(text, "  {}", operate::name(&step.task));
            if let Some(state) = step.state {
                let _ = write!(text, ": {}", operate::told(state));
            }
            text.push('\n');
        }
        if one.omitted_steps > 0 {
            let _ = writeln!(text, "  and {} more", one.omitted_steps);
        }
    }
    if !all.older.is_empty() {
        text += "These were sent to another computer, and nothing is stored here about how they \
                 ended. Mostly an older Fleet sent them:\n";
        for run in &all.older {
            let _ = writeln!(text, "  {run}");
        }
    }
    if all.omitted > 0 {
        let _ = writeln!(text, "and {} more", all.omitted);
    }
    if text.is_empty() {
        return "Of every operation it is known how it ended.\n".into();
    }
    text + "\n'fleet reconcile ID' finds out how one ended. It does nothing again.\n"
}
