//! Strict reading of one TOML file. Every value keeps its line, and every
//! problem is collected instead of ending the reading.

use std::collections::BTreeMap;
use std::fmt::Display;

use toml::de::{DeTable, DeValue};

use super::{File, Problem};
use crate::error::{Error, ErrorCode};
use crate::model::MAX_TOOLS;

pub struct At<T> {
    pub value: T,
    pub line: u32,
}

/// Fields are taken out one by one; what is left over was not expected.
pub struct Table<'i> {
    fields: DeTable<'i>,
    pub line: u32,
}

pub struct Reader<'p> {
    file: File,
    line_ends: Vec<usize>,
    problems: &'p mut Vec<Problem>,
}

/// The only version of both files.
const SCHEMA: u64 = 1;

/// The most entries in one list or named table. Checking multiplies some of
/// these, so the file size alone does not bound the work.
pub fn max_entries(name: &str) -> usize {
    match name {
        "targets" => 100,
        "tools" => MAX_TOOLS,
        "requires" | "products" | "projects" | "parts" => 20,
        _ => 1000,
    }
}

impl<'p> Reader<'p> {
    pub fn new(file: File, text: &str, problems: &'p mut Vec<Problem>) -> Self {
        Self {
            file,
            line_ends: text.match_indices('\n').map(|(at, _)| at).collect(),
            problems,
        }
    }

    /// The whole file, or nothing if its other contents have no certain
    /// meaning: it is not valid TOML, or it has another schema version.
    pub fn document<'i>(&mut self, text: &'i str) -> Option<Table<'i>> {
        let fields = match DeTable::parse(text) {
            Ok(table) => table.into_inner(),
            Err(error) => {
                let span = error.span().unwrap_or(0..0);
                let line = self.line(span.start);
                let message = error.message();
                if message == "duplicate key" {
                    let key = quote(text.get(span).unwrap_or_default());
                    self.problem(line, ErrorCode::DuplicateKey, format!("{message} {key}"));
                } else {
                    self.problem(line, ErrorCode::InvalidSyntax, message);
                }
                return None;
            }
        };
        let mut table = Table { fields, line: 1 };
        let schema = self.field(&mut table, "schema", number);
        if let Some(schema) = schema.filter(|schema| schema.value != SCHEMA) {
            let message = format!(
                "schema version {} is not supported; this program reads version {SCHEMA}",
                schema.value
            );
            self.problem(schema.line, ErrorCode::UnsupportedVersion, message);
            return None;
        }
        Some(table)
    }

    pub fn problem(&mut self, line: u32, code: ErrorCode, message: impl AsRef<str>) {
        let problem = Problem::new(self.file, Some(line), code, message);
        self.problems.push(problem);
    }

    fn line(&self, offset: usize) -> u32 {
        let before = self.line_ends.partition_point(|&end| end < offset);
        u32::try_from(before + 1).unwrap_or(u32::MAX)
    }

    fn take<'i>(&self, table: &mut Table<'i>, name: &str) -> Option<At<DeValue<'i>>> {
        let (key, value) = table.fields.remove_entry(name)?;
        Some(At {
            value: value.into_inner(),
            line: self.line(key.span().start),
        })
    }

    /// Reports a refused value under the name of its field.
    pub fn accept<T>(&mut self, name: &str, line: u32, result: Result<T, Error>) -> Option<At<T>> {
        match result {
            Ok(value) => Some(At { value, line }),
            Err(error) => {
                self.problem(line, error.code, format!("{name}: {error}"));
                None
            }
        }
    }

    /// A field that has to be there.
    pub fn field<T>(
        &mut self,
        table: &mut Table<'_>,
        name: &str,
        convert: impl FnOnce(&DeValue<'_>) -> Result<T, Error>,
    ) -> Option<At<T>> {
        let Some(At { value, line }) = self.take(table, name) else {
            let message = format!("the field {name:?} is missing");
            self.problem(table.line, ErrorCode::MissingField, message);
            return None;
        };
        self.accept(name, line, convert(&value))
    }

    /// A field that may be left out, which is `Some(None)`. `None` if it was
    /// refused.
    pub fn optional<T>(
        &mut self,
        table: &mut Table<'_>,
        name: &str,
        convert: impl FnOnce(&DeValue<'_>) -> Result<T, Error>,
    ) -> Option<Option<At<T>>> {
        let Some(At { value, line }) = self.take(table, name) else {
            return Some(None);
        };
        self.accept(name, line, convert(&value)).map(Some)
    }

    fn few_enough(&mut self, name: &str, line: u32, count: usize) -> Option<()> {
        let max = max_entries(name);
        let result = if count > max {
            let message = format!("{count} entries found, at most {max} are allowed");
            Err(Error::new(ErrorCode::InvalidValue, message))
        } else {
            Ok(())
        };
        self.accept(name, line, result).map(|_| ())
    }

    /// The elements of a list, which may be left out when it is empty. Nothing
    /// if the list as a whole was refused.
    fn elements<'i>(&mut self, table: &mut Table<'i>, name: &str) -> Option<Vec<At<DeValue<'i>>>> {
        let Some(At { value, line }) = self.take(table, name) else {
            return Some(Vec::new());
        };
        let DeValue::Array(list) = value else {
            self.accept::<()>(name, line, Err(wrong_type(&value, "a list")));
            return None;
        };
        self.few_enough(name, line, list.len())?;
        let elements = list.into_iter().map(|element| At {
            line: self.line(element.span().start),
            value: element.into_inner(),
        });
        Some(elements.collect())
    }

    /// Different names, each with its line.
    pub fn names<T: Ord + Display>(
        &mut self,
        table: &mut Table<'_>,
        name: &str,
        convert: impl Fn(&DeValue<'_>) -> Result<T, Error>,
    ) -> BTreeMap<T, u32> {
        let elements = self.elements(table, name).unwrap_or_default();
        let names = self.distinct(name, elements, convert).into_iter();
        names.map(|(name, (_, line))| (name, line)).collect()
    }

    /// At least one name, in the order of the list. `None` if any was refused.
    pub fn list<T: Ord + Display>(
        &mut self,
        table: &mut Table<'_>,
        name: &str,
        convert: impl Fn(&DeValue<'_>) -> Result<T, Error>,
    ) -> Option<Vec<At<T>>> {
        let elements = self.elements(table, name)?;
        let count = elements.len();
        if count == 0 {
            let message = format!("{name}: expected at least one");
            self.problem(table.line, ErrorCode::MissingField, message);
        }
        let names = self.distinct(name, elements, convert);
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort_by_key(|(_, (position, _))| *position);
        let names = names.into_iter();
        let names: Vec<_> = names.map(|(value, (_, line))| At { value, line }).collect();
        (count > 0 && names.len() == count).then_some(names)
    }

    /// Each with its position and line.
    fn distinct<T: Ord + Display>(
        &mut self,
        name: &str,
        elements: Vec<At<DeValue<'_>>>,
        convert: impl Fn(&DeValue<'_>) -> Result<T, Error>,
    ) -> BTreeMap<T, (usize, u32)> {
        let mut names = BTreeMap::new();
        for (position, At { value, line }) in elements.into_iter().enumerate() {
            let Some(At { value, .. }) = self.accept(name, line, convert(&value)) else {
                continue;
            };
            if let Some((_, first)) = names.get(&value) {
                let value = quote(&value.to_string());
                let message = format!("{name}: {value} is already listed on line {first}");
                self.problem(line, ErrorCode::InvalidValue, message);
            } else {
                names.insert(value, (position, line));
            }
        }
        names
    }

    /// `[[name]]`, once for each element. Nothing if the list was refused.
    pub fn tables<'i>(&mut self, table: &mut Table<'i>, name: &str) -> Option<Vec<Table<'i>>> {
        let elements = self.elements(table, name)?.into_iter();
        let tables = elements.filter_map(|At { value, line }| self.table(name, line, value));
        Some(tables.collect())
    }

    /// `[name.key]`, once for each key. Nothing if the table was refused.
    pub fn named_tables<'i>(
        &mut self,
        table: &mut Table<'i>,
        name: &str,
    ) -> Option<Vec<(String, Table<'i>)>> {
        let Some(At { value, line }) = self.take(table, name) else {
            return Some(Vec::new());
        };
        let fields = self.table(name, line, value)?.fields;
        self.few_enough(name, line, fields.len())?;
        let tables = fields.into_iter().filter_map(|(key, value)| {
            let line = self.line(key.span().start);
            let inner = self.table(&quote(key.get_ref()), line, value.into_inner())?;
            Some((key.into_inner().into_owned(), inner))
        });
        Some(tables.collect())
    }

    /// `[name]`, which may be left out.
    pub fn inner<'i>(&mut self, table: &mut Table<'i>, name: &str) -> Option<Table<'i>> {
        let At { value, line } = self.take(table, name)?;
        self.table(name, line, value)
    }

    fn table<'i>(&mut self, name: &str, line: u32, value: DeValue<'i>) -> Option<Table<'i>> {
        let result = match value {
            DeValue::Table(fields) => Ok(fields),
            other => Err(wrong_type(&other, "a table")),
        };
        let At {
            value: fields,
            line,
        } = self.accept(name, line, result)?;
        Some(Table { fields, line })
    }

    /// Call this after every known field was taken.
    pub fn finish(&mut self, table: Table<'_>) {
        for key in table.fields.into_iter().map(|(key, _)| key) {
            let message = format!("unknown field {}", quote(key.get_ref()));
            self.problem(
                self.line(key.span().start),
                ErrorCode::UnknownField,
                message,
            );
        }
    }
}

