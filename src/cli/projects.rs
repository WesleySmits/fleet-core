use std::collections::BTreeMap;
use std::env::var_os;
use std::fmt::Write as _;

use fleet::config::Checked;
use fleet::error::{Error, printable};
use fleet::failure::Failure;
use fleet::look::{Question, Seen, mixed_up};
use fleet::model::{
    Attention, ByProject, CheckoutId, CheckoutTasks, Listing, Part, Preference, Project,
    ProjectState, SinceState, Source, SourceState, standing,
};
use fleet::plan;
use fleet::projects::prefer::{Shown, stored};
use fleet::store::state_root;
use lexopt::{Arg, ValueExt as _};

use super::look::{Place, changes, fit, look, since, state};
use super::status::sentence;
use super::{Reply, config, prefer, usage};

/// `fleet projects` only shows what is stored. With `--refresh` it looks first. The
/// exit code is 1 if a source as a whole could not be read. With a verb it changes
/// what a person wants of a project.
pub fn run(mut args: lexopt::Parser, json: bool) -> Result<Reply, Failure> {
    let (mut place, mut refresh, mut all) = (Place::default(), false, false);
    let mut words = Vec::new();
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("refresh") if !refresh => refresh = true,
            Arg::Long("all") if !all => all = true,
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Value(word) => words.push(word.string().map_err(usage)?),
            other => return Err(usage(other.unexpected()).into()),
        }
    }
    if let Some((verb, rest)) = words.split_first() {
        if refresh || all {
            return Err(usage("--refresh and --all are only for showing the list").into());
        }
        return prefer::run(place, verb, rest, json);
    }
    let mut own = Vec::new();
    if refresh && !place.has_target() {
        own = match configured()? {
            Ok(folders) => folders,
            Err(checked) => return Ok(config::reply(&checked)?),
        };
    }
    let question = |target: Option<&fleet::model::DesiredTarget>| Question::Projects {
        refresh,
        roots: match (refresh, target) {
            (true, Some(target)) => target.projects.clone(),
            _ => own,
        },
    };
    let reply = place.find(|root, spot, title| {
        let Seen::Projects(seen) = look(root, &spot, question, json)? else {
            return Err(mixed_up());
        };
        let shown = Shown::new(seen, stored(root, spot.other()));
        let mut reply = Reply::new(&shown, title.to_owned() + &text(&shown, all))?;
        reply.exit = u8::from(shown.has_failed());
        Ok(reply)
    });
    reply.map_err(Failure::told)
}

