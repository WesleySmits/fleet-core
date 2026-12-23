use std::collections::BTreeMap;
use std::env::var_os;
use std::fmt::Write as _;

use fleet::config::Checked;
use fleet::error::{Error, printable};
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::{Attention, CheckoutId, CheckoutTasks, Listing, Project, SourceState, Tasks};
use fleet::plan;
use fleet::projects::Projects;
use fleet::store::state_root;
use lexopt::Arg;

use super::look::{Place, ask_about, since, state};
use super::{Reply, config, usage};

/// `fleet projects` only shows what is stored. With `--refresh` it looks first. The
/// exit code is 1 if a source as a whole could not be read.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut refresh) = (Place::default(), false);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("refresh") if !refresh => refresh = true,
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            other => return Err(usage(other.unexpected())),
        }
    }
    let mut own = Vec::new();
    if refresh && !place.has_target() {
        own = match configured()? {
            Ok(folders) => folders,
            Err(checked) => return config::reply(&checked),
        };
    }
    let question = |target: Option<&fleet::model::DesiredTarget>| Question::Projects {
        refresh,
        roots: match (refresh, target) {
            (true, Some(target)) => target.projects.clone(),
            _ => own,
        },
    };
    ask_about(place, question, json, |seen, title| {
        let Seen::Projects(projects) = seen else {
            return Err(mixed_up());
        };
        let mut reply = Reply::new(&projects, title.to_owned() + &text(&projects))?;
        let has_failed = projects.projects.as_ref().is_some_and(|s| s.has_failed())
            || projects.tasks.as_ref().is_some_and(|s| s.has_failed());
        reply.exit = u8::from(has_failed);
        Ok(reply)
    })
}

/// The folders that the configuration has for this computer, if there is one. With
/// problems in it nobody can tell, and looking elsewhere would forget projects.
fn configured() -> Result<Result<Vec<String>, Box<Checked>>, Error> {
    if !std::path::Path::new(&config::locate(None)?.path).exists() {
        return Ok(Ok(Vec::new()));
    }
    let checked = config::load(None)?;
    let Some(desired) = &checked.desired else {
        return Ok(Err(Box::new(checked)));
    };
    let root = state_root(|name| var_os(name))?;
    let here = desired
        .targets
        .iter()
        .filter(|(id, target)| target.route.is_none() && plan::is_here(&root, desired, id).is_ok());
    let lists: Vec<_> = here.map(|(_, target)| &target.projects).collect();
    match lists[..] {
        [] => Ok(Ok(Vec::new())),
        [first, ref others @ ..] if others.iter().all(|other| *other == first) => {
            Ok(Ok(first.clone()))
        }
        _ => Err(usage(
            "the configuration has more than one local target, each with other 'projects'; \
             use --target",
        )),
    }
}

fn text(seen: &Projects) -> String {
    let Some(source) = &seen.projects else {
        return "Nobody looked for projects yet. Add --refresh to do that.\n".into();
    };
    let mut text = String::new();
    if let Some(listing) = source.data() {
        let when = since(seen.now_ms, source.read_at_ms());
        let roots = listing.roots.iter().map(|root| printable(&root.path));
        let roots = roots.collect::<Vec<_>>().join(", ");
        let count = listing.projects.len();
        let projects = if count == 1 { "project" } else { "projects" };
        let _ = writeln!(text, "{count} {projects} in {roots}, seen {when}");
        table(
            &mut text,
            listing,
            seen.tasks.as_ref().and_then(|s| s.data()),
        );
    }
    if source.state() != SourceState::Complete {
        text.push('\n');
        text += &state("Projects", source);
    }
    // Most people do not have this app, and that is nothing to tell each time.
    let tasks = seen.tasks.as_ref();
    let quiet = [SourceState::Complete, SourceState::Absent];
    if let Some(tasks) = tasks.filter(|tasks| !quiet.contains(&tasks.state())) {
        text.push('\n');
        text += &state("Tasks", tasks);
    }
    text
}

