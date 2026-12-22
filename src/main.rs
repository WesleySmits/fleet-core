use std::io::Write;
use std::process::ExitCode;

const USAGE: &str = "\
Usage: fleet <command> [--json]

Commands:
  version    Show the program version, protocol version and platform
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    match args.as_slice() {
        ["version"] => print(&version_text()),
        ["version", "--json"] => print(&version_json()),
        ["help" | "--help" | "-h"] => print(USAGE),
        _ => {
            let _ = write!(std::io::stderr(), "{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Reports a failed write instead of panicking, so a closed pipe stays quiet.
fn print(text: &str) -> ExitCode {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

const PROGRAM: &str = env!("CARGO_PKG_VERSION");
const PROTOCOL: u32 = 1;

fn platform() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-arm64"
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64"
    } else {
        "unsupported"
    }
}

fn version_text() -> String {
    format!("fleet {PROGRAM} (protocol {PROTOCOL}, {})\n", platform())
}

fn version_json() -> String {
    format!(
        "{{\"schema\":\"fleet.version\",\"version\":{{\"major\":1,\"minor\":0}},\"data\":{{\"program\":\"{PROGRAM}\",\"protocol\":{PROTOCOL},\"platform\":\"{}\"}}}}\n",
        platform()
    )
}
