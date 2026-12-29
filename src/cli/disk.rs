use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::PathBuf;

use fleet::disk::{Ask, Branch, Disk, Listed, Scan, Suggestions, Total, WayBack};
use fleet::error::{Error, printable};
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::{ChangesSinceScan, SinceScan, Source, SourceState, Wish};
use lexopt::Arg;

use super::look::{Place, ask, changes, mark, since, size, state};
use super::operate::{How, carry_out};
use super::{Reply, usage};

/// `fleet disk clean`.
fn clean(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut how, mut paths) = (Place::default(), How::default(), Vec::new());
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Long("dry-run") => how.dry_run()?,
            Arg::Long("review") => how.review(json)?,
            Arg::Long("yes") => how.yes(&mut args)?,
            Arg::Value(path) => paths.push(path),
            other => return Err(usage(other.unexpected())),
        }
    }
    if paths.is_empty() {
        return Err(usage("expected 'fleet disk clean PATH...'"));
    }
    let is_here = !place.has_target();
    let paths = paths.into_iter().map(|path| absolute(path, is_here));
    let paths = paths.collect::<Result<_, _>>()?;
    carry_out(place, &Wish::CleanFolders { paths }, &how, json)
}

/// `fleet disk`. The exit code is 1 if a source as a whole could not be read.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut paths, mut refresh) = (Place::default(), Vec::new(), false);
    let mut is_first = true;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Value(action) if action == "clean" && is_first => return clean(args, json),
            Arg::Long("refresh") if !refresh => refresh = true,
            Arg::Long("path") => paths.push(args.value().map_err(usage)?),
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            other => return Err(usage(other.unexpected())),
        }
        is_first = false;
    }
    let is_here = !place.has_target();
    let paths = paths.into_iter().map(|path| absolute(path, is_here));
    let question = Question::Disk(Ask {
        paths: paths.collect::<Result<_, _>>()?,
        refresh,
    });
    ask(place, &question, json, |seen, title| {
        let Seen::Disk(disk) = seen else {
            return Err(mixed_up());
        };
        let mut reply = Reply::new(&disk, title.to_owned() + &text(&disk))?;
        let has_failed = disk.scan.as_ref().is_some_and(Source::has_failed);
        reply.exit = u8::from(has_failed || disk.volumes.has_failed());
        Ok(reply)
    })
}

/// A path from the current folder means nothing on another computer.
fn absolute(path: OsString, is_here: bool) -> Result<String, Error> {
    let mut path = PathBuf::from(path);
    if is_here {
        path = std::path::absolute(&path).map_err(|e| usage(format!("{path:?}: {e}")))?;
    }
    let path = path.into_os_string().into_string();
    path.map_err(|path| usage(format!("{path:?} is not valid UTF-8")))
}

fn text(disk: &Disk) -> String {
    let mut text = String::new();
    for volume in disk.volumes.data().into_iter().flatten() {
        let _ = writeln!(
            text,
            "{:>12} free of {}  {}",
            size(volume.free_bytes),
            size(volume.total_bytes),
            printable(&volume.path)
        );
    }
    text += &state("Volumes", &disk.volumes);
    let Some(source) = &disk.scan else {
        return text + "\nNothing was scanned yet. Add --refresh to do that.\n";
    };
    if let Some(scan) = source.data() {
        let when = since(disk.now_ms, source.read_at_ms());
        let _ = writeln!(
            text,
            "\nScanned {when}, in {} s",
            scan.took_ms.div_ceil(1000)
        );
        if source.state() == SourceState::Partial {
            text += "NOT EVERYTHING COULD BE READ. The reasons are at the end\n";
        }
        text += &tree(scan);
        text += &suggested(disk, scan);
        text += &more(scan);
        text += &changes(scan.changes_since_scan.as_ref());
    }
    text + &state("Scan", source)
}

fn line(text: &mut String, bytes: &str, level: usize, name: &str) {
    let _ = writeln!(
        text,
        "{bytes:>12}  {}{}",
        "  ".repeat(level),
        printable(name)
    );
}

fn marked(name: &str, since_scan: Option<&SinceScan>) -> String {
    name.to_owned() + mark(since_scan)
}

fn shown(total: &Total) -> String {
    let at_least = if total.is_at_least { "≥ " } else { "" };
    format!("{at_least}{}", size(total.disk_bytes))
}

/// How many levels below a root a person gets to see. JSON has one more.
const LEVELS: usize = 2;

