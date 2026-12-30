use std::fmt::Write as _;
use std::str::FromStr;

use fleet::error::{Error, ErrorCode, printable};
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::worktree::{Proof, PullRequest, Reason, Size, Verdict, Worktree};
use fleet::model::{
    ChangesSinceScan, CheckoutId, Merge, MergeState, SinceScan, SourceState, Staged, Unsaved,
    UnsavedKind, Wish,
};
use fleet::worktrees::backup::{BackupSeen, Backups};
use fleet::worktrees::changes::{ChangeList, WorktreeChanges};
use fleet::worktrees::{List, Worktrees};
use lexopt::{Arg, ValueExt as _};

use super::look::{Place, ask, changes as changes_since, fit, look, mark, since, size, state};
use super::operate::{How, carry_out};
use super::projects::configured;
use super::{Reply, config, once, usage};

/// `fleet worktrees saved`. The exit code is 1 if one of them could not be read. One that
/// went away with its project is no error, or this would never be 0 again.
fn saved(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let mut place = Place::default();
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    ask(place, &Question::Backups, json, |seen, title| {
        let Seen::Backups(seen) = seen else {
            return Err(mixed_up());
        };
        let mut reply = Reply::new(&seen, title.to_owned() + &backups(&seen))?;
        let mut problems = seen.backups.iter().filter_map(|one| one.problem.as_ref());
        reply.exit = u8::from(problems.any(|e| e.code != ErrorCode::MissingFile));
        Ok(reply)
    })
}

/// `fleet worktrees save` and `fleet worktrees restore`.
fn change<T: FromStr<Err = Error>>(
    mut args: lexopt::Parser,
    expected: &str,
    wish: impl FnOnce(T) -> Wish,
    json: bool,
) -> Result<Reply, Error> {
    let (mut place, mut id, mut how) = (Place::default(), None::<T>, How::default());
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("dry-run") => how.dry_run()?,
            Arg::Long("review") => how.review(json)?,
            Arg::Long("yes") => how.yes(&mut args)?,
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Value(value) => once(&mut id, "ID", value.parse().map_err(usage)?)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    let id = id.ok_or_else(|| usage(expected))?;
    carry_out(place, &wish(id), &how, json)
}

/// `fleet worktrees changes`. The exit code is 1 if nobody can tell.
fn changes(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut worktree) = (Place::default(), None::<CheckoutId>);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Value(id) => once(&mut worktree, "ID", id.parse().map_err(usage)?)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    let worktree = worktree.ok_or_else(|| usage("expected 'fleet worktrees changes ID'"))?;
    let question = Question::WorktreeChanges { worktree };
    ask(place, &question, json, |seen, title| {
        let Seen::WorktreeChanges(seen) = seen else {
            return Err(mixed_up());
        };
        let mut reply = Reply::new(&seen, title.to_owned() + &unsaved(&seen))?;
        reply.exit = u8::from(seen.changes.has_failed());
        Ok(reply)
    })
}

/// `fleet worktrees remove`.
fn remove(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut how, mut worktrees) = (Place::default(), How::default(), Vec::new());
    let mut proof = None;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Long("dry-run") => how.dry_run()?,
            Arg::Long("review") => how.review(json)?,
            Arg::Long("yes") => how.yes(&mut args)?,
            Arg::Long("merged-pull-request") if proof.is_none() => proof = Some(Proof::Merged),
            Arg::Long("closed-pull-request") if proof.is_none() => proof = Some(Proof::Closed),
            Arg::Long("integrated-pull-request") if proof.is_none() => {
                proof = Some(Proof::Integrated);
            }
            Arg::Value(id) => worktrees.push(id.parse().map_err(usage)?),
            other => return Err(usage(other.unexpected())),
        }
    }
    if worktrees.is_empty() {
        return Err(usage("expected 'fleet worktrees remove ID...'"));
    }
    let wish = Wish::RemoveWorktrees { worktrees, proof };
    carry_out(place, &wish, &how, json)
}

