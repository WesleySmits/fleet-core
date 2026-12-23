//! The JSON that Fleet prints, stores and exchanges.
//!
//! Every document is `{"schema", "version", "data"}`. Reading is strict: size,
//! duplicate keys, schema, major version and unknown fields are all checked
//! before any value reaches a decision.

use std::cell::Cell;
use std::fmt;
use std::io::Read;

use serde::de::{DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};

use crate::error::{Error, ErrorCode};
use crate::model::Digest;

/// The largest document Fleet reads.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// The most values in one document. A tiny value costs far more memory than
/// its text, so the size limit alone does not bound memory use.
pub const MAX_VALUES: usize = 50_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    /// Changes when an existing reader would misunderstand the document.
    pub major: u32,
    /// Changes when a field is added.
    pub minor: u32,
}

/// A document with a schema of its own. Implementations use
/// `#[serde(deny_unknown_fields)]`, contain no floating point numbers, and write
/// an empty `Option` as `null`, because only what Fleet itself writes is read.
pub trait Message: Serialize + DeserializeOwned {
    const SCHEMA: &'static str;
    const VERSION: Version = Version { major: 1, minor: 0 };
}

impl Message for Error {
    const SCHEMA: &'static str = "fleet.error";
    /// 1.1: `not-installed` and `timed-out`.
    const VERSION: Version = Version { major: 1, minor: 1 };
}

/// Writes one document as a single line without the line ending. The same value
/// always gives the same bytes: keys are sorted and there is no optional space.
pub fn encode<T: Message>(data: &T) -> Result<Vec<u8>, Error> {
    let bytes = write(json!({
        "schema": T::SCHEMA,
        "version": to_value(&T::VERSION)?,
        "data": to_value(data)?,
    }))?;
    // Our own output is at fault here, not something the caller sent.
    if bytes.len() > MAX_MESSAGE_BYTES || parse_strict(&bytes).is_err() {
        return Err(Error::new(
            ErrorCode::Internal,
            format!("a {} document became too large to read back", T::SCHEMA),
        ));
    }
    Ok(bytes)
}

/// The identity of a value within its schema. The minor version is left out, so
/// a new Fleet release does not give unchanged content another identity.
pub fn digest<T: Message>(data: &T) -> Result<Digest, Error> {
    write(json!({
        "schema": T::SCHEMA,
        "major": T::VERSION.major,
        "data": to_value(data)?,
    }))
    .map(|bytes| Digest::of(&bytes))
}

fn to_value<T: Serialize>(data: &T) -> Result<Value, Error> {
    serde_json::to_value(data).map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))
}

fn write(document: Value) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(&document).map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))
}

/// Reads at most one document and never buffers more than the limit.
pub fn read<T: Message>(input: impl Read) -> Result<T, Error> {
    let mut bytes = Vec::new();
    input
        .take(MAX_MESSAGE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| Error::new(ErrorCode::Internal, e.to_string()))?;
    decode(&bytes)
}

pub fn decode<T: Message>(bytes: &[u8]) -> Result<T, Error> {
    if bytes.len() > MAX_MESSAGE_BYTES {
        return Err(too_large());
    }
    let Value::Object(mut document) = parse_strict(bytes)? else {
        return Err(invalid("expected a JSON object"));
    };
    let schema = document.remove("schema");
    let version = document.remove("version");
    let data = document.remove("data");

    // Schema and version come first: the rest only has meaning within them.
    if schema.as_ref().and_then(Value::as_str) != Some(T::SCHEMA) {
        return Err(Error::new(
            ErrorCode::UnexpectedSchema,
            format!("expected a {} document", T::SCHEMA),
        ));
    }
    let version = version.ok_or_else(|| invalid("the version is missing"))?;
    let version: Version = exact(version)?;
    let unsupported = || {
        Error::new(
            ErrorCode::UnsupportedVersion,
            format!(
                "{} version {}.{} is not supported; this program reads version {}.{}",
                T::SCHEMA,
                version.major,
                version.minor,
                T::VERSION.major,
                T::VERSION.minor
            ),
        )
    };
    if version.major != T::VERSION.major {
        return Err(unsupported());
    }
    if let Some(field) = document.keys().next() {
        if version.minor > T::VERSION.minor {
            return Err(unsupported());
        }
        return Err(invalid(&format!("unknown field {field:?}")));
    }
    let data = data.ok_or_else(|| invalid("the data is missing"))?;
    // A newer minor version has fields this program does not know. That is no
    // reason to call the document invalid.
    exact(data).map_err(|e| match version.minor > T::VERSION.minor {
        true => unsupported(),
        false => e,
    })
}

/// Reads a value only when writing it again gives the same JSON. Serde also
/// accepts an array for a struct, where two swapped fields would go unnoticed,
/// and silently merges repeated members of a set.
fn exact<T: Serialize + DeserializeOwned>(json: Value) -> Result<T, Error> {
    let value = T::deserialize(&json).map_err(|e| invalid(&e.to_string()))?;
    if to_value(&value)? != json {
        return Err(invalid(
            "the document is not written the way Fleet writes it",
        ));
    }
    Ok(value)
}

fn invalid(message: &str) -> Error {
    Error::new(ErrorCode::InvalidMessage, message)
}

fn too_large() -> Error {
    Error::new(
        ErrorCode::MessageTooLarge,
        format!("the document is larger than {MAX_MESSAGE_BYTES} bytes"),
    )
}

/// Marks a duplicate key inside `serde_json::Error`, which only carries text.
const DUPLICATE: &str = "duplicate key ";

fn parse_strict(bytes: &[u8]) -> Result<Value, Error> {
    let mut input = serde_json::Deserializer::from_slice(bytes);
    let left = Cell::new(MAX_VALUES);
    Strict { left: &left }
        .deserialize(&mut input)
        .and_then(|value| input.end().map(|()| value))
        .map_err(|e| {
            let text = e.to_string();
            if text.starts_with(DUPLICATE) {
                Error::new(ErrorCode::DuplicateKey, text)
            } else {
                invalid(&text)
            }
        })
}

/// Builds a JSON value like serde_json does, but refuses what it would silently
/// accept: a repeated key, where the last one wins, and inexact numbers.
#[derive(Clone, Copy)]
struct Strict<'a> {
    left: &'a Cell<usize>,
}

impl<'de> DeserializeSeed<'de> for Strict<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<Value, D::Error> {
        let left =
            self.left.get().checked_sub(1).ok_or_else(|| {
                serde::de::Error::custom(format!("more than {MAX_VALUES} values"))
            })?;
        self.left.set(left);
        input.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Strict<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value without fractions")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Value, A::Error> {
        let mut list = Vec::new();
        while let Some(item) = items.next_element_seed(self)? {
            list.push(item);
        }
        Ok(list.into())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some(key) = fields.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(serde::de::Error::custom(format!("{DUPLICATE}{key:?}")));
            }
            let value = fields.next_value_seed(self)?;
            map.insert(key, value);
        }
        Ok(map.into())
    }
}