fn tree(scan: &Scan) -> String {
    fn branch(text: &mut String, one: &Branch, level: usize) {
        let name = marked(&one.name, one.since_scan.as_ref());
        line(text, &shown(&one.total), level, &name);
        if level == LEVELS || one.largest.is_empty() {
            return;
        }
        for below in &one.largest {
            branch(text, below, level + 1);
        }
        if one.rest_disk_bytes > 0 {
            line(text, &size(one.rest_disk_bytes), level + 1, "(the rest)");
        }
    }
    let mut text = String::new();
    for root in &scan.roots {
        branch(&mut text, root, 0);
    }
    let all = &scan.all;
    let _ = writeln!(
        text,
        "\nTogether {} in {} files and {} folders",
        shown(all),
        all.files,
        all.folders
    );
    match all.shared_bytes {
        Some(0) => {}
        Some(shared) => {
            let shared = size(shared);
            let _ = writeln!(text, "Of that, {shared} can belong to a clone too");
        }
        None => text += "This does not tell whether files share blocks\n",
    }
    if scan.cloud.files + scan.cloud.folders > 0 {
        let _ = writeln!(
            text,
            "Only in the cloud: {} files of {} and {} folders",
            scan.cloud.files,
            size(scan.cloud.apparent_bytes),
            scan.cloud.folders
        );
    }
    text
}

/// How many suggestions a person gets to see. JSON has more.
const MOST_SHOWN: usize = 15;

fn suggested(disk: &Disk, scan: &Scan) -> String {
    let mut text = String::new();
    let changes = scan.changes_since_scan.as_ref();
    let is_unread = changes.is_some_and(|changes| changes.error.is_some());
    let mut list = |title: &str, all: &Suggestions| {
        if all.largest.is_empty() {
            return;
        }
        let _ = writeln!(text, "\n{title}");
        for one in all.largest.iter().take(MOST_SHOWN) {
            let back = match one.way_back {
                WayBack::Download => ", download again",
                WayBack::Rebuild => ", build again",
                WayBack::Unknown => "",
            };
            let changed = since(disk.now_ms, one.changed_at_ms);
            let path = marked(&one.path, one.since_scan.as_ref());
            line(&mut text, &shown(&one.total), 0, &path);
            let _ = write!(text, "{:>14}changed {changed}{back}", "");
            if let Some(freed) = one.at_least_freed_bytes {
                // What was so then does not say what is left to delete.
                let becomes = match one.since_scan.is_some() || is_unread {
                    false => "becomes",
                    true => "would have become",
                };
                let _ = write!(text, ", at least {} {becomes} free", size(freed));
                let own = one
                    .total
                    .disk_bytes
                    .saturating_sub(one.linked_elsewhere_bytes);
                let shared = own.saturating_sub(freed);
                if shared > 0 {
                    let _ = write!(text, ", {} can belong to a clone too", size(shared));
                }
            }
            text.push('\n');
        }
        let hidden = all.largest.iter().skip(MOST_SHOWN);
        let bytes = hidden.clone().map(|one| one.total.disk_bytes).sum::<u64>();
        let (count, bytes) = (
            hidden.count() as u64 + all.others,
            bytes + all.others_disk_bytes,
        );
        if count > 0 {
            line(&mut text, &size(bytes), 0, &format!("({count} more)"));
        }
        if let Some(freed) = all.at_least_freed_bytes {
            let becomes = match changes.is_none_or(ChangesSinceScan::is_as_seen) {
                true => "becomes",
                false => "would have become",
            };
            let freed = size(freed);
            let _ = writeln!(text, "Of all of these, at least {freed} {becomes} free");
        }
    };
    list("Can be made or downloaded again", &scan.suggestions);
    list(
        "Not known if these can be missed; look at them first",
        &scan.caches,
    );
    let can_free = [&scan.suggestions, &scan.caches]
        .iter()
        .any(|all| all.at_least_freed_bytes > Some(0));
    match scan.snapshots {
        Some(0) => {}
        Some(count) => {
            let _ = writeln!(
                text,
                "\nSnapshots: {count}. What they hold stays in use until they are gone"
            );
        }
        None if can_free => text += "\nSnapshot count unknown. Snapshots may delay freeing space\n",
        None => {}
    }
    text
}

fn more(scan: &Scan) -> String {
    let mut text = String::new();
    if !scan.largest_files.is_empty() {
        text += "\nLargest files\n";
        for file in &scan.largest_files {
            let path = marked(&file.path, file.since_scan.as_ref());
            line(&mut text, &size(file.disk_bytes), 0, &path);
        }
    }
    let mut list = |title: &str, listed: &Listed| {
        if listed.paths.is_empty() {
            return;
        }
        let _ = writeln!(text, "\n{title}");
        for path in &listed.paths {
            let _ = writeln!(text, "  {}", printable(path));
        }
        if listed.others > 0 {
            let _ = writeln!(text, "  and {} more", listed.others);
        }
    };
    list("Other disks, which were left out", &scan.mount_points);
    list("Folders that could not be read", &scan.unread);
    text
}
