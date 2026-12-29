use std::env::var_os;
use std::fmt::Write as _;
use std::path::Path;
use std::ptr;

use fleet::attention::{
    About, Ago, Attended, AttendedCheckout, Checkouts, Finding, NeedsAttention, Reason, Scope,
    Severity, SourceName, Trouble, Unknown, Verdict, What, look,
};
use fleet::error::{Error, printable};
use fleet::look::Here;
use fleet::measure::clock;
use fleet::model::{Desired, GitOperation, TargetId};
use fleet::remote::LIMIT;
use lexopt::Arg;

use super::look::{Place, Spot, size};
use super::status::{ago, percentage, sentence};
use super::{Reply, usage};

/// `docs/contracts.md` promises these. Errors use lower ones.
const FOUND: u8 = 10;
const UNKNOWN: u8 = 11;

/// `fleet attention`. What it finds is no error, and neither is a computer that gives no
/// answer.
pub fn run(mut args: lexopt::Parser) -> Result<Reply, Error> {
    let (mut place, mut is_all) = (Place::default(), false);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("all") if !is_all => is_all = true,
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    if is_all && place.has_target() {
        return Err(usage(
            "--all is about every computer, so it does not go with --target",
        ));
    }
    if is_all {
        return place.find_with_config(|root, _, _, desired| reply(root, About::All(desired)));
    }
    if !place.has_target() {
        if place.has_config() {
            return Err(usage("--config is only for --target and --all"));
        }
        return place.find(|root, _, _| reply(root, About::Here));
    }
    place.find_with_config(|root, spot, _, desired| match name(&spot, desired) {
        Some(id) => reply(root, About::One(desired, id)),
        None => reply(root, About::Here),
    })
}

/// The target that was asked for, also if it is this computer.
fn name<'a>(spot: &Spot<'a>, desired: &'a Desired) -> Option<&'a TargetId> {
    let about = match spot {
        Spot::There(_, id, _) => return Some(id),
        Spot::Here(about) => (*about)?,
    };
    let mut all = desired.targets.iter();
    all.find(|(_, one)| ptr::eq(*one, about)).map(|(id, _)| id)
}

fn reply(root: &Path, about: About<'_>) -> Result<Reply, Error> {
    let home = var_os("HOME");
    let here = Here {
        root,
        home: home.as_deref().map(Path::new),
        clock,
        places: None,
    };
    let seen = look(about, &here, LIMIT)?;
    let mut reply = Reply::new(&seen, text(&seen))?;
    reply.exit = match seen.verdict {
        Verdict::Clear => 0,
        Verdict::Found => FOUND,
        Verdict::Unknown => UNKNOWN,
    };
    Ok(reply)
}

/// The most severe first, whichever computer it is about. Then what nobody knows.
fn text(seen: &NeedsAttention) -> String {
    let mut all: Vec<_> = seen
        .computers
        .iter()
        .flat_map(|one| one.findings.iter().map(move |finding| (one, finding)))
        .collect();
    all.sort_by_key(|(_, finding)| finding.severity);
    let mut text: String = all.into_iter().map(|(one, it)| found(one, it)).collect();
    let unknown: String = seen.computers.iter().map(not_known).collect();
    if !unknown.is_empty() {
        let space = if text.is_empty() { "" } else { "\n" };
        let _ = write!(text, "{space}Not known:\n{unknown}");
    }
    if seen.verdict == Verdict::Clear {
        text += match seen.computers.len() {
            1 => "Nothing needs attention.\n",
            _ => "Nothing needs attention on any computer.\n",
        };
    }
    text
}

fn title(one: &Attended) -> String {
    match (&one.target, one.is_here) {
        (Some(id), true) => format!("{id} (this computer)"),
        (Some(id), false) => id.to_string(),
        (None, _) => "this computer".into(),
    }
}

fn plural(count: usize, one: &str) -> String {
    match count {
        1 => format!("1 {one}"),
        count => format!("{count} {one}s"),
    }
}

