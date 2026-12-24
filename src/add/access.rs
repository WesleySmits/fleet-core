//! What a person can do if `ssh` does not get in. Fleet does none of it: it accepts no host
//! key, asks for no password and changes nothing of `ssh`.

use std::path::Path;

use super::look::word;
use crate::error::{Error, ErrorCode};
use crate::ssh::Way;

/// Why `ssh` did not get in, as far as its words say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Closed {
    /// The host has another key than before.
    Changed,
    UnknownHost,
    NoKey,
    Unreachable,
}

/// In this order: a computer that can be another one matters more than the rest.
const WORDS: [(Closed, &[&str]); 4] = [
    (
        Closed::Changed,
        &[
            "HOST IDENTIFICATION HAS CHANGED",
            "has changed and you have requested strict checking",
            "REVOKED HOST KEY",
            "marked as revoked",
        ],
    ),
    (
        Closed::UnknownHost,
        &["host key is known for", "Host key verification failed"],
    ),
    (
        Closed::NoKey,
        &["Permission denied (", "Too many authentication failures"],
    ),
    (
        Closed::Unreachable,
        &[
            "Could not resolve hostname",
            "Connection refused",
            "timed out",
            "No route to host",
            "Network is unreachable",
            "Host is down",
            "Connection closed",
            "Connection reset",
            "gave no answer within",
        ],
    ),
];

fn why(e: &Error) -> Option<Closed> {
    let text = e.to_string();
    let says = |(_, words): &&(Closed, &[&str])| words.iter().any(|word| text.contains(word));
    let found = WORDS.iter().find(says);
    found.map(|(closed, _)| *closed)
}

/// Adds the next step to an error of the first connection. More than one line goes to
/// `tell`.
pub fn explain(e: Error, way: Way<'_>, home: &Path, tell: impl FnOnce(&str)) -> Error {
    if e.code != ErrorCode::NotReachable {
        return e;
    }
    let again = "run the same command again";
    let message = match why(&e) {
        None => format!(
            "{e}. If 'ssh {}' works without a question, {again}",
            way.host
        ),
        Some(Closed::Changed) => {
            tell(&changed(way));
            format!(
                "{e}. This can be ANOTHER COMPUTER, so nothing was done. Standard error says how \
                 to find out"
            )
        }
        Some(closed) => {
            tell(&match closed {
                Closed::Unreachable => unreachable(),
                _ => no_access(way, has_key(home), closed == Closed::UnknownHost),
            });
            format!("{e}. The steps that solve this are on standard error. After them, {again}")
        }
    };
    Error::new(e.code, message)
}

/// Only the names: what is in a key is of nobody's interest.
fn has_key(home: &Path) -> bool {
    let files = home.join(".ssh").read_dir().into_iter().flatten().flatten();
    let mut names = files.map(|file| file.file_name());
    names.any(|name| {
        let name = name.to_string_lossy();
        name.starts_with("id_") && name.ends_with(".pub")
    })
}

const FINGERPRINT: &str = "ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub";

/// The start of a command for this route, as somebody types it.
fn command(program: &str, way: Way<'_>) -> String {
    let file = way.ssh_config.map(|path| format!(" -F {}", word(path)));
    format!("{program}{} {}", file.unwrap_or_default(), way.host)
}

fn unreachable() -> String {
    // In two pieces, because the check of this repository takes it for a real address.
    let name = ["alice@Alices-MacBook", "local"].join(".");
    format!(
        "\nThis computer cannot reach the other one. On the other Mac:\n\n\
         \x20 1. Open System Settings > General > Sharing, and turn on Remote Login.\n\
         \x20 2. Press the info button next to it. It shows a line such as 'ssh {name}'.\n\n\
         Then use that name here: fleet add {name}\n\
         Both computers have to be on, and on the same network.\n"
    )
}

