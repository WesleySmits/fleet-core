//! The rules, for one computer. They read no file and no clock.

use super::{
    Ago, Attended, AttendedCheckout, Checkouts, DockerTrouble, FailedService, FailedServices,
    FailedTimer, FailedTimers, Finding, LookedAt, Measure, Projects, Reason, Scope, Services,
    Severity, SourceName, Trouble, Unknown, What,
};
use crate::error::{Error, ErrorCode, quoted};
use crate::model::{
    Attention, ByProject, Checkout, Listing, Millis, Project, ProjectState, Reading, Source,
    SourceState, Usage,
};
use crate::overview::Computer;
use crate::services::{self, ServiceState, TimerState, TimerUnits, Units};

/// A monitor measures each minute, so an older value means that nobody does.
const MEASURED_MS: Millis = 10 * 60 * 1000;

/// Only a person starts a scan, because it can take minutes. What it found then stays
/// worth showing, but a day later nobody can call the rest fine.
const SCANNED_MS: Millis = 24 * 60 * 60 * 1000;

/// From here a disk is worth a line. How bad it is depends on what is left.
const FULL: u16 = 9000;
const CRITICAL_BYTES: u64 = 20 << 30;
const WARNING_BYTES: u64 = 50 << 30;

/// An answer, and when it came on the clock of this computer.
pub struct Answer<T> {
    pub result: Result<T, Error>,
    pub at_ms: Millis,
}

/// Everything that is known about one computer.
pub struct Told {
    pub measured: Computer,
    pub measured_at_ms: Millis,
    pub services: Answer<Services>,
    pub projects: Answer<Projects>,
    /// It is not the computer that the configuration means, so nobody asked it.
    pub is_refused: bool,
    /// Whether it has timers next to its services.
    pub has_timers: bool,
}

/// Turns a moment on the clock of an answer into an age now.
#[derive(Clone, Copy)]
struct Clock {
    /// What that clock said when the answer was made.
    theirs: Millis,
    /// How long ago that is. `None` if the clock here was set back since.
    since: Option<Millis>,
}

impl Clock {
    fn age(self, at: Millis) -> Option<Millis> {
        self.theirs.checked_sub(at)?.checked_add(self.since?)
    }
}

#[derive(Default)]
struct Sorted {
    findings: Vec<Finding>,
    unknown: Vec<Unknown>,
    looked_at: Vec<LookedAt>,
}

pub fn judge(told: Told, preferences: Result<ByProject, Error>, now: Millis) -> Attended {
    let mut sorted = Sorted::default();
    sorted.computer(&told, now);
    match &told.services.result {
        Ok(services) => {
            let clock = Clock {
                theirs: services.now_ms,
                since: now.checked_sub(told.services.at_ms),
            };
            sorted.services(services, clock, told.has_timers);
        }
        Err(e) => sorted.unanswered(SourceName::Services, e, told.is_refused),
    }
    match &told.projects.result {
        Ok(projects) => {
            let clock = Clock {
                theirs: projects.now_ms,
                since: now.checked_sub(told.projects.at_ms),
            };
            let wanted = preferences.unwrap_or_else(|e| {
                sorted.unknown(SourceName::Preferences, Reason::Failed, None, Some((&e, 0)));
                ByProject::new()
            });
            sorted.projects(projects, clock, &wanted);
        }
        Err(e) => sorted.unanswered(SourceName::Projects, e, told.is_refused),
    }
    // Those that are as severe stay in the order in which they were added.
    sorted.findings.sort_by_key(|finding| finding.severity);
    Attended {
        target: told.measured.target,
        is_here: told.measured.is_here,
        findings: sorted.findings,
        unknown: sorted.unknown,
        looked_at: sorted.looked_at,
    }
}

/// The first error of a source, and how many different ones follow.
fn first<T>(source: &Source<T>) -> Option<(&Error, u32)> {
    let (first, others) = source.problems().split_first()?;
    Some((&first.error, count(others.len())))
}

fn count(items: usize) -> u32 {
    u32::try_from(items).unwrap_or(u32::MAX)
}

/// Why a computer gave no answer at all.
fn reason(error: &Error) -> Reason {
    match error.code {
        ErrorCode::NotReachable => Reason::NotReachable,
        ErrorCode::NotPaired
        | ErrorCode::WrongTarget
        | ErrorCode::ForeignOwner
        | ErrorCode::NotPermitted => Reason::NotAsked,
        _ => Reason::Failed,
    }
}

/// The highest of these ages, where one that nobody can tell is the highest of all.
fn oldest(ages: impl IntoIterator<Item = Option<Millis>>) -> Option<Millis> {
    ages.into_iter()
        .try_fold(0, |most, age| Some(age?.max(most)))
}

fn is_too_old(age: Option<Millis>, most: Millis) -> bool {
    age.is_none_or(|age| age > most)
}

/// What the three values have in common.
struct Value<'a> {
    measure: Measure,
    /// `None` if there is no value.
    age: Option<Option<Millis>>,
    failure: Option<(&'a Error, Millis)>,
}

impl<'a> Value<'a> {
    fn new<T>(measure: Measure, reading: &'a Reading<T>, clock: Clock) -> Self {
        let failure = reading.failure.as_ref();
        // `Reading::age_ms` knows when a value cannot be older than its failure.
        let age = reading.age_ms(clock.theirs).zip(clock.since);
        Self {
            measure,
            age: reading.last_good.as_ref().map(|_| age.map(|(a, b)| a + b)),
            failure: failure.map(|failure| (&failure.error, failure.failed_at_ms)),
        }
    }
}

impl Sorted {
    fn find(&mut self, severity: Severity, age_ms: Option<Millis>, what: What) {
        self.findings.push(Finding {
            severity,
            age_ms,
            what,
        });
    }

