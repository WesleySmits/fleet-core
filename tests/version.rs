use std::process::{Command, Output};

use fleet::contract::decode;
use fleet::error::ErrorCode;
use fleet::failure::Failure;
use fleet::version::ProgramVersion;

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

#[test]
fn version_names_program_protocol_and_platform() {
    let platform = if cfg!(target_os = "macos") {
        "macos-arm64"
    } else {
        "linux-x86_64"
    };
    let out = fleet(&["version"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "fleet {} (protocol 1, {platform})\n",
            env!("CARGO_PKG_VERSION")
        )
    );
}

#[test]
fn version_json_is_one_document_of_the_contract() {
    for args in [["version", "--json"], ["--json", "version"]] {
        let out = fleet(&args);
        assert!(out.status.success());
        assert_eq!(
            decode::<ProgramVersion>(&out.stdout).unwrap(),
            ProgramVersion::current()
        );
    }
}

#[test]
fn wrong_input_is_a_usage_error_in_text_and_in_json() {
    for args in [
        &["nonsense"][..],
        &["version", "extra"],
        &["version", "--extra"],
    ] {
        let out = fleet(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty());
        assert!(!out.stderr.is_empty());

        let out = fleet(&[args, &["--json"]].concat());
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stderr.is_empty());
        assert_eq!(
            decode::<Failure>(&out.stdout).unwrap().error.code,
            ErrorCode::Usage
        );
    }
}

#[test]
fn help_lists_every_command_in_text_and_in_json() {
    for args in [&[][..], &["help"], &["--json"], &["help", "--json"]] {
        let out = fleet(args);
        assert!(out.status.success(), "{args:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("version"));
        assert_eq!(
            text.contains(r#""schema":"fleet.help""#),
            args.contains(&"--json")
        );
    }
}

#[test]
fn help_after_any_command_does_nothing_else() {
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_fleet"));
        command.env_clear().env("HOME", home.path()).args(args);
        command.output().unwrap()
    };
    let help = run(&["help"]);
    let json = run(&["help", "--json"]);
    for args in [
        &["--help"][..],
        &["-h"],
        &["share", "--help"],
        &["share", "--yes", "wrong", "-h", "--nonsense"],
        &["sync", "-h", "--take-over"],
        &["pair", "revoke", "--help"],
        &["worker", "--help"],
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(0), "{args:?}");
        assert_eq!((out.stdout, out.stderr), (help.stdout.clone(), Vec::new()));
        let out = run(&[args, &["--json"]].concat());
        assert_eq!(
            (out.status.code(), out.stdout),
            (Some(0), json.stdout.clone())
        );
    }
    // After two dashes it is a name.
    assert_eq!(run(&["version", "--", "--help"]).status.code(), Some(2));
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
fn a_huge_wrong_argument_still_gives_a_document() {
    // Linux allows no argument over 128 KiB.
    let out = fleet(&["\u{1b}".repeat(100_000).as_str(), "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.len() < 10_000 && out.stderr.len() < 10_000);
    assert_eq!(
        decode::<Failure>(&out.stdout).unwrap().error.code,
        ErrorCode::Usage
    );
}

#[test]
fn json_after_two_dashes_is_an_ordinary_argument() {
    let out = fleet(&["version", "--", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}

/// It has to find this text in what is there already, and otherwise does not replace it.
#[test]
fn install_sh_can_tell_this_program_from_others_named_fleet() {
    let script = include_str!("../install.sh");
    let (_, rest) = script.split_once("grep -aqF '").unwrap();
    let (mark, _) = rest.split_once('\'').unwrap();
    let program = std::fs::read(env!("CARGO_BIN_EXE_fleet")).unwrap();
    assert!(
        program
            .windows(mark.len())
            .any(|part| part == mark.as_bytes())
    );
}
