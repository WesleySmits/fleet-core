use std::fmt::Write as _;

use fleet::error::{Error, ErrorCode, quoted};
use fleet::measure;
use fleet::model::{
    Digest, Kept, LinkName, PLAN_MS, Package, Plan, PlanAction, PlanBody, Refusal, Route, TargetId,
    kept_path,
};
use fleet::plan::{Answer, Outcome, propose, target};
use fleet::remote::{self, LIMIT};

use super::text::Text;
use super::{Reply, ask};

/// How many executable files the text names for each package.
const MAX_NAMED: usize = 5;

/// `fleet plan`. Stores a plan if there is something to do and all of it can be
/// done. It changes nothing outside Fleet's own state folder.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let expected = "fleet plan --target ID --select skill:NAME";
    ask::run(args, false, expected, |root, checked, desired, ask| {
        let sources = checked.folder.to_string_lossy();
        let route = target(desired, &ask.target)?.route.as_ref();
        let answer = match route {
            None => propose(root, desired, Some(&sources), ask, measure::clock)?,
            Some(_) => remote::plan(root, desired, &sources, ask, LIMIT)?,
        };
        reply(&answer, route)
    })
}

pub fn reply(answer: &Answer, route: Option<&Route>) -> Result<Reply, Error> {
    let text = there(&answer.target, route) + &text(answer);
    let mut reply = Reply::new(answer, text)?;
    if let Outcome::Refused(_) = answer.outcome {
        reply.exit = ErrorCode::NotManaged.exit_code();
    }
    Ok(reply)
}

/// The line above everything that is about another computer.
pub fn there(target: &TargetId, route: Option<&Route>) -> String {
    route.map_or(String::new(), |route| {
        format!("Computer: {target}, reached with 'ssh {}'\n", route.host)
    })
}

fn text(answer: &Answer) -> String {
    let (skill, product, target) = (&answer.skill, &answer.product, &answer.target);
    match &answer.outcome {
        Outcome::Planned(plan) => describe(plan, true).shown().to_owned(),
        Outcome::Unchanged(installed_as) => {
            let mut text = format!(
                "Nothing to change: {skill} and everything it requires is there for {product} on \
                 {target}.\n"
            );
            for package in installed_as {
                let (link, package, license) = (
                    package.link(),
                    ask::package(package),
                    quoted(&package.license),
                );
                let _ = writeln!(
                    text,
                    "  {link} has the right files, but they were installed as\n    \
                     {package}\n    license: {license}"
                );
            }
            text + "No plan was stored.\n"
        }
        Outcome::Refused(refusals) => {
            let what = format!("{skill} cannot be installed for {product} on {target}");
            refused(&what, refusals)
        }
    }
}

/// Why nothing can be done.
pub fn refused(what: &str, refusals: &[Refusal]) -> String {
    let mut text = format!("{what}:\n");
    for refusal in refusals {
        let (path, reason) = (quoted(&refusal.path), &refusal.reason);
        let _ = writeln!(text, "  {path}\n    {}: {reason}", reason.code);
    }
    text + "Nothing was changed and no plan was stored.\n"
}

