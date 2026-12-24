//! What `fleet plan` and `fleet explain` have in common: a question about one
//! skill on one target, and the configuration that it is about.

use std::env::var_os;
use std::path::Path;

use fleet::config::Checked;
use fleet::error::{Error, quoted};
use fleet::model::{Desired, Package, PackageName};
use fleet::plan::Ask;
use fleet::store::state_root;
use lexopt::{Arg, Parser, ValueExt as _};

use super::{Reply, config, once, usage};

/// `expected` shows the command for when the target or skill is missing.
/// `by_position` tells whether these two are given without `--target` and
/// `--select`.
pub fn run(
    mut args: Parser,
    by_position: bool,
    expected: &str,
    answer: impl FnOnce(&Path, &Checked, &Desired, Ask) -> Result<Reply, Error>,
) -> Result<Reply, Error> {
    let (mut target, mut select, mut product, mut option) = (None, None, None, None);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") if !by_position => {
                let value = args.value().map_err(usage)?;
                once(&mut target, "--target", value.parse().map_err(usage)?)?;
            }
            Arg::Long("select") if !by_position => {
                let value = args.value().map_err(usage)?;
                let value = value.parse_with(skill).map_err(usage)?;
                once(&mut select, "--select", value)?;
            }
            Arg::Long("product") => {
                let value = args.value().map_err(usage)?;
                once(&mut product, "--product", value.parse().map_err(usage)?)?;
            }
            Arg::Long("config") => once(&mut option, "--config", args.value().map_err(usage)?)?,
            Arg::Value(id) if by_position && target.is_none() => {
                target = Some(id.parse().map_err(usage)?);
            }
            Arg::Value(name) if by_position && select.is_none() => {
                select = Some(name.parse_with(skill).map_err(usage)?);
            }
            other => return Err(usage(other.unexpected())),
        }
    }
    let (Some(target), Some(skill)) = (target, select) else {
        return Err(usage(format!("expected '{expected}'")));
    };
    let checked = config::load(option)?;
    let Some(desired) = &checked.desired else {
        return config::reply(&checked);
    };
    let ask = Ask {
        target,
        product,
        skill,
        take_over: false,
        same: false,
        remove: false,
    };
    let mut reply = answer(&state_root(|name| var_os(name))?, &checked, desired, ask)?;
    let used = quoted(&checked.report.config);
    reply
        .text
        .insert_str(0, &format!("Configuration: {used}\n"));
    Ok(reply)
}

/// Reads `skill:publisher/name`.
fn skill(text: &str) -> Result<PackageName, Error> {
    let name = text.strip_prefix("skill:").map(str::parse);
    name.and_then(Result::ok)
        .ok_or_else(|| usage("expected a skill like skill:publisher/name"))
}

/// Two packages can have the same version and different files, or the reverse.
/// The version is free text, so it comes last.
pub fn package(package: &Package) -> String {
    let tree = &package.tree.hex()[..12];
    let version = quoted(&package.version);
    format!("{}, tree {tree}, version {version}", package.name)
}