    fn unknown(
        &mut self,
        source: SourceName,
        reason: Reason,
        age_ms: Option<Millis>,
        why: Option<(&Error, u32)>,
    ) {
        self.unknown.push(Unknown {
            source,
            reason,
            age_ms,
            error: why.map(|(error, _)| error.clone()),
            other_errors: why.map_or(0, |(_, others)| others),
        });
    }

    fn unanswered(&mut self, source: SourceName, error: &Error, is_refused: bool) {
        let reason = if is_refused {
            Reason::NotAsked
        } else {
            reason(error)
        };
        self.unknown(source, reason, None, Some((error, 0)));
    }

    /// The computer as a whole, and its disk.
    fn computer(&mut self, told: &Told, now: Millis) {
        let clock = Clock {
            theirs: told.measured_at_ms,
            since: now.checked_sub(told.measured_at_ms),
        };
        let one = &told.measured;
        let values = [
            Value::new(Measure::Cpu, &one.cpu.reading, clock),
            Value::new(Measure::Memory, &one.memory.reading, clock),
            Value::new(Measure::Disk, &one.disk.reading, clock),
        ];
        let ages: Vec<_> = values.iter().filter_map(|value| value.age).collect();
        let last_measured = (!ages.is_empty()).then(|| Ago {
            age_ms: oldest(ages),
        });
        if let Some((kind, error, age_ms)) = trouble(told, &values, clock, now) {
            let failed = values.iter().filter(|value| value.failure.is_some());
            let what = kind(Trouble {
                error: error.clone(),
                last_measured,
                failed: failed.map(|value| value.measure).collect(),
            });
            // One that is off is no news. Most are, now and then.
            let severity = match what {
                What::ComputerNotReachable(_) => Severity::Information,
                _ => Severity::Warning,
            };
            self.find(severity, age_ms, what);
        }
        self.measurements(one, &values, last_measured, told.is_refused);
        self.disk(&one.disk.reading, values[2].age.flatten());
    }