/// The folders that the configuration has for this computer, if there is one. With
/// problems in it nobody can tell, and looking elsewhere would forget projects.
pub fn configured() -> Result<Result<Vec<String>, Box<Checked>>, Error> {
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

fn text(seen: &Shown, all: bool) -> String {
    let mut text = match &seen.projects {
        Some(source) => found(seen, source, all),
        None => "Nobody looked for projects yet. Add --refresh to do that.\n".into(),
    };
    if let Some(e) = &seen.preferences_error {
        let _ = writeln!(
            text,
            "\nPreferences: could not be read, so none are used here\n  {}",
            sentence(e)
        );
    }
    text
}

fn found(seen: &Shown, source: &Source<Listing>, all: bool) -> String {
    let mut text = String::new();
    if let Some(listing) = source.data() {
        let when = since(seen.now_ms, source.read_at_ms());
        let roots = listing.roots.iter().map(|root| printable(&root.path));
        let roots = roots.collect::<Vec<_>>().join(", ");
        let count = listing.projects.len();
        let projects = if count == 1 { "project" } else { "projects" };
        let _ = writeln!(text, "{count} {projects} in {roots}, seen {when}");
        table(&mut text, listing, seen, all);
        text += &changes(listing.changes_since_scan.as_ref());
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

fn table(text: &mut String, listing: &Listing, seen: &Shown, all: bool) {
    let tasks = seen.tasks.as_ref().and_then(|source| source.data());
    let tasks = tasks.into_iter().flat_map(|tasks| &tasks.checkouts);
    let tasks: BTreeMap<_, _> = tasks.map(|t| (&t.checkout, t)).collect();
    let (none, default) = (ByProject::new(), Preference::default());
    let wanted = seen.preferences.as_ref().unwrap_or(&none);
    let rows = listing
        .projects
        .iter()
        .map(|p| Row::new(p, wanted.get(&p.id).unwrap_or(&default), &tasks));
    let mut rows: Vec<_> = rows.collect();
    // The order by name stays within each group.
    rows.sort_by_key(|row| (row.part, !row.is_pinned, row.first));
    let (hidden, shown): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .partition(|row| row.part == Part::Hidden && !all);
    for (part, title) in PARTS {
        let rows: Vec<_> = shown.iter().filter(|row| row.part == part).collect();
        if !rows.is_empty() {
            block(text, title, &rows);
        }
    }
    notes(text, &shown);
    if !hidden.is_empty() {
        let _ = writeln!(text, "\n{}", left_out(&hidden));
    }
}

const PARTS: [(Part, &str); 4] = [
    (Part::Attention, "Needs attention"),
    (Part::Rest, "Nothing to do"),
    (Part::Parked, "Parked"),
    (Part::Hidden, "Hidden"),
];

fn block(text: &mut String, title: &str, rows: &[&Row<'_>]) {
    let _ = writeln!(
        text,
        "\n{:<12}  {:<20}  {:<16}  {:>9}  {:>5}  {title}",
        "ID", "Project", "Branch", "Checkouts", "Tasks"
    );
    for row in rows {
        let line = format!(
            "{:<12}{} {}  {}  {:>9}  {:>5}  {}",
            row.project.id,
            if row.is_pinned { '*' } else { ' ' },
            fit(&printable(&row.project.name), 20),
            fit(&row.branch, 16),
            row.checkouts,
            row.tasks,
            fit(&row.notes, 27)
        );
        let _ = writeln!(text, "{}", line.trim_end());
    }
}

/// What does not fit in a column.
fn notes(text: &mut String, rows: &[Row<'_>]) {
    if rows.iter().any(|row| row.is_pinned) {
        text.push_str("\n* pinned\n");
    }
    for row in rows {
        if let Some(checkout) = row.lost {
            let why = match row.project.checkouts_left_out {
                0 => "is not there any more",
                _ => "is not there, or did not fit in the list",
            };
            let _ = writeln!(
                text,
                "\n{}: the preferred checkout {checkout} {why}, so the branch is that of the main one",
                row.project.id
            );
        }
    }
}

/// Hidden projects are never left out without a word.
fn left_out(rows: &[Row<'_>]) -> String {
    let mut text = match rows.len() {
        1 => "1 project is hidden".to_owned(),
        count => format!("{count} projects are hidden"),
    };
    let unread = rows.iter().filter(|row| row.is_unread).count();
    let waiting = rows.iter().filter(|row| row.is_waiting).count();
    if unread > 0 {
        let _ = write!(text, ", {unread} could not be read");
    }
    if waiting > 0 {
        let _ = write!(text, ", {waiting} with a task that waits for you");
    }
    text + "; --all shows them"
}

/// One project on one line.
struct Row<'a> {
    project: &'a Project,
    part: Part,
    is_pinned: bool,
    /// What weighs most, and `u8::MAX` if there is nothing. A task that waits for a
    /// person comes before all else.
    first: u8,
    is_waiting: bool,
    /// Whether something of it is not known.
    is_unread: bool,
    /// The checkout that the person chose, if that is not there.
    lost: Option<&'a CheckoutId>,
    branch: String,
    checkouts: u32,
    tasks: String,
    notes: String,
}

impl<'a> Row<'a> {
    fn new(
        project: &'a Project,
        preference: &'a Preference,
        tasks: &BTreeMap<&CheckoutId, &CheckoutTasks>,
    ) -> Self {
        let mut notes = Vec::new();
        let own = project.checkouts.iter().filter_map(|c| tasks.get(&c.id));
        let (mut count, mut running, mut waiting) = (0_u64, 0_u64, 0_u64);
        for tasks in own {
            count += u64::from(tasks.tasks);
            running += u64::from(tasks.running);
            waiting += u64::from(tasks.waiting);
        }
        if waiting > 0 {
            notes.push(format!("{waiting} waiting for you"));
            if preference.state == ProjectState::Parked {
                notes.push("parked".to_owned());
            }
        }
        if running > 0 {
            notes.push(format!("{running} at work"));
        }
        if !project.is_seen {
            notes.push("not seen now".to_owned());
        }
        // Before the reasons, because the end can be cut off.
        if project.checkouts_left_out > 0 {
            notes.push(format!("{} not shown", project.checkouts_left_out));
        }
        let marked = |state| {
            let marks = project.checkouts.iter().flat_map(|one| &one.since_scan);
            marks.filter(|mark| mark.state == state).count()
        };
        let gone = marked(SinceState::Gone);
        for (count, name) in [
            (gone, "gone since then"),
            (marked(SinceState::Changed), "changed since then"),
            (marked(SinceState::Unknown), "not certain"),
        ] {
            if count > 0 {
                notes.push(format!("{count} {name}"));
            }
        }
        let with = |reason| {
            let all = project.checkouts.iter().filter(|one| !one.is_gone());
            all.filter(|c| c.attention.contains(&reason)).count()
        };
        for (reason, name) in REASONS {
            let count = with(reason);
            if count > 0 {
                notes.push(format!("{count} {name}"));
            }
        }
        let is_read = project.is_seen && project.problems.is_empty();
        let first = match waiting {
            0 => project.reason().map(|reason| 1 + reason as u8),
            _ => Some(0),
        };
        let (standing, is_lost) = standing(project, preference.checkout.as_ref());
        let branch = match standing {
            Some(checkout) if checkout.is_detached => "(detached)".into(),
            Some(checkout) => checkout.branch.as_deref().map_or("?".into(), printable),
            None => "-".into(),
        };
        let shown = u32::try_from(project.checkouts.len() - gone).unwrap_or(u32::MAX);
        Self {
            project,
            part: Part::of(preference.state, waiting > 0, first.is_some()),
            is_pinned: preference.is_pinned,
            first: first.unwrap_or(u8::MAX),
            is_waiting: waiting > 0,
            is_unread: !is_read || with(Attention::Unreadable) > 0,
            lost: preference.checkout.as_ref().filter(|_| is_lost),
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