/// What a person approves. It uses only what is in the plan, and says what it
/// leaves out. A plan that is not stored cannot be carried out with its ID.
pub fn describe(plan: &Plan, is_stored: bool) -> Text {
    let body = &plan.body;
    let mut text = Text::from(format!(
        "Plan to {}\n\nFolder: {}\n",
        purpose(body),
        quoted(&body.folder.path)
    ));
    for change in &body.changes {
        let theirs = (change.foreign.as_deref(), change.kept.as_ref());
        let side = |tree| side(plan, &change.name, tree, theirs);
        let (now, then) = (side(&change.before), side(&change.after));
        let _ = writeln!(text, "  {}\n    now:  {now}\n    then: {then}", change.name);
    }
    if !body.relies_on.is_empty() {
        text += "Right already, and not changed:\n";
    }
    for link in &body.relies_on {
        let _ = writeln!(text, "  {}, tree {}", link.name, &link.tree.hex()[..12]);
    }
    let heading = match &body.action {
        PlanAction::Install => {
            let sources = plan.sources.as_deref().map(quoted);
            let sources = sources.unwrap_or_else(|| "on the computer that asked for this".into());
            format!("\nFolder with the sources: {sources}\nNew packages:\n")
        }
        PlanAction::Remove => String::new(),
        PlanAction::Rollback { .. } => "\nPackages that come back:\n".into(),
    };
    let after = body.changes.iter().filter_map(|change| {
        let tree = change.after.as_ref()?;
        body.package(&change.name, tree)
    });
    let after: String = after.map(contents).collect();
    let after = match after.is_empty() && !heading.is_empty() {
        true => "  none\n",
        false => &after,
    };
    text += &(heading + after);
    // All of this is about the plan itself. The same change gets another ID each time that
    // it is planned.
    let run = &plan.run.as_str()[..8];
    let _ = write!(
        text,
        "\nOwner: {owner}\nApproval: {owner} has to approve this",
        owner = body.owner
    );
    if is_stored {
        text.append(&Text::passing(format!(", with 'fleet apply {run}'")));
    }
    let _ = write!(
        text,
        "\nExpires: {} minutes after it was made\n",
        PLAN_MS / 60_000
    );
    text.append(&Text::passing(format!("Undo: 'fleet rollback {run}'")));
    text += " can put every link back to what it is now. Fleet keeps the old packages.\n";
    text.append(&Text::passing(format!(
        "Digest: {}\nRun: {}\n",
        plan.digest, plan.run
    )));
    text += "Only shown with --json: every file, all full digests, the folder with the releases, and \
             the identity of the skills folder and of this installation.\n";
    text
}

/// What the plan is for, after `to`.
pub fn purpose(body: &PlanBody) -> String {
    let (skill, product, target) = (&body.skill, &body.product, &body.target.id);
    match &body.action {
        PlanAction::Install => format!("install {skill} for {product} on {target}"),
        PlanAction::Remove => format!("remove {skill} for {product} on {target}"),
        PlanAction::Rollback { reverses } => {
            format!("roll back run {reverses}, which was about {skill} for {product} on {target}")
        }
    }
}

/// The last is the link that Fleet did not make, or the folder or file, if one side is that.
pub fn side(
    plan: &Plan,
    name: &LinkName,
    tree: &Option<Digest>,
    theirs: (Option<&str>, Option<&Kept>),
) -> String {
    let body = &plan.body;
    let Some(tree) = tree else {
        return match theirs {
            (Some(to), _) => format!("a link that Fleet did not make, to {}", quoted(to)),
            (None, Some(kept)) => {
                let what = match name.is_instructions() {
                    true => "file",
                    false => "folder",
                };
                let run = kept.run.as_ref().unwrap_or(&plan.run);
                let path = quoted(&kept_path(&body.releases, run, name));
                format!("a {what} that Fleet did not make. Its place while Fleet keeps it: {path}")
            }
            (None, None) => "nothing".into(),
        };
    };
    let package = body.package(name, tree);
    package.map_or_else(|| tree.to_string(), ask::package)
}

fn contents(package: &Package) -> String {
    let bytes: u64 = package.files.iter().map(|file| file.size).sum();
    let requires = package.requires.iter().map(|name| name.as_str());
    let executable = package.files.iter().filter(|file| file.executable);
    format!(
        "  {}\n    license: {}\n    source: {}\n    requires: {}\n    files: {}, bytes: {bytes}\n    \
         executable: {}\n",
        ask::package(package),
        quoted(&package.license),
        package.source,
        list(requires, usize::MAX),
        package.files.len(),
        list(executable.map(|file| file.path.as_str()), MAX_NAMED),
    )
}

/// The first names and how many more there are. Names cannot contain a comma or
/// space.
fn list<'a>(names: impl Iterator<Item = &'a str>, most: usize) -> String {
    let mut names: Vec<_> = names.collect();
    let more = names.len().saturating_sub(most);
    names.truncate(most);
    match (names.is_empty(), more) {
        (true, _) => "nothing".into(),
        (_, 0) => names.join(", "),
        _ => format!("{} and {more} more", names.join(", ")),
    }
}