    fn measurements(
        &mut self,
        one: &Computer,
        values: &[Value<'_>],
        last: Option<Ago>,
        is_refused: bool,
    ) {
        let source = SourceName::Measurements;
        let age_ms = last.and_then(|last| last.age_ms);
        if last.is_some() {
            self.looked_at.push(LookedAt { source, age_ms });
        }
        let mut errors = Vec::new();
        for (error, _) in values.iter().filter_map(|value| value.failure) {
            if !errors.contains(&error) {
                errors.push(error);
            }
        }
        if let Some(error) = &one.error {
            self.unanswered(source, error, is_refused);
        } else if let Some((error, others)) = errors.split_first() {
            let why = Some((*error, count(others.len())));
            self.unknown(source, reason(error), age_ms, why);
        } else if values.iter().any(|value| value.age.is_none()) {
            self.unknown(source, Reason::Missing, age_ms, None);
        } else if is_too_old(age_ms, MEASURED_MS) {
            self.unknown(source, Reason::TooOld, age_ms, None);
        }
    }

    fn disk(&mut self, reading: &Reading<Usage>, age_ms: Option<Millis>) {
        let Some(usage) = reading.last_good.as_ref().map(|good| good.value) else {
            return;
        };
        let is_certain = reading.failure.is_none() && !is_too_old(age_ms, MEASURED_MS);
        if !is_certain || u16::from(usage.share()) < FULL {
            return;
        }
        let severity = match usage.total_bytes() - usage.used_bytes() {
            0..CRITICAL_BYTES => Severity::Critical,
            CRITICAL_BYTES..WARNING_BYTES => Severity::Warning,
            _ => Severity::Information,
        };
        self.find(severity, age_ms, What::DiskAlmostFull(usage));
    }

    /// What there is to say about any source, and its age if it has data.
    fn source<T>(&mut self, name: SourceName, source: &Source<T>, clock: Clock) -> Option<Millis> {
        let age_ms = clock.age(source.read_at_ms());
        if !source.has_failed() {
            self.looked_at.push(LookedAt {
                source: name,
                age_ms,
            });
        }
        match source.state() {
            SourceState::Failed => self.unknown(name, Reason::Failed, age_ms, first(source)),
            SourceState::Partial => self.unknown(name, Reason::Partial, age_ms, first(source)),
            SourceState::Complete | SourceState::Absent => {}
        }
        age_ms
    }

    fn services(&mut self, seen: &Services, clock: Clock, has_timers: bool) {
        self.docker(&seen.docker, clock);
        let (mut services, mut ages) = (Vec::new(), Vec::new());
        for (name, scope, source) in [
            (SourceName::UserServices, Scope::User, &seen.user),
            (SourceName::SystemServices, Scope::System, &seen.system),
        ] {
            let age_ms = self.source(name, source, clock);
            let failed = failed_services(source, scope);
            if !failed.is_empty() {
                ages.push(age_ms);
                services.extend(failed);
            }
        }
        if !services.is_empty() {
            let what = FailedServices {
                services,
                left_out: 0,
            };
            self.find(Severity::Warning, oldest(ages), What::ServicesFailed(what));
        }
        self.timers(seen.timers.as_ref(), clock, has_timers);
        // After the others in the list, but it is as severe as they are.
        if let Some((error, other_errors)) =
            first(&seen.docker).filter(|_| seen.docker.has_failed())
        {
            let what = DockerTrouble {
                error: error.clone(),
                other_errors,
            };
            let age_ms = clock.age(seen.docker.read_at_ms());
            self.find(Severity::Warning, age_ms, What::DockerNotResponding(what));
        }
    }

    /// No rule looks at the containers, so one that could not be read changes nothing.
    fn docker(&mut self, docker: &Source<services::Containers>, clock: Clock) {
        if !docker.has_failed() {
            self.looked_at.push(LookedAt {
                source: SourceName::Docker,
                age_ms: clock.age(docker.read_at_ms()),
            });
        }
    }

    fn timers(&mut self, seen: Option<&services::Timers>, clock: Clock, has_timers: bool) {
        let Some(seen) = seen else {
            if has_timers {
                self.unknown(SourceName::UserTimers, Reason::Missing, None, None);
                self.unknown(SourceName::SystemTimers, Reason::Missing, None, None);
            }
            return;
        };
        let (mut timers, mut ages) = (Vec::new(), Vec::new());
        for (name, scope, source) in [
            (SourceName::UserTimers, Scope::User, &seen.user),
            (SourceName::SystemTimers, Scope::System, &seen.system),
        ] {
            let age_ms = self.source(name, source, clock);
            let failed = failed_timers(source, scope, clock);
            if !failed.is_empty() {
                ages.push(age_ms);
                timers.extend(failed);
            }
        }
        if !timers.is_empty() {
            let what = FailedTimers {
                timers,
                left_out: 0,
            };
            self.find(Severity::Warning, oldest(ages), What::TimersFailed(what));
        }
    }

    fn projects(&mut self, seen: &Projects, clock: Clock, wanted: &ByProject) {
        let Some(source) = &seen.projects else {
            self.unknown(SourceName::Projects, Reason::Missing, None, None);
            return;
        };
        // Without Git nobody looked. That does not say that there are no projects.
        if source.state() == SourceState::Absent {
            let age_ms = clock.age(source.read_at_ms());
            let why = first(source);
            return self.unknown(SourceName::Projects, Reason::Failed, age_ms, why);
        }
        let age_ms = self.source(SourceName::Projects, source, clock);
        let Some(listing) = source.data() else { return };
        if is_too_old(age_ms, SCANNED_MS) {
            self.unknown(SourceName::Projects, Reason::TooOld, age_ms, None);
        }
        let is_active = |project: &&Project| {
            let state = wanted.get(&project.id).map(|one| one.state);
            state.unwrap_or_default() == ProjectState::Active
        };
        let projects: Vec<_> = listing.projects.iter().filter(is_active).collect();
        let is_cut = listing.projects_left_out > 0;
        if let Some(found) = having(&projects, is_cut, Attention::Conflicted, clock) {
            self.find(Severity::Warning, age_ms, What::Conflicted(found));
        }
        if let Some(found) = having(&projects, is_cut, Attention::Unpushed, clock) {
            self.find(Severity::Information, age_ms, What::Unpushed(found));
        }
        let mut checkouts = projects.iter().flat_map(|project| &project.checkouts);
        if checkouts.any(|one| !one.is_gone() && is_not_compared(one)) {
            self.unknown(SourceName::Projects, Reason::NotCompared, age_ms, None);
        }
        self.unsure(listing, &projects, age_ms);
    }

    /// Fleet can have changed something after the look, and nobody knows what came of it. So
    /// what the look says is not enough to say that nothing is wrong.
    fn unsure(&mut self, listing: &Listing, projects: &[&Project], age_ms: Option<Millis>) {
        let changes = listing.changes_since_scan.as_ref();
        let unread = changes.and_then(|changes| changes.error.clone());
        let checkouts = projects.iter().flat_map(|project| &project.checkouts);
        let all: Vec<_> = checkouts.filter(|one| one.is_uncertain()).collect();
        let first = all.first().and_then(|one| {
            let run = &one.since_scan.as_ref()?.run;
            let message = format!(
                "nobody knows how {} is now, because of the operation {run}",
                quoted(&one.path)
            );
            Some(Error::new(ErrorCode::OutcomeUnknown, message))
        });
        let count = all.len() + usize::from(unread.is_some());
        let Some(error) = unread.or(first) else {
            return;
        };
        let others = u32::try_from(count - 1).unwrap_or(u32::MAX);
        // At most one of each reason.
        let mut known = self.unknown.iter_mut();
        let partial =
            known.find(|one| (one.source, one.reason) == (SourceName::Projects, Reason::Partial));
        match partial {
            Some(one) => one.other_errors = one.other_errors.saturating_add(others + 1),
            None => {
                let why = Some((&error, others));
                self.unknown(SourceName::Projects, Reason::Partial, age_ms, why);
            }
        }
    }
}

type Kind = fn(Trouble) -> What;

/// What is wrong with the computer as a whole, and how long ago that was found out.
/// One that gives any answer now is reachable and paired, whatever was stored before.
fn trouble<'a>(
    told: &'a Told,
    values: &[Value<'a>],
    clock: Clock,
    now: Millis,
) -> Option<(Kind, &'a Error, Option<Millis>)> {
    if let (Err(first), Err(second)) = (&told.services.result, &told.projects.result) {
        // Any other error than this one comes from a computer that can be reached.
        let (e, at_ms) = match first.code {
            ErrorCode::NotReachable => (second, told.projects.at_ms),
            _ => (first, told.services.at_ms),
        };
        let kind = match e.code {
            ErrorCode::NotReachable => What::ComputerNotReachable,
            ErrorCode::NotPaired => What::ComputerNotPaired,
            _ => What::ComputerError,
        };
        return Some((kind, e, now.checked_sub(at_ms)));
    }
    if let Some(e) = &told.measured.error {
        return Some((What::ComputerError, e, clock.since));
    }
    let is_over = |e: &Error| matches!(e.code, ErrorCode::NotReachable | ErrorCode::NotPaired);
    let mut failures = values.iter().filter_map(|value| value.failure);
    let (error, at) = failures.find(|(error, _)| !is_over(error))?;
    Some((What::ComputerNotMeasured, error, clock.age(at)))
}

fn failed_services(source: &Source<Units>, scope: Scope) -> Vec<FailedService> {
    let all = source.data().into_iter().flat_map(|units| &units.services);
    let failed = all
        .filter(|one| one.state == ServiceState::Failed && one.origin != services::Origin::System);
    let failed = failed.map(|one| FailedService {
        name: one.name.clone(),
        scope,
        last_exit: one.last_exit,
    });
    failed.collect()
}

fn failed_timers(source: &Source<TimerUnits>, scope: Scope, clock: Clock) -> Vec<FailedTimer> {
    let all = source.data().into_iter().flat_map(|units| &units.timers);
    let failed =
        all.filter(|one| one.state == TimerState::Failed && one.origin != services::Origin::System);
    let failed = failed.map(|one| FailedTimer {
        name: one.name.clone(),
        scope,
        starts: one.starts.clone(),
        last_age_ms: one.last_ms.and_then(|at| clock.age(at)),
    });
    failed.collect()
}

/// The checkouts of these projects with this reason, without those that Fleet removed after
/// the scan. `is_cut` says that the scan has
/// more projects than it could tell.
fn having(
    projects: &[&Project],
    is_cut: bool,
    reason: Attention,
    clock: Clock,
) -> Option<Checkouts> {
    let mut found = Checkouts {
        projects: 0,
        can_be_more_projects: is_cut,
        can_be_more_checkouts: is_cut,
        checkouts: Vec::new(),
        left_out: 0,
    };
    for project in projects {
        let known = found.checkouts.len();
        let has_it = |one: &&Checkout| !one.is_gone() && one.attention.contains(&reason);
        let checkouts = project.checkouts.iter().filter(has_it);
        found
            .checkouts
            .extend(checkouts.map(|one| attended(project, one, clock)));
        let is_in = found.checkouts.len() > known;
        found.projects += u32::from(is_in);
        let is_cut = project.checkouts_left_out > 0;
        found.can_be_more_checkouts |= is_cut;
        found.can_be_more_projects |= is_cut && !is_in;
    }
    (found.projects > 0).then_some(found)
}

/// It has commits, but no number of those that were not pushed: it follows no branch, that
/// branch is gone, there is no remote, or it could not be read.
fn is_not_compared(one: &Checkout) -> bool {
    let upstream = one.state.as_ref().and_then(|state| state.upstream.as_ref());
    one.head.is_some() && upstream.and_then(|up| up.ahead).is_none()
}

fn attended(project: &Project, one: &Checkout, clock: Clock) -> AttendedCheckout {
    let state = one.state.as_ref();
    let not_seen = match (project.is_seen, one.is_seen) {
        (true, true) => None,
        // Nothing says when only a checkout was last there.
        (true, false) => Some(Ago { age_ms: None }),
        (false, _) => Some(Ago {
            age_ms: clock.age(project.last_seen_ms),
        }),
    };
    AttendedCheckout {
        project: project.id.clone(),
        project_name: project.name.clone(),
        checkout: one.id.clone(),
        path: one.path.clone(),
        is_main: one.is_main,
        is_detached: one.is_detached,
        branch: one.branch.clone(),
        conflicted: state.map(|state| state.conflicted),
        conflicted_files: state.and_then(|state| state.conflicted_files.clone()),
        operation: state.and_then(|state| state.operation),
        upstream: state.and_then(|state| state.upstream.clone()),
        not_seen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ChangesSinceScan, Observation, Preference, Problems, ProjectId, RunId, SinceScan,
        SinceState, Usage, invented_checkout,
    };
    use crate::overview::Known;
    use crate::services::{Containers, Service, Timer, Timers};

    const NOW: Millis = 1_000_000_000_000;
    /// The other computer is an hour ahead.
    const THERE: Millis = NOW + 60 * MINUTE;
    const MINUTE: Millis = 60_000;
    const GIB: u64 = 1 << 30;

    fn error(code: ErrorCode) -> Error {
        Error::new(code, "for people")
    }

    fn whole<T>(data: T) -> Source<T> {
        Source::new(THERE - 5, data, Problems::default())
    }

    fn known<T>(reading: Reading<T>) -> Known<T> {
        let (age_ms, is_current) = (reading.age_ms(NOW), reading.is_current(NOW));
        Known {
            reading,
            age_ms,
            is_current,
        }
    }

    fn values(at_ms: Millis, used: u64, total: u64) -> Observation {
        let mut values = Observation::NEVER;
        let usage = |used, total| Usage::new(used, total);
        values.cpu.record(100.try_into(), at_ms, NOW);
        values.memory.record(usage(1, 2), at_ms, NOW);
        values.disk.record(usage(used, total), at_ms, NOW);
        values
    }

    fn computer(values: Observation) -> Computer {
        Computer {
            target: Some("laptop".parse().unwrap()),
            is_here: false,
            is_local: false,
            error: None,
            lost: None,
            cpu: known(values.cpu),
            memory: known(values.memory),
            disk: known(values.disk),
            history: None,
            history_error: None,
        }
    }

    fn units(services: Vec<Service>) -> Source<Units> {
        whole(Units {
            services,
            services_left_out: 0,
        })
    }

    fn project(name: &str, reasons: &[Attention]) -> Project {
        let mut one = invented_checkout(&format!("/home/example/{name}"));
        one.is_main = true;
        one.attention = reasons.to_vec();
        Project {
            id: ProjectId::of(name),
            name: name.into(),
            git_dir: format!("/home/example/{name}/.git"),
            remote: None,
            checkouts: vec![one],
            checkouts_left_out: 0,
            is_seen: true,
            last_seen_ms: THERE - 5,
            problems: Vec::new(),
        }
    }

    fn listing(projects: Vec<Project>) -> Listing {
        Listing {
            projects,
            ..Listing::default()
        }
    }

    /// A computer with nothing wrong, which answered two seconds ago.
    fn fine() -> Told {
        let docker = Containers {
            containers: Vec::new(),
            containers_left_out: 0,
        };
        let services = Services {
            now_ms: THERE,
            system: units(Vec::new()),
            user: units(Vec::new()),
            docker: whole(docker),
            timers: None,
        };
        let projects = Projects {
            now_ms: THERE,
            projects: Some(whole(listing(vec![project("shop", &[])]))),
            tasks: None,
        };
        Told {
            measured: computer(values(NOW - MINUTE, 1, 2)),
            measured_at_ms: NOW,
            services: Answer {
                result: Ok(services),
                at_ms: NOW - 2000,
            },
            projects: Answer {
                result: Ok(projects),
                at_ms: NOW - 2000,
            },
            is_refused: false,
            has_timers: false,
        }
    }

    fn with(change: impl FnOnce(&mut Told)) -> Attended {
        let mut told = fine();
        change(&mut told);
        judge(told, Ok(ByProject::new()), NOW)
    }

    fn seen(told: &mut Told) -> &mut Services {
        told.services.result.as_mut().unwrap()
    }

    fn scanned(told: &mut Told, source: Option<Source<Listing>>) {
        told.projects.result.as_mut().unwrap().projects = source;
    }

    fn unknown(one: &Attended) -> Vec<(SourceName, Reason, Option<Millis>)> {
        let all = one.unknown.iter();
        all.map(|it| (it.source, it.reason, it.age_ms)).collect()
    }

    fn only(one: &Attended) -> &Finding {
        assert_eq!(one.findings.len(), 1, "{one:?}");
        &one.findings[0]
    }

    #[test]
    fn a_computer_with_nothing_wrong_is_clear_and_tells_how_old_that_is() {
        let one = with(|_| ());
        assert_eq!((&one.findings[..], &one.unknown[..]), (&[][..], &[][..]));
        let ages: Vec<_> = one
            .looked_at
            .iter()
            .map(|it| (it.source, it.age_ms))
            .collect();
        // By the clock there, and the time since the answer came.
        let answered = Some(2005);
        let expected = [
            (SourceName::Measurements, Some(MINUTE)),
            (SourceName::Docker, answered),
            (SourceName::UserServices, answered),
            (SourceName::SystemServices, answered),
            (SourceName::Projects, answered),
        ];
        assert_eq!(ages, expected);
    }

    #[test]
    fn what_is_left_on_a_disk_says_how_bad_it_is() {
        use Severity::*;
        for (used, total, expected) in [
            (90 * GIB - 1, 100 * GIB, None),
            (90 * GIB, 100 * GIB, Some(Critical)),
            (180 * GIB + 1, 200 * GIB, Some(Critical)),
            (180 * GIB, 200 * GIB, Some(Warning)),
            (450 * GIB + 1, 500 * GIB, Some(Warning)),
            (450 * GIB, 500 * GIB, Some(Information)),
            (5 * GIB, 10 * GIB, None),
        ] {
            let one = with(|told| told.measured = computer(values(NOW - 1, used, total)));
            let found = one.findings.first().map(|finding| finding.severity);
            assert_eq!(found, expected, "{used} of {total}");
        }
    }

    #[test]
    fn a_measurement_counts_for_ten_minutes_and_only_if_the_last_one_worked() {
        let full = |at_ms| computer(values(at_ms, 99 * GIB, 100 * GIB));
        let at = |at_ms| with(|told| told.measured = full(at_ms));
        let one = at(NOW - 10 * MINUTE);
        assert_eq!(only(&one).age_ms, Some(10 * MINUTE));
        assert!(one.unknown.is_empty());

        let old = 10 * MINUTE + 1;
        let one = at(NOW - old);
        assert!(one.findings.is_empty());
        let too_old = (SourceName::Measurements, Reason::TooOld, Some(old));
        assert_eq!(unknown(&one), [too_old]);

        let one = with(|told| told.measured = computer(Observation::NEVER));
        let missing = (SourceName::Measurements, Reason::Missing, None);
        assert_eq!((&one.findings[..], unknown(&one)), (&[][..], vec![missing]));

        // Only the disk failed, so what is known about it is from before.
        let one = with(|told| {
            let mut values = values(NOW - 2 * MINUTE, 99 * GIB, 100 * GIB);
            let failure = Err(error(ErrorCode::TimedOut));
            values.disk.record(failure, NOW - MINUTE, NOW);
            told.measured = computer(values);
        });
        let trouble = Trouble {
            error: error(ErrorCode::TimedOut),
            last_measured: Some(Ago {
                age_ms: Some(2 * MINUTE),
            }),
            failed: vec![Measure::Disk],
        };
        assert_eq!(only(&one).what, What::ComputerNotMeasured(trouble));
        assert_eq!(only(&one).age_ms, Some(MINUTE));
        let failed = (SourceName::Measurements, Reason::Failed, Some(2 * MINUTE));
        assert_eq!(unknown(&one), [failed]);
    }

    #[test]
    fn a_computer_that_gives_no_answer_is_one_finding() {
        use ErrorCode::*;
        let silent = |code| {
            with(|told| {
                told.services.result = Err(error(code));
                told.projects.result = Err(error(code));
            })
        };
        for (code, kind, severity, reason) in [
            (
                NotReachable,
                What::ComputerNotReachable as Kind,
                Severity::Information,
                Reason::NotReachable,
            ),
            (
                NotPaired,
                What::ComputerNotPaired,
                Severity::Warning,
                Reason::NotAsked,
            ),
            (
                WrongTarget,
                What::ComputerError,
                Severity::Warning,
                Reason::NotAsked,
            ),
            (
                UnsupportedVersion,
                What::ComputerError,
                Severity::Warning,
                Reason::Failed,
            ),
        ] {
            let one = silent(code);
            let trouble = Trouble {
                error: error(code),
                last_measured: Some(Ago {
                    age_ms: Some(MINUTE),
                }),
                failed: Vec::new(),
            };
            assert_eq!(only(&one).what, kind(trouble));
            assert_eq!(only(&one).severity, severity);
            assert_eq!(only(&one).age_ms, Some(2000));
            let expected = [SourceName::Services, SourceName::Projects];
            assert_eq!(unknown(&one), expected.map(|source| (source, reason, None)));
        }

        // One answer shows that it is there, also if a measurement did not get through.
        let one = with(|told| {
            told.services.result = Err(error(NotReachable));
            let mut values = values(NOW - 2 * MINUTE, 1, 2);
            values.cpu.record(Err(error(NotReachable)), NOW - 1, NOW);
            told.measured = computer(values);
        });
        assert!(one.findings.is_empty(), "{one:?}");
        let sources = [SourceName::Measurements, SourceName::Services];
        let reasons: Vec<_> = one
            .unknown
            .iter()
            .map(|it| (it.source, it.reason))
            .collect();
        assert_eq!(
            reasons,
            sources.map(|source| (source, Reason::NotReachable))
        );

        // One said something about itself, so it can be reached, whichever that was.
        for (services, projects) in [
            (NotReachable, InvalidMessage),
            (InvalidMessage, NotReachable),
        ] {
            let one = with(|told| {
                told.services.result = Err(error(services));
                told.projects.result = Err(error(projects));
                told.projects.at_ms = NOW - 2000;
            });
            let What::ComputerError(trouble) = &only(&one).what else {
                panic!("{one:?}");
            };
            assert_eq!(trouble.error.code, InvalidMessage);
        }

        // Another computer has this name, so all of it was not asked.
        let one = with(|told| {
            told.is_refused = true;
            told.measured = computer(Observation::NEVER);
            told.measured.error = Some(error(InvalidMessage));
            told.services.result = Err(error(InvalidMessage));
            told.projects.result = Err(error(InvalidMessage));
        });
        assert!(matches!(only(&one).what, What::ComputerError(_)));
        assert_eq!(one.unknown.len(), 3);
        assert!(one.unknown.iter().all(|it| it.reason == Reason::NotAsked));
    }

    fn service(name: &str, state: ServiceState, origin: services::Origin) -> Service {
        Service {
            name: name.into(),
            state,
            origin,
            pid: None,
            last_exit: Some(3),
        }
    }

    #[test]
    fn services_of_the_system_itself_are_left_out() {
        use services::Origin::{App, Other, System};
        let one = with(|told| {
            seen(told).system = units(vec![
                service("mine", ServiceState::Failed, Other),
                service("runs", ServiceState::Running, Other),
                service("theirs", ServiceState::Failed, System),
            ]);
            seen(told).user = units(vec![
                service("app", ServiceState::Failed, App),
                service("idle", ServiceState::Idle, Other),
            ]);
        });
        let What::ServicesFailed(found) = &only(&one).what else {
            panic!("{one:?}");
        };
        let names = found.services.iter().map(|it| (it.name.as_str(), it.scope));
        let expected = [("app", Scope::User), ("mine", Scope::System)];
        assert_eq!(names.collect::<Vec<_>>(), expected);
        assert_eq!(found.services[0].last_exit, Some(3));
    }

    #[test]
    fn timers_are_missing_only_where_there_should_be_some() {
        assert!(with(|told| told.has_timers = false).unknown.is_empty());
        let one = with(|told| told.has_timers = true);
        let sources = [SourceName::UserTimers, SourceName::SystemTimers];
        let missing = sources.map(|source| (source, Reason::Missing, None));
        assert_eq!(unknown(&one), missing);

        let timer = |name: &str, origin, last_ms| Timer {
            name: name.into(),
            state: TimerState::Failed,
            origin,
            starts: None,
            next_ms: None,
            last_ms,
        };
        let one = with(|told| {
            told.has_timers = true;
            let timers = vec![
                timer("mine", services::Origin::Other, Some(THERE - 1000)),
                timer("theirs", services::Origin::System, None),
            ];
            seen(told).timers = Some(Timers {
                system: whole(TimerUnits {
                    timers,
                    timers_left_out: 0,
                }),
                user: Source::absent(THERE, error(ErrorCode::NotReachable)),
            });
        });
        let What::TimersFailed(found) = &only(&one).what else {
            panic!("{one:?}");
        };
        assert_eq!(found.timers.len(), 1);
        assert_eq!(found.timers[0].last_age_ms, Some(3000));
        assert!(one.unknown.is_empty(), "what a computer lacks is known");
    }

    #[test]
    fn docker_that_does_not_respond_is_found_and_a_source_that_failed_is_unknown() {
        let mut problems = Problems::default();
        problems.add(error(ErrorCode::TimedOut));
        problems.add(error(ErrorCode::Unreadable));
        let one = with(|told| {
            seen(told).docker = Source::known(THERE, None, problems);
            seen(told).system = Source::failed(THERE, error(ErrorCode::TimedOut));
            let user = units(vec![service(
                "mine",
                ServiceState::Failed,
                services::Origin::Other,
            )]);
            seen(told).user = user.with(error(ErrorCode::MessageTooLarge));
        });
        let docker = What::DockerNotResponding(DockerTrouble {
            error: error(ErrorCode::TimedOut),
            other_errors: 1,
        });
        assert_eq!(one.findings.len(), 2);
        assert_eq!(one.findings[1].what, docker);
        let expected = [
            (SourceName::UserServices, Reason::Partial, Some(2005)),
            (SourceName::SystemServices, Reason::Failed, Some(2000)),
        ];
        assert_eq!(unknown(&one), expected);
        let looked_at = |source| one.looked_at.iter().any(|it| it.source == source);
        assert!(looked_at(SourceName::UserServices));
        assert!(!looked_at(SourceName::SystemServices) && !looked_at(SourceName::Docker));

        let absent = Source::absent(THERE, error(ErrorCode::NotInstalled));
        let one = with(|told| seen(told).docker = absent);
        assert!(one.findings.is_empty() && one.unknown.is_empty());
    }

    fn checkouts(one: &Attended, place: usize) -> &Checkouts {
        match &one.findings[place].what {
            What::Conflicted(found) | What::Unpushed(found) => found,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn hidden_and_parked_projects_are_left_out_unless_nobody_knows_which_they_are() {
        use Attention::{Conflicted, Uncommitted, Unpushed};
        let projects = || {
            listing(vec![
                project("active", &[Conflicted, Unpushed]),
                project("hidden", &[Conflicted]),
                project("parked", &[Unpushed]),
                project("other", &[Uncommitted]),
            ])
        };
        let all = |preferences| {
            let mut told = fine();
            scanned(&mut told, Some(whole(projects())));
            judge(told, preferences, NOW)
        };
        let wants = |name: &str, state| {
            let preference = Preference {
                state,
                ..Preference::default()
            };
            (ProjectId::of(name), preference)
        };
        let one = all(Ok(ByProject::from([
            wants("hidden", ProjectState::Hidden),
            wants("parked", ProjectState::Parked),
        ])));
        assert_eq!(one.findings.len(), 2);
        assert!(matches!(one.findings[0].what, What::Conflicted(_)));
        assert_eq!(one.findings[1].severity, Severity::Information);
        for place in 0..2 {
            let found = checkouts(&one, place);
            assert_eq!((found.projects, found.checkouts.len()), (1, 1));
            assert_eq!(found.checkouts[0].project_name, "active");
        }

        let one = all(Err(error(ErrorCode::InvalidMessage)));
        assert_eq!(checkouts(&one, 0).projects + checkouts(&one, 1).projects, 4);
        let failed = (SourceName::Preferences, Reason::Failed, None);
        assert_eq!(unknown(&one), [failed]);

        // Without projects there is nothing to prefer.
        let mut told = fine();
        told.projects.result = Err(error(ErrorCode::TimedOut));
        let one = judge(told, Err(error(ErrorCode::InvalidMessage)), NOW);
        let failed = (SourceName::Projects, Reason::Failed, None);
        assert_eq!(unknown(&one), [failed]);
    }

    #[test]
    fn commits_that_nobody_can_compare_are_not_known() {
        let shop = |change: fn(&mut Checkout), state| {
            let mut told = fine();
            let mut shop = project("shop", &[]);
            change(&mut shop.checkouts[0]);
            scanned(&mut told, Some(whole(listing(vec![shop]))));
            let preference = Preference {
                state,
                ..Preference::default()
            };
            let wanted = ByProject::from([(ProjectId::of("shop"), preference)]);
            let one = judge(told, Ok(wanted), NOW);
            assert!(one.findings.is_empty(), "{one:?}");
            unknown(&one)
        };
        let not_compared = (SourceName::Projects, Reason::NotCompared, Some(2005));
        // No remote, no branch to follow, and on a commit all look like the first one.
        let without: fn(&mut Checkout) = |one| one.state.as_mut().unwrap().upstream = None;
        let gone: fn(&mut Checkout) = |one| {
            let upstream = one.state.as_mut().unwrap().upstream.as_mut();
            upstream.unwrap().ahead = None;
        };
        for change in [without, gone] {
            assert_eq!(shop(change, ProjectState::Active), [not_compared]);
            assert_eq!(shop(change, ProjectState::Hidden), []);
        }
        let empty = |one: &mut Checkout| {
            one.head = None;
            one.state.as_mut().unwrap().upstream = None;
        };
        assert_eq!(shop(empty, ProjectState::Active), [], "there is no commit");
    }

    #[test]
    fn only_a_checkout_that_is_known_to_be_gone_asks_nothing_any_more() {
        let judged = |state| {
            let mut shop = project("shop", &[Attention::Conflicted, Attention::Unpushed]);
            let one = &mut shop.checkouts[0];
            one.state.as_mut().unwrap().upstream = None;
            one.since_scan = Some(SinceScan {
                state,
                at_ms: THERE,
                run: RunId::from_random([1; 16]),
            });
            with(|told| scanned(told, Some(whole(listing(vec![shop])))))
        };
        let gone = judged(SinceState::Gone);
        assert!(
            gone.findings.is_empty() && gone.unknown.is_empty(),
            "{gone:?}"
        );
        for (state, unknown) in [(SinceState::Changed, 1), (SinceState::Unknown, 2)] {
            let one = judged(state);
            let found = (one.findings.len(), one.unknown.len());
            assert_eq!(found, (2, unknown), "{state:?}");
        }
    }

    /// Otherwise it would say that nothing is wrong after a removal that was stopped halfway.
    #[test]
    fn what_fleet_can_have_done_since_the_look_is_not_known() {
        let marked = |name, state| {
            let mut one = project(name, &[]);
            one.checkouts[0].since_scan = Some(SinceScan {
                state,
                at_ms: THERE,
                run: RunId::from_random([1; 16]),
            });
            one
        };
        let judged = |projects, error: Option<Error>| {
            let mut all = listing(projects);
            all.changes_since_scan = Some(ChangesSinceScan {
                is_changed: true,
                error,
            });
            with(|told| scanned(told, Some(whole(all))))
        };
        let clear = judged(vec![marked("shop", SinceState::Changed)], None);
        assert!(clear.unknown.is_empty(), "{clear:?}");

        let two = || {
            let names = ["shop", "site"];
            names.map(|name| marked(name, SinceState::Unknown)).into()
        };
        let damaged = || error(ErrorCode::DamagedJournal);
        for (projects, unread, code, others) in [
            (two(), None, ErrorCode::OutcomeUnknown, 1),
            (two(), Some(damaged()), ErrorCode::DamagedJournal, 2),
            (vec![], Some(damaged()), ErrorCode::DamagedJournal, 0),
        ] {
            let found = judged(projects, unread);
            assert!(found.findings.is_empty());
            let [one] = &found.unknown[..] else {
                panic!("{found:?}")
            };
            let is = (one.source, one.reason, one.other_errors);
            assert_eq!(is, (SourceName::Projects, Reason::Partial, others));
            assert_eq!(one.error.as_ref().unwrap().code, code);
        }
    }

    #[test]
    fn projects_are_partly_known_only_once() {
        let mut shop = project("shop", &[]);
        shop.checkouts[0].since_scan = Some(SinceScan {
            state: SinceState::Unknown,
            at_ms: THERE,
            run: RunId::from_random([1; 16]),
        });
        let mut problems = Problems::default();
        problems.add(error(ErrorCode::Unreadable));
        let source = Source::new(THERE - 5, listing(vec![shop]), problems);
        let found = with(|told| scanned(told, Some(source)));
        let [one] = &found.unknown[..] else {
            panic!("{found:?}")
        };
        assert_eq!((one.reason, one.other_errors), (Reason::Partial, 1));
        assert_eq!(one.error.as_ref().unwrap().code, ErrorCode::Unreadable);
    }

    #[test]
    fn a_computer_without_git_was_not_looked_at() {
        let absent = Source::absent(THERE - 5, error(ErrorCode::NotInstalled));
        let one = with(|told| scanned(told, Some(absent)));
        let failed = (SourceName::Projects, Reason::Failed, Some(2005));
        assert_eq!(unknown(&one), [failed]);
        assert_eq!(one.unknown[0].error, Some(error(ErrorCode::NotInstalled)));
        let mut looked_at = one.looked_at.iter();
        assert!(looked_at.all(|it| it.source != SourceName::Projects));
    }

    #[test]
    fn a_scan_says_what_it_did_not_see_and_what_did_not_fit() {
        let both = |change: fn(&mut Listing)| {
            let reasons = [Attention::Conflicted];
            let mut all = listing(vec![project("shop", &reasons), project("fine", &[])]);
            change(&mut all);
            let one = with(|told| scanned(told, Some(whole(all))));
            let found = checkouts(&one, 0).clone();
            let not_seen = found.checkouts[0].not_seen;
            (
                found.can_be_more_projects,
                found.can_be_more_checkouts,
                not_seen,
            )
        };
        assert_eq!(both(|_| ()), (false, false, None));
        // It has the reason already, so it is not another project.
        let cut = both(|all| all.projects[0].checkouts_left_out = 1);
        assert_eq!(cut, (false, true, None));
        let cut = both(|all| all.projects[1].checkouts_left_out = 1);
        assert_eq!(cut, (true, true, None));
        assert_eq!(both(|all| all.projects_left_out = 1), (true, true, None));

        let gone = both(|all| {
            all.projects[0].is_seen = false;
            all.projects[0].last_seen_ms = THERE - MINUTE;
        });
        let age_ms = Some(MINUTE + 2000);
        assert_eq!(gone, (false, false, Some(Ago { age_ms })));
        let gone = both(|all| all.projects[0].checkouts[0].is_seen = false);
        assert_eq!(gone, (false, false, Some(Ago { age_ms: None })));
    }

    #[test]
    fn an_old_scan_keeps_what_it_found_but_is_not_the_whole_truth() {
        let scan = |read_at_ms| {
            let all = listing(vec![project("shop", &[Attention::Unpushed])]);
            let source = Source::new(read_at_ms, all, Problems::default());
            with(|told| scanned(told, Some(source)))
        };
        let day = 24 * 60 * MINUTE;
        let one = scan(THERE + 2000 - day);
        assert_eq!(only(&one).age_ms, Some(day));
        assert!(one.unknown.is_empty());
        let one = scan(THERE + 2000 - day - 1);
        let too_old = (SourceName::Projects, Reason::TooOld, Some(day + 1));
        assert_eq!(
            (only(&one).age_ms, unknown(&one)),
            (too_old.2, vec![too_old])
        );
        // The clock there was set back, so nobody knows how old it is.
        let one = scan(THERE + 1);
        let too_old = (SourceName::Projects, Reason::TooOld, None);
        assert_eq!((only(&one).age_ms, unknown(&one)), (None, vec![too_old]));

        let missing = (SourceName::Projects, Reason::Missing, None);
        assert_eq!(unknown(&with(|told| scanned(told, None))), [missing]);
        let failed = Source::failed(THERE, error(ErrorCode::Unreadable));
        let one = with(|told| scanned(told, Some(failed)));
        let failed = (SourceName::Projects, Reason::Failed, Some(2000));
        assert_eq!(unknown(&one), [failed]);
    }
}
