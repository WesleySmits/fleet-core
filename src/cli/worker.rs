use std::env::var_os;
use std::io::{stdin, stdout};
use std::path::Path;

use fleet::error::Error;
use fleet::look::Here;
use fleet::measure::{clock, this_computer};
use fleet::store::state_root;
use fleet::worker::serve;

use super::{no_more, usage};

/// `fleet worker`. Standard output belongs to the conversation, so this command
/// has no reply to print, and its errors only go to standard error.
pub fn run(args: lexopt::Parser, json: bool) -> Result<(), Error> {
    if json {
        return Err(usage("the worker has no --json, its answers are documents"));
    }
    no_more(args)?;
    let root = state_root(|name| var_os(name))?;
    let home = var_os("HOME");
    let here = Here {
        root: &root,
        home: home.as_deref().map(Path::new),
        clock,
        places: None,
    };
    let measure = || this_computer(here.home);
    serve(stdin().lock(), stdout().lock(), &here, measure)
}
