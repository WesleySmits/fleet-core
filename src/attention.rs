//! What needs a person, on this computer and the others, from what is already known.
//! It never measures and never looks for projects. `docs/attention.md` has the rules
//! for people, and `docs/client.md` explains the document to programs that read it.

mod rules;

use std::thread::{self, ScopedJoinHandle};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::contract::{Message, Room};
use crate::error::{Error, ErrorCode};
use crate::look::{self, Here, Question, Seen, mixed_up};
use crate::model::{
    CheckoutId, Desired, GitOperation, Millis, Platform, ProjectId, TargetId, Upstream, Usage,
};
use crate::overview::{self, Computer, Overview, allow_many_files};
use crate::projects::{Projects, prefer};
use crate::remote;
use crate::services::Services;
use rules::{Answer, Told, judge};

/// The answer to `fleet attention`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NeedsAttention {
    /// The clock of this computer. All ages are at this moment.
    pub now_ms: Millis,
    pub verdict: Verdict,
    /// This computer first, and the others by name.
    pub computers: Vec<Attended>,
}

impl Message for NeedsAttention {
    const SCHEMA: &'static str = "fleet.attention";
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    /// Nothing was found, and nothing is unknown.
    Clear,
    /// Something was found. More can be unknown.
    Found,
    /// Nothing was found, but not everything is known.
    Unknown,
}

/// What there is to say about one computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attended {
    /// `None` for this computer if nobody asked for it by name, or it has none.
    pub target: Option<TargetId>,
    pub is_here: bool,
    /// The most severe first. At most one of each kind.
    pub findings: Vec<Finding>,
    pub unknown: Vec<Unknown>,
    /// What gave an answer, also if the computer does not have it.
    pub looked_at: Vec<LookedAt>,
}

/// The order is that of what matters most.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Critical,
    Warning,
    Information,
}

// `deny_unknown_fields` does not go with `flatten`. `contract::decode` refuses a field
// that is not known anyway.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub severity: Severity,
    /// Of the look that it comes from. `None` if a clock was set back since.
    pub age_ms: Option<Millis>,
    #[serde(flatten)]
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", content = "facts", rename_all = "kebab-case")]
pub enum What {
    ComputerNotReachable(Trouble),
    ComputerNotPaired(Trouble),
    /// The last attempt to measure it went wrong.
    ComputerNotMeasured(Trouble),
    /// It could not be asked for another reason, or what is stored about it cannot be
    /// used.
    ComputerError(Trouble),
    DiskAlmostFull(Usage),
    ServicesFailed(FailedServices),
    TimersFailed(FailedTimers),
    DockerNotResponding(DockerTrouble),
    Conflicted(Checkouts),
    Unpushed(Checkouts),
}

/// What is wrong with a computer as a whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trouble {
    pub error: Error,
    /// `None` if it was never measured.
    pub last_measured: Option<Ago>,
    /// What the last attempt could not measure.
    pub failed: Vec<Measure>,
}