/// `fleet worktrees` only shows what is stored. With `--refresh` it looks first. The
/// exit code is 1 if a source as a whole could not be read.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut refresh, mut pull_requests) = (Place::default(), false, false);
    let mut is_first = true;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Value(action) if action == "changes" && is_first => return changes(args, json),
            Arg::Value(action) if action == "remove" && is_first => return remove(args, json),
            Arg::Value(action) if action == "saved" && is_first => return saved(args, json),
            Arg::Value(action) if action == "save" && is_first => {
                let wish = |worktree| Wish::SaveWorktree { worktree };
                return change(args, "expected 'fleet worktrees save ID'", wish, json);
            }
            Arg::Value(action) if action == "restore" && is_first => {
                let wish = |backup| Wish::RestoreWorktree { backup };
                return change(
                    args,
                    "expected 'fleet worktrees restore BACKUP'",
                    wish,
                    json,
                );
            }
            Arg::Long("refresh") if !refresh => refresh = true,
            Arg::Long("pull-requests") if !pull_requests => pull_requests = true,
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            other => return Err(usage(other.unexpected())),
        }
        is_first = false;
    }
    if pull_requests && !refresh {
        return Err(usage("--pull-requests is only for --refresh"));
    }
    let mut own = Vec::new();
    if refresh && !place.has_target() {
        own = match configured()? {
            Ok(folders) => folders,
            Err(checked) => return config::reply(&checked),
        };
    }
    let question = |target: Option<&fleet::model::DesiredTarget>| Question::Worktrees {
        refresh,
        roots: match (refresh, target) {
            (true, Some(target)) => target.projects.clone(),
            _ => own,
        },
        pull_requests,
    };
    place.find(|root, spot, title| {
        let Seen::Worktrees(seen) = look(root, &spot, question, json)? else {
            return Err(mixed_up());
        };
        let mut reply = Reply::new(&seen, title.to_owned() + &text(&seen))?;
        let has_failed = seen.worktrees.as_ref().is_some_and(|s| s.has_failed())
            || [&seen.tasks, &seen.processes]
                .into_iter()
                .flatten()
                .any(|source| source.has_failed());
        reply.exit = u8::from(has_failed);
        Ok(reply)
    })
}

fn text(seen: &Worktrees) -> String {
    let Some(source) = &seen.worktrees else {
        return "Nobody looked at the worktrees yet. Add --refresh to do that.\n".into();
    };
    let mut text = String::new();
    if let Some(list) = source.data() {
        text += &table(list, seen.now_ms, source.read_at_ms());
    }
    text += &state("\nWorktrees", source);
    // Most people do not have this app, and that is nothing to tell each time.
    let tasks = seen.tasks.as_ref();
    if let Some(tasks) = tasks.filter(|tasks| tasks.state() != SourceState::Absent) {
        text += &state("\nTasks", tasks);
    }
    if let Some(processes) = &seen.processes {
        text += &state("\nPrograms", processes);
    }
    text
}

fn backups(seen: &Backups) -> String {
    if seen.backups.is_empty() {
        return "Fleet made no backup of a worktree here.\n".into();
    }
    let mut text = String::new();
    for BackupSeen {
        backup,
        saved_at_ms,
        folder,
        path,
        contents,
        problem,
    } in &seen.backups
    {
        let when = saved_at_ms.map(|at| format!("saved {}", since(seen.now_ms, at)));
        let when = when.unwrap_or("nobody can tell when".into());
        let _ = writeln!(text, "{backup}  {when}");
        for (name, value) in [("From: ", path), ("Is in:", folder)] {
            if let Some(value) = value {
                let _ = writeln!(text, "    {name} {}", printable(value));
            }
        }
        if let Some(contents) = contents {
            let (left, all) = (contents.left, contents.changes);
            let _ = match left {
                0 => writeln!(
                    text,
                    "    Holds: nothing to put back. All {all} were put back, or never moved"
                ),
                _ => {
                    let bytes = size(contents.left_bytes);
                    writeln!(text, "    Holds: {left} of {all} changes, {bytes}")
                }
            };
        }
        if let Some(e) = problem {
            let _ = writeln!(text, "    {}: {e}", e.code);
        }
    }
    if seen.left_out > 0 {
        let _ = writeln!(
            text,
            "{} older ones do not fit in this list.",
            seen.left_out
        );
    }
    text
}

