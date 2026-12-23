use fleet::error::Error;
use fleet::model::Wish;
use lexopt::{Arg, ValueExt as _};

use super::look::Place;
use super::operate::carry_out;
use super::{Reply, usage};

const EXPECTED: &str = "expected 'fleet services stop NAME...'";

/// `fleet services stop`.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    match args.next().map_err(usage)? {
        Some(Arg::Value(action)) if action == "stop" => {}
        _ => return Err(usage(EXPECTED)),
    }
    let (mut place, mut is_dry_run, mut containers) = (Place::default(), false, Vec::new());
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Long("dry-run") => is_dry_run = true,
            Arg::Value(name) => containers.push(name.string().map_err(usage)?),
            other => return Err(usage(other.unexpected())),
        }
    }
    if containers.is_empty() {
        return Err(usage(EXPECTED));
    }
    carry_out(
        place,
        &Wish::StopContainers { containers },
        is_dry_run,
        json,
    )
}
