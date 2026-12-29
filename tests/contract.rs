use std::io::Read;

use std::collections::BTreeSet;

use fleet::contract::{
    MAX_MESSAGE_BYTES, MAX_VALUES, Message, Version, decode, digest, encode, read,
};
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::model::{Action, Actor, ActorKind, Digest, Grant, InstanceId, RunId, Target};
use fleet::version::ProgramVersion;
use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample {
    zeta: u64,
    alpha: String,
    tags: Vec<String>,
}

impl Message for Sample {
    const SCHEMA: &'static str = "test.sample";
}

fn sample() -> Sample {
    Sample {
        zeta: u64::MAX,
        alpha: "é\"\n".into(),
        tags: vec!["b".into(), "a".into()],
    }
}

fn refusal(text: &str) -> ErrorCode {
    decode::<Sample>(text.as_bytes()).unwrap_err().code
}

const GOOD: &str = r#"{"schema":"test.sample","version":{"major":1,"minor":0},"data":{"zeta":1,"alpha":"","tags":[]}}"#;

#[test]
fn documents_survive_a_round_trip() {
    let bytes = encode(&sample()).unwrap();
    assert_eq!(decode::<Sample>(&bytes).unwrap(), sample());
}

/// Hashes depend on these exact bytes. A crate feature that keeps insertion
/// order instead of sorting keys would break them silently.
#[test]
fn encoding_is_canonical() {
    assert_eq!(
        String::from_utf8(encode(&sample()).unwrap()).unwrap(),
        r#"{"data":{"alpha":"é\"\n","tags":["b","a"],"zeta":18446744073709551615},"schema":"test.sample","version":{"major":1,"minor":0}}"#
    );
    assert_eq!(
        digest(&sample()).unwrap(),
        Digest::of(
            r#"{"data":{"alpha":"é\"\n","tags":["b","a"],"zeta":18446744073709551615},"major":1,"schema":"test.sample"}"#
                .as_bytes()
        )
    );
}