fn table(text: &mut String, listing: &Listing, tasks: Option<&Tasks>) {
    let all = tasks.into_iter().flat_map(|tasks| &tasks.checkouts);
    let tasks: BTreeMap<_, _> = all.map(|t| (&t.checkout, t)).collect();
    let rows = listing.projects.iter().map(|p| Row::new(p, &tasks));
    let mut rows: Vec<_> = rows.collect();
    // The order by name stays within each group.
    rows.sort_by_key(|row| row.first);
    let (urgent, rest): (Vec<_>, Vec<_>) = rows.into_iter().partition(|row| row.first < u8::MAX);
    for (title, rows) in [("Needs attention", urgent), ("Nothing to do", rest)] {
        if rows.is_empty() {
            continue;
        }
        let _ = writeln!(
            text,
            "\n{:<12}  {:<20}  {:<16}  {:>9}  {:>5}  {title}",
            "ID", "Project", "Branch", "Checkouts", "Tasks"
        );
        for row in rows {
            let Row {
                project,
                branch,
                checkouts,
                tasks,
                notes,
                ..
            } = row;
            let line = format!(
                "{:<12}  {}  {}  {checkouts:>9}  {tasks:>5}  {}",
                project.id,
                fit(&printable(&project.name), 20),
                fit(&branch, 16),
                fit(&notes, 27)
            );
            let _ = writeln!(text, "{}", line.trim_end());
        }
    }
}

/// One project on one line.
struct Row<'a> {
    project: &'a Project,
    /// What weighs most, and `u8::MAX` if there is nothing. A task that waits for a
    /// person comes before all else.
    first: u8,
    branch: String,
    checkouts: u32,
    tasks: String,
    notes: String,
}

impl<'a> Row<'a> {
    fn new(project: &'a Project, tasks: &BTreeMap<&CheckoutId, &CheckoutTasks>) -> Self {
        let mut notes = Vec::new();
        let mut first = None;
        let own = project.checkouts.iter().filter_map(|c| tasks.get(&c.id));
        let (mut count, mut running, mut waiting) = (0_u64, 0_u64, 0_u64);
        for tasks in own {
            count += u64::from(tasks.tasks);
            running += u64::from(tasks.running);
            waiting += u64::from(tasks.waiting);
        }
        if waiting > 0 {
            first = Some(0);
            notes.push(format!("{waiting} waiting for you"));
        }
        if running > 0 {
            notes.push(format!("{running} at work"));
        }
        if !project.is_seen {
            notes.push("not seen now".to_owned());
        }
        for (reason, name) in REASONS {
            let with = project.checkouts.iter();
            let count = with.filter(|c| c.attention.contains(&reason)).count();
            if count > 0 {
                first = first.or(Some(1 + reason as u8));
                notes.push(format!("{count} {name}"));
            }
        }
        let is_known = project.is_seen && project.problems.is_empty();
        if !is_known {
            first = first.or(Some(1 + Attention::Unreadable as u8));
        }
        let main = project.checkouts.iter().find(|c| c.is_main);
        let branch = match main {
            Some(main) if main.is_detached => "(detached)".into(),
            Some(main) => main.branch.as_deref().map_or("?".into(), printable),
            None => "-".into(),
        };
        let shown = u32::try_from(project.checkouts.len()).unwrap_or(u32::MAX);
        Self {
            project,
            first: first.unwrap_or(u8::MAX),
            branch,
            checkouts: shown.saturating_add(project.checkouts_left_out),
            tasks: match count {
                0 => String::new(),
                count => count.to_string(),
            },
            notes: notes.join(", "),
        }
    }
}

const REASONS: [(Attention, &str); 10] = [
    (Attention::Conflicted, "conflicted"),
    (Attention::OperationInProgress, "halfway"),
    (Attention::Uncommitted, "uncommitted"),
    (Attention::Unpushed, "unpushed"),
    (Attention::UpstreamGone, "upstream gone"),
    (Attention::NoUpstream, "no upstream"),
    (Attention::NoRemote, "no remote"),
    (Attention::Detached, "detached"),
    (Attention::FolderMissing, "missing"),
    (Attention::Unreadable, "unread"),
];

/// Exactly this wide, and with a sign if something is gone.
fn fit(text: &str, width: usize) -> String {
    match text.chars().count() > width {
        true => text.chars().take(width - 1).chain(['…']).collect(),
        false => format!("{text:<width$}"),
    }
}

#[cfg(test)]
mod tests {
    use super::fit;

    #[test]
    fn a_text_that_is_too_long_shows_that() {
        assert_eq!(fit("één", 4), "één ");
        assert_eq!(fit("één twee", 4), "één…");
    }
}
