//! What a run did according to its journal and plan, and what is there now.
//! Only reads.

use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::apply::{probe_names, stored, temporary_name};
use crate::contract::{Message, Version};
use crate::error::{Error, ErrorCode};
use crate::model::{
    ChangeState, Digest, History, Kept, LeftAlone, LinkChange, LinkName, Millis, Plan, PlanAction,
    RunId, RunState, Side, Target,
};
use crate::store::Store;

/// The answer to `fleet apply`, `fleet inspect`, `fleet reconcile` and
/// `fleet rollback`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunReport {
    pub run: RunId,
    /// The digest of what was approved.
    pub plan: Digest,
    pub action: PlanAction,
    pub target: Target,
    pub planned_at_ms: Millis,
    /// `None` if there is no journal here. That does not prove that the plan was
    /// never carried out.
    pub state: Option<RunState>,
    pub started_at_ms: Option<Millis>,
    pub changed_at_ms: Option<Millis>,
    /// Why the run did not succeed.
    pub reason: Option<Error>,
    /// The links are in it.
    pub folder: String,
    pub links: Vec<LinkReport>,
    /// Full paths of what was in the way or could not be put back.
    pub left_alone: LeftAlone,
    /// Full paths of what has a temporary name of this run now. `None` if nobody
    /// looked, as after `apply`, or if Fleet could not look.
    pub temporary: Option<Vec<String>>,
}

