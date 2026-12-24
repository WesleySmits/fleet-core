//! Adds lines to a `fleet.toml` that somebody can have written by hand. It only puts text
//! in between, so every byte that was there stays. Then it reads the result again: if that
//! does not say exactly the old and the new together, there is no result.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use toml::de::{DeTable, DeValue};

use super::pin::{Edits, Value, end_of};

pub(crate) enum Setting {
    Text(String),
    /// Goes behind what the list holds already.
    List(Vec<String>),
}

/// One line in one table.
pub(crate) struct Line {
    /// The names of the table and those above it.
    pub table: Vec<String>,
    pub key: &'static str,
    pub value: Setting,
}

impl Line {
    pub fn new(table: &[&str], key: &'static str, value: Setting) -> Self {
        let table = table.iter().map(|name| (*name).to_owned()).collect();
        Self { table, key, value }
    }

    fn text(&self) -> String {
        let key = self.key;
        match &self.value {
            Setting::Text(text) => format!("{key} = {}\n", string(text)),
            Setting::List(list) if list.len() < 3 => {
                let list: Vec<_> = list.iter().map(|text| string(text)).collect();
                format!("{key} = [{}]\n", list.join(", "))
            }
            Setting::List(list) => {
                let list: String = list
                    .iter()
                    .map(|t| format!("    {},\n", string(t)))
                    .collect();
                format!("{key} = [\n{list}]\n")
            }
        }
    }
}

/// The new lines alone, each below the name of its table.
pub(crate) fn written(lines: &[Line]) -> String {
    let tables = lines.chunk_by(|a, b| a.table == b.table);
    tables.map(block).collect()
}

/// The text with these lines in it. `None` if that cannot be done safely.
pub(crate) fn insert(old: &str, lines: &[Line]) -> Option<String> {
    let root = DeTable::parse(old).ok()?;
    let mut edits = Edits::new(old);
    for lines in lines.chunk_by(|a, b| a.table == b.table) {
        let (mut found, mut above) = (Some(root.get_ref()), None);
        let mut table = None;
        for (depth, name) in lines[0].table.iter().enumerate() {
            table = found.and_then(|table| table.get(name.as_str()));
            found = table.and_then(|table| table.get_ref().as_table());
            // Everything of one computer stays together.
            above = table.filter(|_| depth > 0).or(above);
        }
        match (table, found) {
            (Some(table), Some(fields)) => {
                for line in lines {
                    match (fields.get(line.key), &line.value) {
                        (None, _) => after_header(&mut edits, table, line)?,
                        (Some(list), Setting::List(new)) => more(&mut edits, list, new)?,
                        (Some(_), Setting::Text(_)) => return None,
                    }
                }
            }
            _ => {
                let at = above.map_or(old.len(), |above| edits.line_end(end_of(above)));
                edits.list.push((at..at, block(lines)));
            }
        }
    }
    let (new, _) = edits.apply();
    let mut wanted = facts(old)?;
    wanted.extend(facts(&written(lines))?);
    (facts(&new)? == wanted).then_some(new)
}

/// The texts of a list, in the order of the file. Empty if it is not there.
pub(crate) fn listed(text: &str, table: &[&str], key: &str) -> Vec<String> {
    let Ok(root) = DeTable::parse(text) else {
        return Vec::new();
    };
    let step = |found: Option<_>, name: &&str| {
        let table: Option<&DeTable<'_>> = found;
        table?.get(*name)?.get_ref().as_table()
    };
    let table = table.iter().fold(Some(root.get_ref()), step);
    let list = table.and_then(|table| table.get(key)?.get_ref().as_array());
    let texts = list.into_iter().flat_map(|list| list.iter());
    texts
        .filter_map(|text| text.get_ref().as_str().map(str::to_owned))
        .collect()
}

fn block(lines: &[Line]) -> String {
    let names: Vec<_> = lines[0].table.iter().map(|name| key(name)).collect();
    let lines: String = lines.iter().map(Line::text).collect();
    format!("\n[{}]\n{lines}", names.join("."))
}