fn unsaved(seen: &WorktreeChanges) -> String {
    let mut text = format!("{}\n", printable(&seen.path));
    if let Some(list) = seen.changes.data() {
        let ChangeList {
            branch,
            head,
            changes,
            left_out,
            disk_bytes,
            hidden,
        } = list;
        let count = changes.len() + *left_out as usize;
        let commit = head.as_deref().unwrap_or("no commit yet");
        let commit = printable(commit.get(..12).unwrap_or(commit));
        let _ = match branch {
            Some(branch) => writeln!(text, "Compared with {commit} on {}", printable(branch)),
            None => writeln!(text, "Compared with {commit}, without a branch"),
        };
        match count {
            0 if hidden.count > 0 => {}
            0 => {
                text += "\nGit knows of no file in it that is in no commit, other than what can be made again.\n"
            }
            _ => {
                let _ = writeln!(text, "\n{:<10}  {:>10}  Path", "What", "Size");
                changes.iter().for_each(|one| text += &unsaved_row(one));
                let _ = writeln!(text, "\n{count} in no commit, {}", size(*disk_bytes));
            }
        }
        if let Some(first) = hidden.first.first() {
            let _ = writeln!(
                text,
                "\nGit does not say what changed in {} of the files and submodules. The first is \
                 {}",
                hidden.count,
                printable(first)
            );
        }
    }
    text + &state("\nChanges", &seen.changes)
}

fn unsaved_row(one: &Unsaved) -> String {
    let what = match one.kind {
        UnsavedKind::Changed => "changed",
        UnsavedKind::Deleted => "deleted",
        UnsavedKind::New => "new",
        UnsavedKind::Ignored => "ignored",
        UnsavedKind::Conflicted => "conflicted",
    };
    let staged = match one.staged {
        Staged::No => "",
        Staged::Yes => "  (staged)",
        Staged::Other => "  (another version is staged)",
    };
    let bytes = one.disk_bytes.map_or("-".into(), size);
    let slash = if one.is_folder { "/" } else { "" };
    let path = printable(&one.path);
    format!("{what:<10}  {bytes:>10}  {path}{slash}{staged}\n")
}

/// A candidate for a fresh proof, never permission to delete.
fn confirmation_option(one: &Worktree) -> Option<&'static str> {
    let Verdict::Protected { reasons } = &one.verdict else {
        return None;
    };
    match reasons.as_slice() {
        [Reason::ClosedPullRequest]
        | [Reason::ClosedPullRequest, Reason::IntegratedPullRequest] => {
            Some("--closed-pull-request")
        }
        [Reason::IntegratedPullRequest] => Some("--integrated-pull-request"),
        _ => None,
    }
}