impl Message for RunReport {
    const SCHEMA: &'static str = "fleet.run-report";
    /// 1.1 added `foreign` to a link, and links like `AGENTS.md`, 1.2 `kept`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl RunReport {
    /// Refuses a report from another computer that is about something else than
    /// this plan, or that calls it a success while a link was not changed.
    pub(crate) fn check(&self, plan: &Plan) -> Result<(), Error> {
        let told = tell(plan, None);
        let bare = Self {
            state: None,
            started_at_ms: None,
            changed_at_ms: None,
            reason: None,
            left_alone: LeftAlone::default(),
            temporary: None,
            links: self.links.iter().map(LinkReport::planned).collect(),
            ..self.clone()
        };
        let mut links = self.links.iter();
        let is_success = self.state == Some(RunState::Committed);
        if bare == told && (!is_success || links.all(|link| link.change == ChangeState::Done)) {
            return Ok(());
        }
        let message = format!(
            "the computer there did not say what happened to run {}",
            plan.run
        );
        Err(Error::new(ErrorCode::InvalidMessage, message))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkReport {
    pub name: LinkName,
    /// The release that the link leads to, `None` for no link.
    pub before: Option<Digest>,
    pub after: Option<Digest>,
    /// The link that Fleet did not make on the side without a release. It is left out
    /// if there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign: Option<String>,
    /// The folder or file on that side that Fleet did not make. Left out in the same way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<Kept>,
    /// What the journal proves about this change.
    pub change: ChangeState,
    /// Only `inspect` and `reconcile` look.
    pub now: Option<Now>,
}

impl LinkReport {
    fn planned(&self) -> Self {
        Self {
            change: ChangeState::NotStarted,
            now: None,
            ..self.clone()
        }
    }
}

/// What has the name now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Now {
    AsBefore,
    AsAfter,
    /// One of these two links, but the files that it leads to were changed.
    Modified,
    /// There was a link before and there should be one after.
    Nothing,
    SomethingElse,
    Unreadable,
}

/// How a run went, without a look at the target.
pub fn report(store: &Store, run: &RunId) -> Result<(Plan, RunReport), Error> {
    let history = store.read_run(run)?;
    // A plan can always be told about, also when the clock was set back.
    let (plan, _) = stored(store, run, Millis::MAX)?;
    let report = tell(&plan, history.as_ref());
    Ok((plan, report))
}

/// Also looks at the target.
pub fn inspect(store: &Store, run: &RunId) -> Result<(Plan, RunReport), Error> {
    let (plan, mut report) = report(store, run)?;
    for (link, change) in report.links.iter_mut().zip(&plan.body.changes) {
        link.now = Some(look(store, &plan, change));
    }
    let numbers = 1..=plan.body.changes.len() as u32;
    let names = numbers.map(|number| temporary_name(run, number));
    let paths = names
        .chain(probe_names(run))
        .map(|name| format!("{}/{name}", plan.body.folder.path));
    let there = paths.filter_map(|path| match Path::new(&path).symlink_metadata() {
        Ok(_) => Some(Ok(path)),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => Some(Err(e)),
    });
    report.temporary = there.collect::<Result<_, _>>().ok();
    Ok((plan, report))
}

/// Why nobody can say whether a run without a journal left something.
pub(crate) fn unreadable(found: &RunReport) -> Option<Error> {
    let is_unread = |link: &&LinkReport| matches!(link.now, None | Some(Now::Unreadable));
    let link = found.links.iter().find(is_unread)?;
    let message = format!(
        "there is no journal of run {}, and {} in {} cannot be read, so nobody can say whether \
         this run began",
        found.run, link.name, found.folder
    );
    Some(Error::new(ErrorCode::Unreadable, message))
}

/// For a run that was carried out while its outcome cannot be shown.
pub fn untold(run: &RunId, e: &Error) -> Error {
    let message = format!("{e}; 'fleet inspect {run}' tells how run {run} ended");
    Error::new(ErrorCode::OutcomeUnknown, message)
}

fn tell(plan: &Plan, history: Option<&History>) -> RunReport {
    let body = &plan.body;
    let last = history.and_then(|history| history.states().last());
    let links = (1..).zip(&body.changes).map(|(number, change)| LinkReport {
        name: change.name.clone(),
        before: change.before.clone(),
        after: change.after.clone(),
        foreign: change.foreign.clone(),
        kept: change.kept.clone(),
        change: history.map_or(ChangeState::NotStarted, |history| history.change(number)),
        now: None,
    });
    RunReport {
        run: plan.run.clone(),
        plan: plan.digest.clone(),
        action: body.action.clone(),
        target: body.target.clone(),
        planned_at_ms: plan.created_at_ms,
        state: history.map(|history| history.run().state),
        started_at_ms: history.map(History::started_at_ms),
        changed_at_ms: history.map(|history| history.run().changed_at_ms),
        reason: last.and_then(|state| state.reason.clone()),
        folder: body.folder.path.clone(),
        links: links.collect(),
        left_alone: last
            .map(|state| state.left_alone.clone())
            .unwrap_or_default(),
        temporary: None,
    }
}

fn look(store: &Store, plan: &Plan, change: &LinkChange) -> Now {
    let body = &plan.body;
    let path = body.folder.at(&change.name);
    let found = match std::fs::read_link(&path) {
        Ok(link) => match link.into_os_string().into_string() {
            Ok(text) => Side::Link(text),
            // Nothing in a plan is not UTF-8.
            Err(_) => return Now::SomethingElse,
        },
        Err(e) if e.kind() == ErrorKind::NotFound => Side::Nothing,
        // Not a link.
        Err(e) if e.kind() == ErrorKind::InvalidInput => match std::fs::symlink_metadata(&path) {
            Ok(there) => Side::Kept(there.ino()),
            Err(_) => return Now::Unreadable,
        },
        Err(_) => return Now::Unreadable,
    };
    let [before, after] = change.sides(&body.releases);
    for (side, end, now) in [
        (&change.after, after, Now::AsAfter),
        (&change.before, before, Now::AsBefore),
    ] {
        if found != end {
            continue;
        }
        let Some(tree) = side else {
            return now;
        };
        let package = body.package(&change.name, tree);
        let intact = package.is_some_and(|p| store.verify_release(tree, &p.files).is_ok());
        return if intact { now } else { Now::Modified };
    }
    match found {
        Side::Nothing => Now::Nothing,
        _ => Now::SomethingElse,
    }
}
