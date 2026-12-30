//! Which ignored files of a project the owner of this computer says can be built again.
//! This is a file of its own next to the usual `fleet.toml`, because a computer that is
//! only paired has no configuration. A checkout or another computer can never supply it:
//! it decides what may be deleted here.

use std::path::Path;

use super::reader::{At, Reader, Table, text};
use super::{File, absolute_path, pin, read_text};
use crate::error::{Error, ErrorCode};
use crate::model::is_inside;

/// Below the home folder.
const FILE: &str = ".config/fleet/worktrees.toml";

/// One `[[outputs]]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    /// A checkout of the project.
    pub project: String,
    /// Where the build writes, below each checkout.
    pub folder: String,
    /// What it is built from. These have to be in the checkout, and not ignored.
    pub from: Vec<String>,
    /// What can be in the folder, as in [`fits`].
    pub files: Vec<String>,
}

/// All of them, or none if there is no such file. If anything in it is wrong, nobody knows
/// what the owner meant, so then none of it counts.
pub(crate) fn outputs(home: Option<&Path>) -> Result<Vec<Output>, Error> {
    let Some(path) = home.map(|home| home.join(FILE)) else {
        return Ok(Vec::new());
    };
    if pin::is_missing(&path) {
        return Ok(Vec::new());
    }
    let wrong = |line: Option<u32>, code, reason: &str| {
        let line = line
            .map(|line| format!(", line {line}"))
            .unwrap_or_default();
        Error::new(code, format!("{}{line}: {reason}", path.display()))
    };
    let text = read_text(&path).map_err(|(line, (code, reason))| wrong(line, code, &reason))?;
    parse(&text).map_err(|(line, code, reason)| wrong(line, code, &reason))
}

fn parse(document: &str) -> Result<Vec<Output>, (Option<u32>, ErrorCode, String)> {
    let mut problems = Vec::new();
    // The name of the file is told by who reads it.
    let mut reader = Reader::new(File::Config, document, &mut problems);
    let mut found = Vec::new();
    if let Some(mut table) = reader.document(document) {
        for one in reader.tables(&mut table, "outputs").into_iter().flatten() {
            found.extend(output(&mut reader, one));
        }
        reader.finish(table);
    }
    match problems.into_iter().next() {
        None => Ok(found),
        Some(first) => Err((first.line, first.code, first.message)),
    }
}

fn output(reader: &mut Reader<'_>, mut table: Table<'_>) -> Option<Output> {
    let project = reader.field(&mut table, "project", text(absolute_path));
    let folder = reader.field(&mut table, "folder", text(inside));
    let from = reader.list(&mut table, "from", text(inside));
    let files = reader.list(&mut table, "files", text(pattern));
    reader.finish(table);
    let all = |list: Vec<At<String>>| list.into_iter().map(|one| one.value).collect();
    Some(Output {
        project: project?.value,
        folder: folder?.value,
        from: all(from?),
        files: all(files?),
    })
}

fn inside(text: &str) -> Result<String, Error> {
    if is_inside(text) && !text.contains('*') {
        return Ok(text.to_owned());
    }
    let message = "expected a path below the checkout, without '*', or empty, '.' or '..' parts";
    Err(Error::new(ErrorCode::UnsafePath, message))
}

/// A pattern for everything would make the check of the contents say nothing.
fn pattern(text: &str) -> Result<String, Error> {
    let name = text.rsplit('/').next().unwrap_or_default();
    let is_one = |name: &str| name.matches('*').count() <= 1;
    let says_something = name.contains(|c: char| c.is_ascii_alphanumeric());
    if is_inside(text) && text.split('/').all(is_one) && says_something {
        return Ok(text.to_owned());
    }
    let message = "expected a path below the folder, such as '*.css' or 'chunks/*.js', with at \
                   most one '*' in each name, and a last name that is more than that";
    Err(Error::new(ErrorCode::InvalidValue, message))
}

/// Whether the path fits the pattern. A `*` stands for a part of one name, for which
/// `can_be` has to be true.
pub(crate) fn fits(pattern: &str, path: &str, can_be: fn(&str) -> bool) -> bool {
    let is_same = |(pattern, name): (&str, &str)| match pattern.split_once('*') {
        None => pattern == name,
        Some((start, end)) => {
            let rest = name.strip_prefix(start);
            rest.and_then(|rest| rest.strip_suffix(end))
                .is_some_and(can_be)
        }
    };
    pattern.split('/').count() == path.split('/').count()
        && pattern.split('/').zip(path.split('/')).all(is_same)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "schema = 1\n[[outputs]]\nproject = \"/a/shop\"\nfolder = \"assets/js\"\n\
                        from = [\"package.json\"]\nfiles = [\"*.js\", \"chunks/*.js\"]\n";

    #[test]
    fn only_a_file_without_any_problem_counts() {
        let found = parse(GOOD).unwrap();
        assert_eq!(found[0].files, ["*.js", "chunks/*.js"]);
        assert_eq!(parse("schema = 1\n").unwrap(), []);
        for (old, new, line) in [
            ("schema = 1", "schema = 2", 1),
            ("/a/shop", "~/shop", 3),
            ("assets/js", "../js", 4),
            ("assets/js", ".", 4),
            ("assets/js", "/a/js", 4),
            ("assets/js", "assets/*", 4),
            ("package.json", "../package.json", 5),
            ("[\"package.json\"]", "[]", 2),
            ("\"*.js\"", "\"*\"", 6),
            ("\"*.js\"", "\"**\"", 6),
            ("\"*.js\"", "\"*.*\"", 6),
            ("\"*.js\"", "\"chunks/*\"", 6),
            ("\"*.js\"", "\"../*.js\"", 6),
            ("files", "file", 2),
        ] {
            let wrong = GOOD.replacen(old, new, 1);
            assert_ne!(wrong, GOOD, "{new}");
            assert_eq!(parse(&wrong).unwrap_err().0, Some(line), "{new}");
        }
        // One that is right does not count next to one that is wrong.
        let both = format!("{GOOD}[[outputs]]\nfolder = \"dist\"\n");
        assert!(parse(&both).is_err());
    }

    #[test]
    fn a_star_stays_within_one_name() {
        let is = |pattern, path| fits(pattern, path, |_| true);
        assert!(is("*.js", "app.js") && is("chunks/*.js", "chunks/a.b.js"));
        assert!(is("app.js", "app.js") && is("a*a", "aa"));
        for (pattern, path) in [
            ("*.js", "chunks/app.js"),
            ("*.js", "app.js.map"),
            ("*.js", "app.JS"),
            ("chunks/*.js", "app.js"),
            ("a*a", "a"),
        ] {
            assert!(!is(pattern, path), "{pattern} {path}");
        }
        let is_number = |part: &str| part.parse::<u8>().is_ok();
        assert!(fits("*.js", "1.js", is_number) && !fits("*.js", "a.js", is_number));
    }
}