#[test]
fn an_unknown_major_version_is_refused_whatever_the_data_looks_like() {
    let newer = r#"{"schema":"test.sample","version":{"major":2,"minor":0},"data":["new shape"]}"#;
    assert_eq!(refusal(newer), ErrorCode::UnsupportedVersion);
    assert_eq!(
        refusal(&GOOD.replace(r#""major":1"#, r#""major":0"#)),
        ErrorCode::UnsupportedVersion
    );
}

#[test]
fn a_newer_minor_version_is_read_when_it_adds_nothing_unknown() {
    let newer = GOOD.replace(r#""minor":0"#, r#""minor":7"#);
    assert!(decode::<Sample>(newer.as_bytes()).is_ok());

    let more = newer.replace(r#""zeta":1"#, r#""zeta":1,"new":1"#);
    assert_eq!(refusal(&more), ErrorCode::UnsupportedVersion);
}

#[test]
fn a_repeated_key_is_refused_at_every_level_and_in_every_spelling() {
    for (from, to) in [
        (r#""zeta":1"#, r#""zeta":1,"zeta":1"#),
        (r#""zeta":1"#, r#""zeta":1,"\u007aeta":2"#),
        (r#""major":1"#, r#""major":1,"major":1"#),
        (r#""data":"#, r#""data":{},"data":"#),
        (r#""tags":[]"#, r#""tags":[{"a":1,"a":2}]"#),
    ] {
        let text = GOOD.replace(from, to);
        assert_ne!(text, GOOD);
        assert_eq!(refusal(&text), ErrorCode::DuplicateKey, "{text}");
    }
}

#[test]
fn anything_else_unexpected_is_refused() {
    let deep = "[".repeat(100_000);
    for (from, to) in [
        (r#""zeta":1"#, r#""zeta":1,"extra":1"#),
        (r#""data":"#, r#""extra":1,"data":"#),
        (r#""minor":0"#, r#""minor":0,"patch":0"#),
        (r#""zeta":1"#, r#""zeta":1.0"#),
        (r#""zeta":1"#, r#""zeta":-1"#),
        (r#""zeta":1,"#, ""),
        (r#""tags":[]"#, &format!(r#""tags":{deep}"#)),
        ("}}", "}} trailing"),
        ("}}", "}"),
        (GOOD, "[]"),
        (GOOD, ""),
    ] {
        let text = GOOD.replace(from, to);
        assert_ne!(text, GOOD);
        assert_eq!(refusal(&text), ErrorCode::InvalidMessage, "{to:.40}");
    }
    assert_eq!(
        refusal(&GOOD.replace("test.sample", "test.other")),
        ErrorCode::UnexpectedSchema
    );
}

#[test]
fn size_is_checked_before_content_and_while_reading() {
    let fitting = GOOD.to_owned() + &" ".repeat(MAX_MESSAGE_BYTES - GOOD.len());
    assert!(decode::<Sample>(fitting.as_bytes()).is_ok());
    assert_eq!(refusal(&(fitting + " ")), ErrorCode::MessageTooLarge);

    // An endless stream must be cut off, not collected.
    let mut long = std::io::repeat(b' ').take(100 * MAX_MESSAGE_BYTES as u64);
    let error = read::<Sample>(long.by_ref()).unwrap_err();
    assert_eq!(error.code, ErrorCode::MessageTooLarge);
    assert_eq!(long.limit(), 99 * MAX_MESSAGE_BYTES as u64 - 1);
}

#[test]
fn a_document_that_no_reader_accepts_is_not_written_either() {
    let huge = Sample {
        alpha: "x".repeat(MAX_MESSAGE_BYTES),
        ..sample()
    };
    assert_eq!(encode(&huge).unwrap_err().code, ErrorCode::Internal);
    let many = Sample {
        tags: vec![String::new(); MAX_VALUES],
        ..sample()
    };
    assert_eq!(encode(&many).unwrap_err().code, ErrorCode::Internal);
}

#[test]
fn the_number_of_values_is_limited() {
    let many = |count| GOOD.replace("[]", &format!("[{}]", vec![r#""""#; count].join(",")));
    // Everything around the list counts as well: 9 values in this document.
    assert!(decode::<Sample>(many(MAX_VALUES - 9).as_bytes()).is_ok());
    assert_eq!(refusal(&many(MAX_VALUES - 8)), ErrorCode::InvalidMessage);
}

/// The most sensitive document. Each of these is something serde accepts.
#[test]
fn a_grant_has_exactly_one_spelling() {
    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    #[serde(transparent)]
    struct Envelope(Grant);
    impl Message for Envelope {
        const SCHEMA: &'static str = "test.grant";
    }
    let alice = Actor {
        kind: ActorKind::Human,
        id: "alice".parse().unwrap(),
    };
    let grant = Envelope(Grant {
        run: RunId::from_random([7; 16]),
        plan: Digest::of(b"plan"),
        owner: "alice".parse().unwrap(),
        target: Target {
            id: "desk".parse().unwrap(),
            instance: InstanceId::from_random([8; 16]),
        },
        actions: BTreeSet::from([Action::Apply]),
        granted_to: alice.clone(),
        granted_by: alice,
        granted_at_ms: 1,
        expires_at_ms: 2,
    });
    let good = String::from_utf8(encode(&grant).unwrap()).unwrap();
    assert_eq!(decode::<Envelope>(good.as_bytes()).unwrap(), grant);

    for (from, to) in [
        (r#""id":"desk""#, r#""id":"../desk""#),
        (r#""kind":"human""#, r#""kind":"root""#),
        (r#""kind":"human""#, r#""kind":"human","admin":true"#),
        (r#""id":"desk""#, r#""id":"desk","port":22"#),
        (r#""actions":"#, r#""force":true,"actions":"#),
        (r#"["apply"]"#, r#"["apply","apply"]"#),
        (r#"["apply"]"#, r#"[{"apply":null}]"#),
        (r#"{"id":"alice","kind":"human"}"#, r#"["human","alice"]"#),
        (r#"{"major":1,"minor":0}"#, "[1,0]"),
    ] {
        let text = good.replacen(from, to, 1);
        assert_ne!(text, good, "{from}");
        let error = decode::<Envelope>(text.as_bytes()).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidMessage, "{to}");
    }
}

#[test]
fn a_new_minor_version_does_not_change_identities() {
    #[derive(Serialize, Deserialize)]
    #[serde(transparent)]
    struct Newer(Sample);
    impl Message for Newer {
        const SCHEMA: &'static str = Sample::SCHEMA;
        const VERSION: Version = Version { major: 1, minor: 1 };
    }
    assert_eq!(digest(&Newer(sample())), digest(&sample()));
}

/// The published names. A change here breaks programs that read Fleet's output.
#[test]
fn codes_and_schemas_are_stable() {
    let error = Failure::from(Error::new(ErrorCode::ForeignOwner, "no"));
    assert_eq!(
        String::from_utf8(encode(&error).unwrap()).unwrap(),
        r#"{"data":{"action":{"began":"no","can_repeat":true},"code":"foreign-owner","message":"no"},"schema":"fleet.error","version":{"major":1,"minor":2}}"#
    );
    assert_eq!(ProgramVersion::SCHEMA, "fleet.version");
}
