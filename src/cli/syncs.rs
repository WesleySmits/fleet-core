use std::env::var_os;
use std::fmt::Write as _;

use fleet::error::Error;
use fleet::measure::clock;
use fleet::store::{Store, state_root};
use fleet::sync::Outcome;
use fleet::syncs::{Syncs, syncs};

use super::{Reply, no_more, status, sync};

/// `fleet syncs`. Reads only, asks no other computer, and makes nothing.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    no_more(args)?;
    let root = state_root(|name| var_os(name))?;
    let all = match Store::open_existing(&root)? {
        Some(store) => syncs(&store, clock())?,
        None => Syncs {
            now_ms: clock(),
            syncs: Vec::new(),
            omitted: 0,
        },
    };
    let mut text = String::new();
    for one in &all.syncs {
        let age = one.at_ms.and_then(|at| all.now_ms.checked_sub(at));
        let _ = write!(text, "{}  {}", sync::short(&one.id), status::ago(age));
        if let Some(e) = &one.error {
            let _ = write!(text, ", {}: {e}", e.code);
        }
        if let Some(id) = &one.undone_by {
            let _ = write!(text, ", undo started with {}", sync::short(id));
        }
        text.push('\n');
        for run in &one.runs {
            let word = run.did.map_or("unknown", |did| did.word());
            let (skill, product, target) = (&run.skill, &run.product, &run.target);
            let undo = run.undo.as_ref().map_or("", |undo| match undo.outcome {
                Outcome::Changed => ", undone",
                Outcome::Conflict => ", undone for a part",
                Outcome::Refused => ", not undone",
                _ => ", nobody here knows if it was undone",
            });
            let _ = writeln!(text, "  {word}: {skill} for {product} on {target}{undo}");
        }
    }
    if all.omitted > 0 {
        let _ = writeln!(text, "and {} older", all.omitted);
    }
    if all.syncs.is_empty() {
        text += "There was no sync yet.\n";
    }
    Reply::new(&all, text)
}
