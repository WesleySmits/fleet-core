use std::process::{Command, Output};

/// Runs the real program with an empty environment, so nothing it needs can
/// come from an interpreter, a package manager or the user's shell.
fn fleet(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fleet"))
        .args(args)
        .env_clear()
        .current_dir("/")
        .output()
        .expect("fleet starts")
}

const PLATFORM: &str = if cfg!(target_os = "macos") {
    "macos-arm64"
} else {
    "linux-x86_64"
};

#[test]
fn version_names_program_protocol_and_platform() {
    let out = fleet(&["version"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "fleet {} (protocol 1, {PLATFORM})\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn version_json_carries_a_schema_version() {
    let out = fleet(&["version", "--json"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "{{\"schema\":\"fleet.version\",\"version\":{{\"major\":1,\"minor\":0}},\"data\":{{\"program\":\"{}\",\"protocol\":1,\"platform\":\"{PLATFORM}\"}}}}\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn help_goes_to_standard_output() {
    let out = fleet(&["help"]);
    assert!(out.status.success());
    assert!(out.stdout.starts_with(b"Usage: fleet"));
}

#[test]
fn unknown_input_is_a_usage_error() {
    for args in [&["nonsense"][..], &["version", "extra"], &[]] {
        let out = fleet(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());
    }
}