fn after_header(edits: &mut Edits<'_>, table: &Value<'_>, line: &Line) -> Option<()> {
    let span = table.span();
    // Otherwise it is written in another way, such as between braces.
    edits.text[span.start..].starts_with('[').then_some(())?;
    let at = edits.line_end(span.end);
    let first = if edits.text[..at].ends_with('\n') {
        ""
    } else {
        "\n"
    };
    edits.list.push((at..at, format!("{first}{}", line.text())));
    Some(())
}

/// Puts more texts at the end of a list, in the way in which it was written.
fn more(edits: &mut Edits<'_>, list: &Value<'_>, new: &[String]) -> Option<()> {
    let (text, span) = (edits.text, list.span());
    let new: Vec<_> = new.iter().map(|text| string(text)).collect();
    let mut add = |at: usize, piece: String| edits.list.push((at..at, piece));
    let Some(last) = list.get_ref().as_array()?.iter().next_back() else {
        add(span.start + 1, new.join(", "));
        return Some(());
    };
    let last = last.span();
    let comma = comma(&text[last.end..span.end]).map(|at| last.end + at);
    let line = text[..last.start].rfind('\n').map_or(0, |at| at + 1);
    let indent = &text[line..last.start];
    let next = text[comma.unwrap_or(last.end)..].find('\n');
    let next = next.map(|length| comma.unwrap_or(last.end) + length + 1);
    match next.filter(|next| *next < span.end && indent.trim().is_empty()) {
        // One on each line. A comment behind the last one stays with it.
        Some(next) => {
            let lines = new.join(&format!(",\n{indent}"));
            let end = match comma {
                Some(_) => ",",
                None => {
                    add(last.end, ",".into());
                    ""
                }
            };
            add(next, format!("{indent}{lines}{end}\n"));
        }
        None => add(last.end, format!(", {}", new.join(", "))),
    }
    Some(())
}

/// Where the comma is in what follows the last value of a list.
fn comma(rest: &str) -> Option<usize> {
    let mut is_comment = false;
    rest.char_indices().find_map(|(at, c)| {
        is_comment = c == '#' || is_comment && c != '\n';
        (c == ',' && !is_comment).then_some(at)
    })
}

/// Everything that a file says, apart from the order.
fn facts(text: &str) -> Option<BTreeSet<String>> {
    fn add(at: &str, value: &DeValue<'_>, all: &mut BTreeSet<String>) {
        match value {
            DeValue::Array(list) => {
                all.insert(format!("{at}[]"));
                let at = format!("{at}[]");
                list.iter().for_each(|value| add(&at, value.get_ref(), all));
            }
            DeValue::Table(table) => add_table(at, table, all),
            other => drop(all.insert(format!("{at} = {other:?}"))),
        }
    }
    fn add_table(at: &str, table: &DeTable<'_>, all: &mut BTreeSet<String>) {
        all.insert(format!("{at}{{}}"));
        for (name, value) in table {
            add(&format!("{at}.{:?}", name.get_ref()), value.get_ref(), all);
        }
    }
    let mut all = BTreeSet::new();
    add_table("", DeTable::parse(text).ok()?.get_ref(), &mut all);
    Some(all)
}

fn key(name: &str) -> String {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"_-".contains(&b);
    match !name.is_empty() && name.bytes().all(is_plain) {
        true => name.to_owned(),
        false => string(name),
    }
}

/// A text between quotes, as TOML writes it.
fn string(text: &str) -> String {
    let mut quoted = "\"".to_owned();
    for c in text.chars() {
        let _ = match c {
            '"' | '\\' => write!(quoted, "\\{c}"),
            c if c.is_control() => write!(quoted, "\\u{:04X}", u32::from(c)),
            c => write!(quoted, "{c}"),
        };
    }
    quoted + "\""
}

#[cfg(test)]
mod tests {
    use super::*;

    fn more_lines() -> Vec<Line> {
        let list = |list: &[&str]| Setting::List(list.iter().map(|t| (*t).to_owned()).collect());
        let skills = Setting::Text("/Users/example/.codex/skills".into());
        vec![
            Line::new(&["targets", "desk", "products", "codex"], "skills", skills),
            Line::new(
                &["profiles", "work"],
                "skills",
                list(&["alice/a", "alice/b"]),
            ),
        ]
    }