/// A moment of which it is known that there was one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ago {
    /// `None` if nobody can tell when.
    pub age_ms: Option<Millis>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Measure {
    Cpu,
    Memory,
    Disk,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    User,
    System,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailedServices {
    pub services: Vec<FailedService>,
    /// How many did not fit in the document.
    pub left_out: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailedService {
    pub name: String,
    pub scope: Scope,
    pub last_exit: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailedTimers {
    pub timers: Vec<FailedTimer>,
    pub left_out: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FailedTimer {
    pub name: String,
    pub scope: Scope,
    /// The unit that it starts.
    pub starts: Option<String>,
    /// Since it went off. `None` if that is not known.
    pub last_age_ms: Option<Millis>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DockerTrouble {
    pub error: Error,
    /// How many different ones there are besides it.
    pub other_errors: u32,
}

/// All checkouts of a computer with the same reason to look at them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkouts {
    /// How many projects these are in, also those that are left out here.
    pub projects: u32,
    /// The scan itself did not fit, so there can be more than it tells.
    pub can_be_more_projects: bool,
    pub can_be_more_checkouts: bool,
    pub checkouts: Vec<AttendedCheckout>,
    /// How many did not fit in this document.
    pub left_out: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttendedCheckout {
    pub project: ProjectId,
    pub project_name: String,
    pub checkout: CheckoutId,
    pub path: String,
    pub is_main: bool,
    pub is_detached: bool,
    pub branch: Option<String>,
    /// How many files. `None` if that is not known.
    pub conflicted: Option<u32>,
    /// Some of those. `None` if there are none, or an older Fleet looked.
    pub conflicted_files: Option<Vec<String>>,
    pub operation: Option<GitOperation>,
    pub upstream: Option<Upstream>,
    /// `None` if the last scan found it. Otherwise all of this is from before, and this
    /// says when the project was last seen.
    pub not_seen: Option<Ago>,
}

/// Something that nobody can tell now. The same source can be here for more than one
/// reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unknown {
    pub source: SourceName,
    pub reason: Reason,
    /// Of the last answer, if there is one.
    pub age_ms: Option<Millis>,
    pub error: Option<Error>,
    /// How many different ones there are besides it.
    pub other_errors: u32,
}

/// Where the facts come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SourceName {
    Measurements,
    /// All services, timers and Docker together, if there was no answer about them.
    Services,
    Docker,
    UserServices,
    SystemServices,
    UserTimers,
    SystemTimers,
    Projects,
    /// Which projects are hidden or parked.
    Preferences,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// Nobody ever looked, or an older Fleet does not tell it.
    Missing,
    Failed,
    /// What is known is right, but there can be more.
    Partial,
    TooOld,
    NotReachable,
    /// The computers do not know each other, or this name is about another one.
    NotAsked,
    /// Only for projects: nothing tells whether all commits of a checkout were pushed.
    NotCompared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookedAt {
    pub source: SourceName,
    pub age_ms: Option<Millis>,
}

/// Which computers it is about.
#[derive(Clone, Copy)]
pub enum About<'a> {
    /// This one, without a configuration.
    Here,
    One(&'a Desired, &'a TargetId),
    All(&'a Desired),
}

/// Asks these computers at the same time. `limit` is what each gets to connect, and
/// again to answer. One that gives no answer is a finding, so an error only says that
/// something is wrong with the command or the state folder here. `One` is an error if the
/// configuration does not have it, or calls it local while it is another computer.
pub fn look(about: About<'_>, here: &Here<'_>, limit: Duration) -> Result<NeedsAttention, Error> {
    let Overview { now_ms, computers } = match about {
        About::Here => overview::stored_here(here.root, here.clock)?,
        About::One(desired, id) => overview::stored_one(here.root, desired, id, here.clock)?,
        About::All(desired) => overview::stored(here.root, desired, here.clock)?,
    };
    if matches!(about, About::All(_)) {
        allow_many_files();
    }
    let told: Vec<Told> = thread::scope(|threads| {
        let ask = |one: &Computer, question: Question| {
            let (target, is_here, error) = (one.target.clone(), one.is_here, one.error.clone());
            let is_refused = is_refused(one);
            threads.spawn(move || {
                let result = match (about, target) {
                    _ if is_here => look::answer(&question, here, &mut |_| Ok(())),
                    (_, _) if is_refused => Err(error.unwrap_or_else(mixed_up)),
                    (About::One(desired, _) | About::All(desired), Some(id)) => {
                        remote::look(here.root, desired, &id, &question, limit, |_| ())
                    }
                    _ => Err(mixed_up()),
                };
                (result, (here.clock)())
            })
        };
        let projects = Question::Projects {
            refresh: false,
            roots: Vec::new(),
        };
        let asked: Vec<_> = computers
            .into_iter()
            .map(|one| {
                let services = ask(&one, Question::Services);
                (services, ask(&one, projects.clone()), one)
            })
            .collect();
        let told = asked.into_iter().map(|(services, projects, one)| Told {
            is_refused: is_refused(&one),
            has_timers: has_timers(about, &one),
            services: answer(services, |seen| match seen {
                Seen::Services(services) => Some(services),
                _ => None,
            }),
            projects: answer(projects, |seen| match seen {
                Seen::Projects(projects) => Some(projects),
                _ => None,
            }),
            measured: one,
            measured_at_ms: now_ms,
        });
        told.collect()
    });
    // After the answers, so none of them seems to lie in the future.
    let now_ms = (here.clock)();
    let computers = told.into_iter().map(|told| {
        let other = told.measured.target.clone();
        let other = other.filter(|_| !told.measured.is_here);
        judge(told, prefer::stored(here.root, other.as_ref()), now_ms)
    });
    NeedsAttention::new(computers.collect(), now_ms)
}

/// The configuration calls it local, but it is another computer than this one.
fn is_refused(one: &Computer) -> bool {
    one.is_local && !one.is_here
}

/// Whether the services there have timers next to them. A Fleet that does not tell
/// them is then an old one.
fn has_timers(about: About<'_>, one: &Computer) -> bool {
    match (about, &one.target) {
        _ if one.is_here => cfg!(target_os = "linux"),
        (About::One(desired, _) | About::All(desired), Some(id)) => {
            let target = desired.targets.get(id);
            target.is_some_and(|target| target.platform == Platform::LinuxX86_64)
        }
        _ => false,
    }
}

type Asked<'a> = ScopedJoinHandle<'a, (Result<Seen, Error>, Millis)>;

fn answer<T>(asked: Asked<'_>, pick: impl FnOnce(Seen) -> Option<T>) -> Answer<T> {
    let broken = |_| {
        let error = Error::new(ErrorCode::Internal, "asking this computer went wrong");
        (Err(error), 0)
    };
    let (result, at_ms) = asked.join().unwrap_or_else(broken);
    let result = result.and_then(|seen| pick(seen).ok_or_else(mixed_up));
    Answer { result, at_ms }
}

impl NeedsAttention {
    fn new(mut computers: Vec<Attended>, now_ms: Millis) -> Result<Self, Error> {
        let has = |has: fn(&Attended) -> bool| computers.iter().any(has);
        let verdict = match () {
            () if has(|one| !one.findings.is_empty()) => Verdict::Found,
            () if has(|one| !one.unknown.is_empty()) => Verdict::Unknown,
            () => Verdict::Clear,
        };
        fit(&mut computers)?;
        Ok(Self {
            now_ms,
            verdict,
            computers,
        })
    }
}

/// How long the message of an error can be if they do not all fit. A hundred computers
/// in trouble fit with the last one, whatever is wrong with them.
const LENGTHS: [usize; 3] = [usize::MAX, 300, 60];

/// Every computer and every finding has a place. Only the lists in them are cut, those
/// of what is least severe first.
fn fit(computers: &mut [Attended]) -> Result<(), Error> {
    let mut room = Room::default();
    for most in LENGTHS {
        computers.iter_mut().for_each(|one| one.shorten(most));
        let mut bare = computers.to_vec();
        for finding in bare.iter_mut().flat_map(|one| &mut one.findings) {
            finding.what.clear();
        }
        room = Room::default();
        if room.fit(&mut bare)? == 0 {
            break;
        }
    }
    for severity in [Severity::Critical, Severity::Warning, Severity::Information] {
        let all = computers.iter_mut().flat_map(|one| &mut one.findings);
        for finding in all.filter(|finding| finding.severity == severity) {
            finding.what.fit(&mut room)?;
        }
    }
    Ok(())
}

impl Attended {
    fn shorten(&mut self, most: usize) {
        for finding in &mut self.findings {
            finding.what.shorten(most);
        }
        for error in self.unknown.iter_mut().filter_map(|one| one.error.as_mut()) {
            *error = error.shortened(most);
        }
    }
}

impl What {
    pub fn error(&self) -> Option<&Error> {
        match self {
            Self::ComputerNotReachable(one)
            | Self::ComputerNotPaired(one)
            | Self::ComputerNotMeasured(one)
            | Self::ComputerError(one) => Some(&one.error),
            Self::DockerNotResponding(one) => Some(&one.error),
            _ => None,
        }
    }

    fn shorten(&mut self, most: usize) {
        match self {
            Self::ComputerNotReachable(one)
            | Self::ComputerNotPaired(one)
            | Self::ComputerNotMeasured(one)
            | Self::ComputerError(one) => one.error = one.error.shortened(most),
            Self::DockerNotResponding(one) => one.error = one.error.shortened(most),
            _ => {}
        }
    }

    fn clear(&mut self) {
        match self {
            Self::ServicesFailed(one) => one.services.clear(),
            Self::TimersFailed(one) => one.timers.clear(),
            Self::Conflicted(one) | Self::Unpushed(one) => one.checkouts.clear(),
            _ => {}
        }
    }

    fn fit(&mut self, room: &mut Room) -> Result<(), Error> {
        match self {
            Self::ServicesFailed(one) => one.left_out = room.fit(&mut one.services)?,
            Self::TimersFailed(one) => one.left_out = room.fit(&mut one.timers)?,
            Self::Conflicted(one) | Self::Unpushed(one) => {
                one.left_out = room.fit(&mut one.checkouts)?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{decode, encode};

    fn unknown(error: Error) -> Unknown {
        Unknown {
            source: SourceName::Projects,
            reason: Reason::Failed,
            age_ms: None,
            error: Some(error),
            other_errors: 0,
        }
    }

    fn attended(findings: Vec<Finding>, unknown: Vec<Unknown>) -> Attended {
        Attended {
            target: None,
            is_here: true,
            findings,
            unknown,
            looked_at: Vec::new(),
        }
    }

    fn services(count: usize, severity: Severity) -> Finding {
        let service = |number| FailedService {
            name: format!("com.example.{number:0100}"),
            scope: Scope::User,
            last_exit: None,
        };
        Finding {
            severity,
            age_ms: Some(1),
            what: What::ServicesFailed(FailedServices {
                services: (0..count).map(service).collect(),
                left_out: 0,
            }),
        }
    }

    #[test]
    fn it_is_only_clear_if_nothing_is_found_and_nothing_is_unknown() {
        let error = Error::new(ErrorCode::Unreadable, "for people");
        let (nothing, found) = (Vec::new, || vec![services(1, Severity::Information)]);
        let gap = || vec![unknown(error.clone())];
        for (findings, unknown, expected) in [
            (nothing(), Vec::new(), Verdict::Clear),
            (nothing(), gap(), Verdict::Unknown),
            (found(), Vec::new(), Verdict::Found),
            (found(), gap(), Verdict::Found),
        ] {
            // Another computer without anything takes nothing away.
            let all = vec![
                attended(findings, unknown),
                attended(Vec::new(), Vec::new()),
            ];
            assert_eq!(NeedsAttention::new(all, 1).unwrap().verdict, expected);
        }
    }

    /// No character takes more bytes in a document than one of four.
    #[test]
    fn a_hundred_computers_in_trouble_fit_and_the_least_severe_is_cut() {
        let error = Error::new(ErrorCode::NotReachable, "\u{1d11e}".repeat(990));
        let trouble = || Finding {
            severity: Severity::Warning,
            age_ms: None,
            what: What::ComputerError(Trouble {
                error: error.clone(),
                last_measured: None,
                failed: Vec::new(),
            }),
        };
        let all = (0..101).map(|_| {
            let findings = vec![
                trouble(),
                services(20, Severity::Warning),
                services(1000, Severity::Information),
            ];
            attended(findings, vec![unknown(error.clone()); 9])
        });
        let all = NeedsAttention::new(all.collect(), 1).unwrap();
        assert_eq!(
            decode::<NeedsAttention>(&encode(&all).unwrap()).unwrap(),
            all
        );
        let sizes = |place: usize| {
            all.computers
                .iter()
                .map(move |one| match &one.findings[place].what {
                    What::ServicesFailed(found) => (found.services.len(), found.left_out),
                    other => panic!("{other:?}"),
                })
        };
        assert!(sizes(1).all(|size| size == (20, 0)));
        assert!(sizes(2).all(|(kept, left_out)| kept + left_out as usize == 1000));
        assert_eq!(sizes(2).next_back(), Some((0, 1000)));
    }

    #[test]
    fn a_document_with_something_that_is_not_known_is_refused() {
        let all = vec![attended(vec![services(1, Severity::Warning)], Vec::new())];
        let bytes = encode(&NeedsAttention::new(all, 1).unwrap()).unwrap();
        assert!(decode::<NeedsAttention>(&bytes).is_ok());
        let text = String::from_utf8(bytes).unwrap();
        let more = text.replace("\"severity\":", "\"other\":1,\"severity\":");
        assert_ne!(more, text);
        assert!(decode::<NeedsAttention>(more.as_bytes()).is_err());
    }
}