/// Text from a file, with its beginning and end visible, and short.
pub fn quote(text: &str) -> String {
    match text.char_indices().nth(80) {
        Some((end, _)) => format!("{:?}...", &text[..end]),
        None => format!("{text:?}"),
    }
}

fn wrong_type(value: &DeValue<'_>, expected: &str) -> Error {
    let message = format!("expected {expected}, found type {}", value.type_str());
    Error::new(ErrorCode::InvalidValue, message)
}

pub fn text<T>(
    parse: impl Fn(&str) -> Result<T, Error>,
) -> impl Fn(&DeValue<'_>) -> Result<T, Error> {
    move |value| {
        let text = value
            .as_str()
            .ok_or_else(|| wrong_type(value, "a string"))?;
        parse(text).map_err(|e| Error::new(e.code, format!("{} found, {e}", quote(text))))
    }
}

pub fn number(value: &DeValue<'_>) -> Result<u64, Error> {
    let number = value
        .as_integer()
        .ok_or_else(|| wrong_type(value, "a whole number"))?;
    u64::from_str_radix(number.as_str(), number.radix()).map_err(|_| {
        let message = format!("{} is not from 0 to {}", quote(number.as_str()), u64::MAX);
        Error::new(ErrorCode::InvalidValue, message)
    })
}

pub fn flag(value: &DeValue<'_>) -> Result<bool, Error> {
    value
        .as_bool()
        .ok_or_else(|| wrong_type(value, "true or false"))
}