fn table(list: &List, now_ms: u64, read_at_ms: u64) -> String {
    let count = list.worktrees.len() + list.left_out as usize;
    let worktrees = if count == 1 { "worktree" } else { "worktrees" };
    let mut text = format!(
        "{count} {worktrees}, seen {}, of the projects of {}\n",
        since(now_ms, read_at_ms),
        since(now_ms, list.projects_read_at_ms)
    );
    let is_gone = |one: &&Worktree| one.since_scan.as_ref().is_some_and(SinceScan::is_gone);
    let (gone, there): (Vec<_>, Vec<_>) = list.worktrees.iter().partition(is_gone);
    let changes = list.changes_since_scan.as_ref();
    // What nobody could read can be about any of them.
    let is_unread = changes.is_some_and(|changes| changes.error.is_some());
    // The verdict is from before that.
    let is_other = |one: &Worktree| {
        one.since_scan.is_some()
            || is_unread && (one.verdict.is_removable() || confirmation_option(one).is_some())
    };
    let (other, same): (Vec<_>, Vec<_>) = there.into_iter().partition(|one| is_other(one));
    let (free, kept): (Vec<_>, Vec<_>) =
        same.into_iter().partition(|one| one.verdict.is_removable());
    let (confirm, kept): (Vec<_>, Vec<_>) = kept
        .into_iter()
        .partition(|one| confirmation_option(one).is_some());
    for (title, rows, needs_proof) in [
        ("Can go", free, false),
        ("Can go with confirmation", confirm, true),
        ("Stays", kept, false),
        ("Look again", other, false),
        ("Gone", gone, false),
    ] {
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(
            text,
            "\n{:<12}  {:>10}  {:<16}  {:<20}  {title}",
            "ID", "Size", "Project", "Branch"
        );
        for one in &rows {
            text += &row(one, needs_proof);
        }
        if needs_proof {
            let _ = writeln!(
                text,
                "\nCandidates: {}. Fleet checks GitHub again. Use the option shown with --dry-run before confirming.",
                rows.len()
            );
        }
    }
    if list.removable > 0 {
        let Size {
            disk_bytes,
            shared_bytes,
            is_at_least,
        } = list.removable_size;
        let at_least = if is_at_least { "at least " } else { "" };
        let (can, take) = match changes.is_none_or(ChangesSinceScan::is_as_seen) {
            false => ("could", "took"),
            true => ("can", "take"),
        };
        let _ = write!(
            text,
            "\n{} {can} go. Together they {take} {at_least}{}",
            list.removable,
            size(disk_bytes)
        );
        if let Some(shared) = shared_bytes.filter(|shared| *shared > 0) {
            let alone = disk_bytes.saturating_sub(shared);
            let _ = write!(text, ", of which {} is not shared with a copy", size(alone));
        }
        text.push_str(".\n");
        let is_blind = |one: &Worktree| {
            let processes = one.facts.processes;
            !is_other(one)
                && one.verdict.is_removable()
                && processes.is_none_or(|p| !p.has_other_users)
        };
        if list.worktrees.iter().any(is_blind) {
            text += "Fleet cannot see here whether a program of another user works in one of \
                     these.\n";
        }
    }
    text + &changes_since(list.changes_since_scan.as_ref())
}

fn row(one: &Worktree, needs_proof: bool) -> String {
    let bytes = one.size.map_or("?".into(), |bytes| size(bytes.disk_bytes));
    let branch = match (&one.branch, &one.head) {
        (Some(branch), _) => printable(branch),
        (None, Some(_)) => "(detached)".into(),
        (None, None) => "?".into(),
    };
    let note = match (&one.verdict, &one.facts.pull_request) {
        (
            Verdict::Removable,
            Some(PullRequest::Merged {
                repository, number, ..
            }),
        ) => format!(
            "merged on GitHub, #{number} in {}: --merged-pull-request",
            printable(repository)
        ),
        (Verdict::Removable, _) => merged(&one.facts.merge).into(),
        // The word for the reason does not say that the work is not merged.
        (Verdict::Protected { reasons }, Some(PullRequest::Closed { repository, number })) => {
            let repository = printable(repository);
            format!("{} (not merged, #{number} in {repository})", short(reasons))
        }
        (Verdict::Protected { reasons }, _) => short(reasons),
    };
    let note = match confirmation_option(one) {
        Some(option) if needs_proof => format!("{note}: {option}"),
        _ => note,
    };
    let line = format!(
        "{:<12}  {bytes:>10}  {}  {}  {note}",
        one.id,
        fit(&printable(&one.project_name), 16),
        fit(&branch, 20),
    );
    let mut text = format!(
        "{}{}\n{:>14}{}\n",
        line.trim_end(),
        mark(one.since_scan.as_ref()),
        "",
        printable(&one.path)
    );
    let integration = one.facts.integration.as_ref().map(ToString::to_string);
    for told in one.facts.told_of_use().into_iter().chain(integration) {
        let _ = writeln!(text, "{:>14}{told}.", "");
    }
    text
}

/// Why it is known that the work is somewhere else.
fn merged(merge: &Merge) -> &'static str {
    match (merge.state, merge.is_unused) {
        (MergeState::Ancestor, Some(true)) => "never used",
        (MergeState::SameResult, _) => "merged, as other commits",
        _ => "merged",
    }
}

/// The most reasons on one line. JSON has all of them.
const MOST: usize = 4;

fn short(reasons: &[Reason]) -> String {
    let names = reasons.iter().take(MOST).map(Reason::to_string);
    let mut names: Vec<_> = names.collect();
    if reasons.len() > MOST {
        names.push(format!("{} more", reasons.len() - MOST));
    }
    names.join(", ")
}