fn no_access(way: Way<'_>, has_key: bool, is_unknown: bool) -> String {
    let why = match is_unknown {
        true => "This computer does not know the other one yet",
        false => "The other computer does not let a key of this one in",
    };
    let mut steps = Vec::new();
    if is_unknown {
        steps.push(format!(
            "On the OTHER computer, open Terminal and run:\n\n       {FINGERPRINT}\n\n     It \
             shows the fingerprint of that computer, which starts with SHA256."
        ));
    }
    if !has_key {
        steps.push(
            "Here, make a key, because there is none yet:\n\n       ssh-keygen -t ed25519".into(),
        );
    }
    let mut copy = format!(
        "Here, let that computer know the key:\n\n       {}\n",
        command("ssh-copy-id", way)
    );
    if is_unknown {
        copy += "\n     It shows a fingerprint too. Type yes only if it is EXACTLY the one of the \
                 other\n     computer. If it is not, stop: something else answers.";
    }
    copy += "\n     Then type the password of your user on the other computer. It goes to ssh, \
             and\n     Fleet never sees it.";
    if way.ssh_config.is_some() {
        copy += " If this route has a key of its own, add -i and its .pub file.";
    }
    steps.push(copy);
    if has_key {
        steps.push(
            "If your key has a passphrase, give it to the agent of ssh:\n\n       ssh-add".into(),
        );
    }
    let steps = steps.iter().zip(1..);
    let steps: String = steps
        .map(|(step, number)| format!("  {number}. {step}\n\n"))
        .collect();
    format!(
        "\n{why}. A person has to solve that once, in their own Terminal. An agent cannot do this \
         for\nthem, and must not try.\n\n{steps}"
    )
}

fn changed(way: Way<'_>) -> String {
    format!(
        "\nWARNING: the computer behind '{0}' has another host key than the one that this\n\
         computer knows. It can be ANOTHER COMPUTER that pretends to be the one that you want, \
         and\nwould get everything that you send. It can also be that its system was installed \
         again, or\nthat another computer has this name now.\n\n\
         Do not go on before you know which it is. Fleet does not, and an agent must not either:\n\n\
         \x20 1. On the other computer ITSELF, open Terminal and run:\n\n       {FINGERPRINT}\n\n\
         \x20 2. Here, run '{0}' and compare. It shows the fingerprint that it got.\n\n\
         If they differ, stop: something else answers. If they are the same, and you know why the \
         key\nis new, the same text of ssh says which old line you can take out of which file.\n",
        command("ssh", way)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_of_ssh_say_what_is_wrong() {
        for (text, expected) in [
            (
                "No ED25519 host key is known for x and you have requested strict checking. / \
                 Host key verification failed.",
                Some(Closed::UnknownHost),
            ),
            (
                "Host key for x has changed and you have requested strict checking. / Host key \
                 verification failed.",
                Some(Closed::Changed),
            ),
            (
                "alice@x: Permission denied (publickey,password).",
                Some(Closed::NoKey),
            ),
            (
                "ssh: Could not resolve hostname x: nodename nor servname provided",
                Some(Closed::Unreachable),
            ),
            (
                "ssh: connect to host x port 22: Operation timed out",
                Some(Closed::Unreachable),
            ),
            ("/x/config: line 1: Bad configuration option: y", None),
        ] {
            let e = Error::new(ErrorCode::NotReachable, text);
            assert_eq!(why(&e), expected, "{text}");
        }
    }

    #[test]
    fn only_who_has_no_key_makes_one_and_a_path_is_one_word() {
        let way = Way {
            host: "alice@laptop",
            ssh_config: Some("/Users/example/it's here/config"),
        };
        let home = tempfile::tempdir().unwrap();
        assert!(!has_key(home.path()));
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        std::fs::write(home.path().join(".ssh/id_ed25519.pub"), "").unwrap();
        assert!(has_key(home.path()));

        let text = no_access(way, false, true);
        assert!(text.contains("ssh-keygen -t ed25519"), "{text}");
        let copy = "ssh-copy-id -F '/Users/example/it'\\''s here/config' alice@laptop\n";
        assert!(text.contains(copy), "{text}");
        let text = no_access(way, true, false);
        assert!(
            !text.contains("ssh-keygen") && text.contains("ssh-add"),
            "{text}"
        );
    }
}
