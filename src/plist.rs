//! Reads the property lists that programs of macOS print: the XML form, exactly
//! as Apple writes it. Anything else is an error, so nothing is ever left out.

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::error::{Error, ErrorCode};

/// Deeper than any list that Fleet asks for.
const MAX_DEPTH: usize = 32;

/// The only value in the list. `program` is for the error.
pub fn read<T: DeserializeOwned>(program: &str, bytes: &[u8]) -> Result<T, Error> {
    let value = std::str::from_utf8(bytes).ok().and_then(document);
    let wrong = |why: String| {
        let message = format!("{program} gave an answer that Fleet does not understand: {why}");
        Error::new(ErrorCode::Internal, message)
    };
    let value = value.ok_or_else(|| wrong("it is no property list".into()))?;
    serde_json::from_value(value).map_err(|e| wrong(e.to_string()))
}

fn document(text: &str) -> Option<Value> {
    let (head, rest) = text.split_once("<plist version=\"1.0\">")?;
    if !head.starts_with("<?xml ") {
        return None;
    }
    let mut rest = Rest(rest);
    let tag = rest.tag()?;
    let value = rest.value(tag, 0)?;
    (rest.tag()? == "/plist" && rest.0.trim().is_empty()).then_some(value)
}

/// What was not read yet.
struct Rest<'a>(&'a str);

impl<'a> Rest<'a> {
    /// The next tag. Only white space can come before it.
    fn tag(&mut self) -> Option<&'a str> {
        let (tag, rest) = self.0.trim_start().strip_prefix('<')?.split_once('>')?;
        self.0 = rest;
        Some(tag)
    }

    /// The value that begins with this tag.
    fn value(&mut self, tag: &str, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        Some(match tag {
            "dict" => {
                let mut fields = Map::new();
                loop {
                    match self.tag()? {
                        "/dict" => break Value::Object(fields),
                        "key" => {
                            let name = self.text("key")?;
                            let tag = self.tag()?;
                            let value = self.value(tag, depth + 1)?;
                            if fields.insert(name, value).is_some() {
                                return None;
                            }
                        }
                        _ => return None,
                    }
                }
            }
            "array" => {
                let mut items = Vec::new();
                loop {
                    match self.tag()? {
                        "/array" => break Value::Array(items),
                        tag => items.push(self.value(tag, depth + 1)?),
                    }
                }
            }
            "dict/" => Value::Object(Map::new()),
            "array/" => Value::Array(Vec::new()),
            "string/" => Value::String(String::new()),
            "true/" => Value::Bool(true),
            "false/" => Value::Bool(false),
            "integer" => match self.text(tag)? {
                text if text.starts_with('-') => text.parse::<i64>().ok()?.into(),
                text => text.parse::<u64>().ok()?.into(),
            },
            // Fleet uses none of the last three, so their text is enough.
            "string" | "real" | "date" | "data" => Value::String(self.text(tag)?),
            _ => return None,
        })
    }

    /// The text up to the end of this tag.
    fn text(&mut self, tag: &str) -> Option<String> {
        let (text, rest) = self.0.split_once('<')?;
        let rest = rest.strip_prefix('/')?.strip_prefix(tag)?;
        self.0 = rest.strip_prefix('>')?;
        let mut parts = text.split('&');
        let mut plain = parts.next()?.to_owned();
        for part in parts {
            let (name, rest) = part.split_once(';')?;
            plain.push(match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                name => {
                    let number = name.strip_prefix('#')?;
                    let number = match number.strip_prefix('x') {
                        Some(digits) => u32::from_str_radix(digits, 16),
                        None => number.parse(),
                    };
                    char::from_u32(number.ok()?)?
                }
            });
            plain += rest;
        }
        Some(plain)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \
                        \"-//Apple//DTD PLIST 1.0//EN\" \
                        \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n";

    fn value(body: &str) -> Result<Value, Error> {
        let text = format!("{HEAD}<plist version=\"1.0\">\n{body}\n</plist>\n");
        read("a program", text.as_bytes())
    }

    #[test]
    fn every_value_is_read_as_it_was_written() {
        let body = "<dict>\n\t<key>a</key>\n\t<array>\n\t\t<true/>\n\t\t<false/>\n\t</array>\n\
                    <key>b &amp; c</key><string>&lt;é&gt; &#38;&#x26;\n x</string>\
                    <key>n</key><integer>18446744073709551615</integer>\
                    <key>m</key><integer>-1</integer><key>e</key><array/><key>s</key><string></string>\
                    <key>d</key><dict><key>r</key><real>0.5</real></dict></dict>";
        let expected = json!({
            "a": [true, false], "b & c": "<é> &&\n x", "n": u64::MAX, "m": -1, "e": [], "s": "",
            "d": {"r": "0.5"},
        });
        assert_eq!(value(body).unwrap(), expected);
    }

    #[test]
    fn a_list_that_is_cut_off_or_strange_is_an_error_and_never_a_part() {
        let deep = "<array>".repeat(100) + &"</array>".repeat(100);
        for body in [
            "",
            "<array>",
            "<array><true/>",
            "<array/><array/>",
            "<array>text</array>",
            "<dict><key>a</key></dict>",
            "<dict><true/></dict>",
            "<dict><key>a</key><true/><key>a</key><false/></dict>",
            "<string>a</integer>",
            "<string>a &unknown; b</string>",
            "<string>a & b</string>",
            "<integer>1.5</integer>",
            "<integer></integer>",
            "<string a=\"b\">c</string>",
            "<!-- a --><true/>",
            "<other/>",
            &deep,
        ] {
            assert_eq!(value(body).unwrap_err().code, ErrorCode::Internal, "{body}");
        }
        let whole = format!("{HEAD}<plist version=\"1.0\"><array/></plist>");
        read::<Value>("a program", whole.as_bytes()).unwrap();
        for text in [&whole[..whole.len() - 1], &whole[1..], "", "{}", "error"] {
            assert!(read::<Value>("a program", text.as_bytes()).is_err());
        }
        assert!(read::<Value>("a program", b"\xff").is_err());
    }
}