fn found(one: &Attended, finding: &Finding) -> String {
    let severity = match finding.severity {
        Severity::Critical => "Critical",
        Severity::Warning => "Warning",
        Severity::Information => "Information",
    };
    let seen = format!("seen {}", ago(finding.age_ms));
    let (line, items, left_out) = match &finding.what {
        What::ComputerNotReachable(it) => (trouble("not reachable", it), Vec::new(), 0),
        What::ComputerNotPaired(it) => (trouble("not paired", it), Vec::new(), 0),
        What::ComputerNotMeasured(it) => {
            let failed = format!("could not be measured {}", ago(finding.age_ms));
            (trouble(&failed, it), Vec::new(), 0)
        }
        What::ComputerError(it) => (trouble("something is wrong", it), Vec::new(), 0),
        What::DiskAlmostFull(disk) => {
            let free = size(disk.total_bytes() - disk.used_bytes());
            let (total, share) = (size(disk.total_bytes()), percentage(disk.share()));
            let line = format!("{free} free of {total} on the disk ({share} used), {seen}");
            (line, Vec::new(), 0)
        }
        What::ServicesFailed(it) => {
            let items = it.services.iter().map(|service| {
                let exit = service.last_exit;
                let exit = exit.map_or(String::new(), |exit| format!(", exit {exit}"));
                format!(
                    "{}{exit}, {}",
                    printable(&service.name),
                    scope(service.scope)
                )
            });
            let items: Vec<_> = items.collect();
            let count = items.len() + it.left_out as usize;
            let line = format!("{} failed, {seen}", plural(count, "service"));
            (line, items, it.left_out)
        }
        What::TimersFailed(it) => {
            let items = it.timers.iter().map(|timer| {
                let starts = timer.starts.as_deref().map(printable);
                let starts = starts.map_or(String::new(), |unit| format!(", starts {unit}"));
                let last = timer.last_age_ms;
                let last = last.map_or(String::new(), |age| {
                    format!(", went off {}", ago(Some(age)))
                });
                let name = printable(&timer.name);
                format!("{name}{starts}{last}, {}", scope(timer.scope))
            });
            let items: Vec<_> = items.collect();
            let count = items.len() + it.left_out as usize;
            let line = format!("{} failed, {seen}", plural(count, "timer"));
            (line, items, it.left_out)
        }
        What::DockerNotResponding(it) => {
            let line = format!("Docker does not respond, {seen}. {}", sentence(&it.error));
            (line + &others(it.other_errors), Vec::new(), 0)
        }
        What::Conflicted(it) => {
            let items = it.checkouts.iter().map(|one| checkout(one, conflicts(one)));
            (count(it, "conflicts", &seen), items.collect(), it.left_out)
        }
        What::Unpushed(it) => {
            let items = it.checkouts.iter().map(|one| checkout(one, unpushed(one)));
            let what = "commits that were not pushed";
            (count(it, what, &seen), items.collect(), it.left_out)
        }
    };
    let mut text = format!("{severity}: {}: {line}\n", title(one));
    for item in items {
        let _ = writeln!(text, "  {item}");
    }
    if left_out > 0 {
        let _ = writeln!(
            text,
            "  and {left_out} more, which do not fit in one answer"
        );
    }
    text
}

fn trouble(what: &str, it: &Trouble) -> String {
    let last = match it.last_measured {
        None => "It was never measured".into(),
        Some(Ago { age_ms }) => format!("Last measured {}", ago(age_ms)),
    };
    format!(
        "{what}. {}. {last}",
        sentence(&it.error).trim_end_matches('.')
    )
}

fn others(count: u32) -> String {
    match count {
        0 => String::new(),
        count => format!(" (and {})", plural(count as usize, "other problem")),
    }
}

fn scope(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "of this user",
        Scope::System => "of the computer",
    }
}

fn count(it: &Checkouts, what: &str, seen: &str) -> String {
    let least = |can_be_more| if can_be_more { "at least " } else { "" };
    let checkouts = plural(it.checkouts.len() + it.left_out as usize, "checkout");
    let projects = plural(it.projects as usize, "project");
    let (first, second) = (
        least(it.can_be_more_checkouts),
        least(it.can_be_more_projects),
    );
    format!("{first}{checkouts} of {second}{projects} with {what}, {seen}")
}

fn checkout(one: &AttendedCheckout, what: String) -> String {
    let branch = match (&one.branch, one.is_detached) {
        (Some(branch), _) => format!(", on {}", printable(branch)),
        (None, true) => ", detached".into(),
        (None, false) => String::new(),
    };
    let not_seen = match one.not_seen {
        None => String::new(),
        Some(Ago { age_ms: None }) => ", not in the last scan".into(),
        Some(Ago { age_ms }) => format!(", not in the last scan, last seen {}", ago(age_ms)),
    };
    format!("{}{branch}{what}{not_seen}", printable(&one.path))
}

fn conflicts(one: &AttendedCheckout) -> String {
    let files = plural(one.conflicted.unwrap_or(0) as usize, "file");
    let during = match one.operation {
        None => "",
        Some(GitOperation::Merge) => " in a merge",
        Some(GitOperation::Rebase) => " in a rebase",
        Some(GitOperation::ApplyMailbox) => " in a 'git am'",
        Some(GitOperation::CherryPick) => " in a cherry-pick",
        Some(GitOperation::Revert) => " in a revert",
        Some(GitOperation::Bisect) => " in a bisect",
    };
    let names = one.conflicted_files.iter().flatten();
    let names: Vec<_> = names.map(|name| printable(name)).collect();
    let names = match names.is_empty() {
        true => String::new(),
        false => format!(": {}", names.join(", ")),
    };
    format!(", {files}{during}{names}")
}

