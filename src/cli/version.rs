use fleet::error::Error;
use fleet::version::ProgramVersion;

use super::{Reply, no_more};

pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    no_more(args)?;
    let version = ProgramVersion::current();
    let text = format!(
        "fleet {} (protocol {}, {})\n",
        version.program, version.protocol, version.platform
    );
    Reply::new(&version, text)
}