    const START: &str = "schema = 1 # one\nowner = \"alice\"\n\n[targets.desk]\n\
                         profiles = [\"work\"]   # mine\n\n";
    const PRODUCT: &str =
        "[targets.desk.products.codex]\nskills = \"/Users/example/.codex/skills\"\n";

    /// Each profile as somebody can have written it, and with two more skills.
    #[test]
    fn a_list_grows_in_the_way_in_which_it_was_written() {
        for (old, new) in [
            ("skills = []", "skills = [\"alice/a\", \"alice/b\"]"),
            (
                "skills = [ # none\n]",
                "skills = [\"alice/a\", \"alice/b\" # none\n]",
            ),
            (
                "skills = [\"x/y\"] # c",
                "skills = [\"x/y\", \"alice/a\", \"alice/b\"] # c",
            ),
            (
                "skills = ['x/y', ]\n",
                "skills = ['x/y', \"alice/a\", \"alice/b\", ]\n",
            ),
            (
                "skills = [\n  \"x/y\", # a, b\n  # last\n]\n",
                "skills = [\n  \"x/y\", # a, b\n  \"alice/a\",\n  \"alice/b\",\n  # last\n]\n",
            ),
            (
                "skills = [\n\t\"x/z\",\n\t\"x/y\" # a, b\n]\n\n# end",
                "skills = [\n\t\"x/z\",\n\t\"x/y\", # a, b\n\t\"alice/a\",\n\t\"alice/b\"\n]\n\n# end",
            ),
            (
                "skills = [\n  \"x/y\"]\n",
                "skills = [\n  \"x/y\", \"alice/a\", \"alice/b\"]\n",
            ),
            (
                "# nothing yet\n",
                "skills = [\"alice/a\", \"alice/b\"]\n# nothing yet\n",
            ),
        ] {
            let old = format!("{START}[profiles.work]\n{old}");
            let new = format!("{START}{PRODUCT}\n[profiles.work]\n{new}");
            let made = insert(&old, &more_lines()).unwrap_or_else(|| panic!("{old}"));
            assert_eq!(made.replace("\n\n\n", "\n\n"), new);
        }
    }

    #[test]
    fn a_file_of_windows_keeps_its_line_ends() {
        let old = format!("{START}[profiles.work]\nskills = [\n  \"x/y\",\n]\n");
        let made = insert(&old.replace('\n', "\r\n"), &more_lines()).unwrap();
        assert_eq!(made.replace("\r\n", "").matches('\n').count(), 0);
        assert_eq!(
            made.replace("\r\n", "\n"),
            insert(&old, &more_lines()).unwrap()
        );
    }

    #[test]
    fn what_was_written_in_another_way_is_left_alone() {
        for old in [
            "not toml",
            "[profiles]\nwork = {}\n[targets.desk]\n",
            "[targets.desk]\nproducts = { claude = { skills = \"/a\" } }\n",
            "[targets]\ndesk = { platform = \"x\" }\n",
            "[targets.desk.products.codex]\nskills = \"/another\"\n",
            "[profiles.work]\nskills = \"x/y\"\n",
            "[profiles]\nwork = 1\n",
        ] {
            assert!(insert(old, &more_lines()).is_none(), "{old}");
        }
        // TOML lets a header go on where names with dots began.
        let old = "[targets.desk]\nproducts.claude.skills = \"/a\"\n";
        assert!(insert(old, &more_lines()).unwrap().contains(PRODUCT));
        // The list itself can be anywhere.
        let old = "[profiles]\nwork.skills = [\"x/y\"]\n";
        assert!(
            insert(old, &more_lines())
                .unwrap()
                .contains("[\"x/y\", \"alice/a\", ")
        );
    }

    #[test]
    fn any_text_can_be_a_name_or_a_value() {
        let text = "a \"b\" \\ \u{1}\u{7f} é.c";
        let value = Setting::Text(text.into());
        let made = written(&[Line::new(&["profiles", text], "skills", value)]);
        let read = DeTable::parse(&made).unwrap();
        let found = read.get_ref()["profiles"].get_ref()[text].get_ref()["skills"].get_ref();
        assert_eq!(found.as_str(), Some(text));
    }
}