fn unpushed(one: &AttendedCheckout) -> String {
    let upstream = one.upstream.as_ref();
    let ahead = upstream.and_then(|up| up.ahead.map(|ahead| (up, ahead)));
    ahead.map_or(String::new(), |(up, ahead)| {
        let commits = plural(ahead as usize, "commit");
        format!(", {commits} ahead of {}", printable(&up.name))
    })
}

fn not_known(one: &Attended) -> String {
    let findings = one.findings.iter();
    let mut told: Vec<&Error> = findings.filter_map(|it| it.what.error()).collect();
    let mut text = String::new();
    for it in &one.unknown {
        let _ = write!(text, "  {}: {}", title(one), missing(it, one));
        // The same error is often behind several of them, and once is enough.
        match &it.error {
            Some(error) if !told.contains(&error) => {
                told.push(error);
                let _ = write!(text, ". {}{}", sentence(error), others(it.other_errors));
            }
            _ => text += &others(it.other_errors),
        }
        text.push('\n');
    }
    text
}

/// What is not known, why, and what would help.
fn missing(it: &Unknown, one: &Attended) -> String {
    let (name, command) = match it.source {
        SourceName::Measurements => ("measurements", "status"),
        SourceName::Projects => ("projects", "projects"),
        SourceName::Services => ("services, timers and Docker", ""),
        SourceName::Docker => ("Docker", ""),
        SourceName::UserServices => ("services of this user", ""),
        SourceName::SystemServices => ("services of the computer", ""),
        SourceName::UserTimers => ("timers of this user", ""),
        SourceName::SystemTimers => ("timers of the computer", ""),
        SourceName::Preferences => ("which projects are hidden or parked", ""),
    };
    let target = match &one.target {
        Some(id) if !one.is_here => format!(" --target {id}"),
        _ => String::new(),
    };
    let help = match command {
        "" => String::new(),
        command => format!(". Run 'fleet {command}{target} --refresh' to look now"),
    };
    let why = match (it.reason, command) {
        (Reason::Missing, "") => ", because the Fleet there is too old to tell".into(),
        (Reason::Missing, _) => format!(", because nobody looked yet{help}"),
        (Reason::TooOld, _) => format!(", because the last look was {}{help}", ago(it.age_ms)),
        (Reason::Failed, _) => " could not be read".into(),
        (Reason::Partial, _) => " could not be read completely".into(),
        // Stored, so the computer can be there again.
        (Reason::NotReachable, "status") => {
            ", because it did not answer the last time that somebody measured".into()
        }
        (Reason::NotCompared, _) => format!(
            ", because nothing tells whether all commits were pushed. \
             'fleet projects{target}' shows which have no branch to compare with"
        ),
        (Reason::NotReachable, _) => ", because it did not answer".into(),
        (Reason::NotAsked, _) => ", because it was not asked".into(),
    };
    format!("{name}{why}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use fleet::contract::decode;

    #[test]
    fn the_text_begins_with_the_worst_and_ends_with_what_nobody_knows() {
        let example = include_bytes!("../../tests/client/attention.json");
        let mut seen: NeedsAttention = decode(example).unwrap();
        let expected = "\
Critical: desk (this computer): 5.0 GiB free of 100.0 GiB on the disk (95.0% used), seen 6 s ago
Warning: desk (this computer): 1 service failed, seen 0 s ago
  com.example.nightly, exit 3, of the computer
Warning: desk (this computer): 1 timer failed, seen 0 s ago
  broken, starts broken.service, went off 2 days ago, of the computer
Warning: desk (this computer): Docker does not respond, seen 0 s ago. For people
Warning: desk (this computer): 1 checkout of 1 project with conflicts, seen 2 min ago
  /home/example/Projects/shop, on main, 3 files in a merge: src/cart.ts, src/price.ts
Information: desk (this computer): 2 checkouts of 1 project with commits that were not pushed, \
seen 2 min ago
  /home/example/Projects/shop, on main, 2 commits ahead of origin/main
  /disk/other/shop, on side, 1 commit ahead of origin/side, not in the last scan
Information: laptop: not reachable. For people. Last measured 2 h ago

Not known:
  desk (this computer): services of this user could not be read completely. For people
  desk (this computer): projects, because nothing tells whether all commits were pushed. \
'fleet projects' shows which have no branch to compare with
  laptop: measurements, because the last look was 2 h ago. \
Run 'fleet status --target laptop --refresh' to look now
  laptop: services, timers and Docker, because it did not answer
  laptop: projects, because it did not answer
";
        assert_eq!(text(&seen), expected);

        // Its error is above already, but that there are others is not.
        seen.computers[1].unknown[1].other_errors = 1;
        let line = "services, timers and Docker, because it did not answer (and 1 other problem)\n";
        assert!(text(&seen).contains(line));

        for one in &mut seen.computers {
            one.findings.clear();
            one.unknown.clear();
        }
        seen.verdict = Verdict::Clear;
        assert_eq!(text(&seen), "Nothing needs attention on any computer.\n");
        seen.computers.truncate(1);
        assert_eq!(text(&seen), "Nothing needs attention.\n");
    }
}
