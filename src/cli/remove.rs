use std::env::var_os;

use fleet::failure::Failure;
use fleet::store::{Store, state_root};
use fleet::sync::{Wish, sync};
use lexopt::{Arg, ValueExt as _};

use super::sync::{Did, alone, reply, started};
use super::{Reply, config, once, usage};

/// `fleet remove`. Takes one skill off all computers without a question, after the
/// owner took it out of the configuration.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Failure> {
    let (mut target, mut skill, mut option) = (None, None, None);
    let mut is_dry_run = false;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => {
                let value = args.value().map_err(usage)?;
                once(&mut target, "--target", value.parse().map_err(usage)?)?;
            }
            Arg::Long("dry-run") => is_dry_run = true,
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            Arg::Value(name) if skill.is_none() => {
                skill = Some(name.parse().map_err(usage)?);
            }
            other => return Err(usage(other.unexpected()).into()),
        }
    }
    let Some(skill) = &skill else {
        return Err(usage("expected 'fleet remove PUBLISHER/NAME'").into());
    };
    let root = state_root(|name| var_os(name))?;
    let store = Store::open(&root)?;
    let _alone = alone(&store)?;
    let checked = config::load(option)?;
    let Some(desired) = &checked.desired else {
        return Ok(config::reply(&checked)?);
    };
    let wish = Wish {
        only: target.as_ref(),
        remove: Some(skill),
        is_dry_run,
        ..Wish::default()
    };
    let sources = checked.folder.to_string_lossy();
    let removed = sync(&root, &store, desired, &sources, wish, &started)?;
    reply(&removed, Did::Remove)
}
