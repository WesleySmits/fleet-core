//! Plans and runs on another computer, each in one conversation. That computer
//! decides and does everything itself. This one checks what it says, before a
//! person sees it and again before it counts as an outcome.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use super::{LIMIT, advise, known, paired, route, unknown};
use crate::apply::{Applied, granted};
use crate::contract::{decode, encode};
use crate::error::{Error, ErrorCode};
use crate::inspect::{LinkReport, Now, RunReport, unreadable, untold};
use crate::model::{
    Desired, Digest, Enrolment, Grant, Millis, Package, Paired, Plan, PlanAction, PlanBody, Route,
    RunId, RunState, Sent, TargetId, Wanted,
};
use crate::plan::{Answer, Ask, Outcome, Subject, asked, subject};
use crate::rollback::{left_nothing, still_wanted};
use crate::ssh::{Connection, PATIENCE, talk};
use crate::store::{ADVICE, Store};
use crate::worker::Client;

/// How long to wait before trying again when another command seems to be busy there.
pub const MOMENT: Duration = Duration::from_secs(2);

/// What a run on another computer did.
#[derive(Clone, Debug)]
pub struct Done {
    pub applied: Applied,
    pub plan: Plan,
    pub report: RunReport,
}

/// How it went when a plan was made and carried out at once.
#[derive(Clone, Debug)]
pub enum Finished {
    /// There was nothing to do, or it cannot be done.
    Not(Answer),
    Run(Box<Done>),
}

/// Makes the grant, or asks a person first. It gets the clock of the other computer, because
/// that one judges how long the grant lasts.
pub trait Approve: FnOnce(&Plan, &dyn Fn() -> Millis) -> Result<Grant, Error> {}
impl<F: FnOnce(&Plan, &dyn Fn() -> Millis) -> Result<Grant, Error>> Approve for F {}

fn path(run: &RunId) -> String {
    format!("sent/{run}.json")
}

/// How it went for one of several skills. Has the run if nobody knows how it ended, and
/// after [`rollback_all`] without `start` if it never began.
pub type Ended = (Option<RunId>, Result<Finished, Error>);

fn ended_path(run: &RunId) -> String {
    format!("ended/{run}.json")
}

impl Done {
    /// How this undo on another computer ended, as far as this one heard it. `None` if
    /// nobody here knows.
    pub(crate) fn heard(store: &Store, plan: &Plan) -> Option<RunState> {
        let bytes = store.read(&ended_path(&plan.run)).ok()??;
        let report: RunReport = decode(&bytes).ok()?;
        report.check(plan).ok()?;
        report.state
    }
}

/// The plan of this run, if it is about another computer.
pub fn sent(store: &Store, run: &RunId) -> Result<Option<Sent>, Error> {
    let Some(bytes) = store.read(&path(run))? else {
        return Ok(None);
    };
    let sent = decode(&bytes).and_then(|sent: Sent| match sent.plan.run == *run {
        true => Ok(Some(sent)),
        false => {
            let message = format!("it is about another run, {}", sent.plan.run);
            Err(Error::new(ErrorCode::DamagedPlan, message))
        }
    });
    sent.map_err(|e| {
        let message = format!("cannot use {}: {e}{ADVICE}", store.at(&path(run)));
        Error::new(ErrorCode::DamagedPlan, message)
    })
}

/// Makes a plan there, and keeps it there and here. `sources` is the folder of
/// the lock file.
pub fn plan(
    root: &Path,
    desired: &Desired,
    sources: &str,
    ask: Ask,
    limit: Duration,
) -> Result<Answer, Error> {
    install_with(root, desired, ask, limit, |talk, ask| {
        let answer = talk.propose(desired, Some(sources), ask)?;
        if let Outcome::Planned(plan) = &answer.outcome {
            talk.keep(plan)?;
        }
        Ok(answer)
    })
}

/// Makes a plan there, asks for approval and carries it out.
pub fn install(
    root: &Path,
    desired: &Desired,
    sources: &str,
    ask: Ask,
    limit: Duration,
    approve: impl Approve,
) -> Result<Finished, Error> {
    install_with(root, desired, ask, limit, |talk, ask| {
        let answer = talk.propose(desired, Some(sources), ask)?;
        talk.finish(answer, approve, |_| Ok(()))
    })
}

fn install_with<T>(
    root: &Path,
    desired: &Desired,
    ask: Ask,
    limit: Duration,
    work: impl FnOnce(&mut Talk, &Ask) -> Result<T, Error>,
) -> Result<T, Error> {
    let route = route(desired, &ask.target)?;
    asked(desired, &ask)?;
    let store = Store::open_existing(root)?.ok_or_else(|| unknown(&ask.target))?;
    let (paired, _) = known(&store, desired, &ask.target)?;
    with(&store, route, &paired, limit, None, |talk| work(talk, &ask))
}

/// Carries out a plan that was made there before, after approval.
pub fn apply(
    store: &Store,
    sent: &Sent,
    limit: Duration,
    approve: impl Approve,
) -> Result<Done, Error> {
    let plan = &sent.plan;
    about(store, sent, limit, |talk| {
        // Nobody is asked about a run that was carried out already.
        let report = talk.inspect(plan)?;
        let (applied, report) = match report.state {
            Some(state) if state.is_final() => (Applied::Before, report),
            // If it was started and is not finished, the target says so before
            // anybody is asked.
            _ => {
                // A crash can have come between storing it and making that last.
                store.flush("sent")?;
                talk.carry_out(plan, approve, |_| Ok(()))?
            }
        };
        Ok(done(applied, plan, report))
    })
}

/// Undoes a run there. `approve` makes the grant.
pub fn rollback(
    store: &Store,
    sent: &Sent,
    limit: Duration,
    approve: impl Approve,
) -> Result<Finished, Error> {
    about(store, sent, limit, |talk| {
        let answer = talk.propose_rollback(&sent.plan)?;
        talk.finish(answer, approve, |_| Ok(()))
    })
}

/// Installs all of these on one computer without a question, because the
/// configuration asks for them. `start` is called before a run can start, and
/// prevents that with an error. Without it, this only makes the plans. `told` hears how each ended. An error is about the
/// computer: nothing was done for those that `told` did not hear about.
pub fn install_all(
    store: &Store,
    desired: &Desired,
    sources: &str,
    (id, expected): (&TargetId, Option<Option<&str>>),
    asks: &[Ask],
    start: Option<impl Fn(&Ask, &RunId) -> Result<(), Error>>,
    mut told: impl FnMut(&Ask, Ended),
) -> Result<(), Error> {
    let route = route(desired, id)?;
    let (paired, _) = known(store, desired, id)?;
    let instance = paired.enrolment.target.instance.to_string();
    if expected.is_some_and(|expected| expected != Some(&*instance)) {
        let message = format!("{id} was paired again after somebody looked at it");
        return Err(Error::new(ErrorCode::NotApproved, message));
    }
    let find = |ask: &Ask| {
        let about = subject(store, desired, sources, ask)?;
        if let (Some(product), Some(file)) = (&ask.product, about.file) {
            paired.enrolment.check_instructions(product, file)?;
        }
        Ok(about)
    };
    let mut allowed = Vec::new();
    for ask in asks {
        match find(ask) {
            Ok(about) => allowed.push((ask, about)),
            Err(e) => told(ask, (None, Err(e))),
        }
    }
    let propose = |talk: &mut Talk, (ask, about): &(&Ask, Subject)| {
        talk.propose(&about.desired, about.sources, ask)
    };
    let start = start.map(|start| move |(ask, _): &(&Ask, Subject), run: &RunId| start(ask, run));
    let told = |(ask, _): &(&Ask, Subject), ended| told(ask, ended);
    each(store, route, &paired, &allowed, propose, start, told)
}

/// Undoes all of these runs on one computer, in this order. Those of which nothing
/// is known here any more are refused first. The rest is the same. Without `start` it
/// undoes nothing and takes nothing back: `told` then hears of a plan, which stays there
/// until it expires, or gets the run if that never began. Those in `not_started` are only
/// kept from starting.
pub fn rollback_all<T>(
    store: &Store,
    id: &TargetId,
    runs: &[(T, RunId)],
    not_started: &BTreeSet<RunId>,
    start: Option<impl Fn(&T, &RunId) -> Result<(), Error>>,
    mut told: impl FnMut(&T, Ended),
) -> Result<(), Error> {
    let (paired, _) = paired(store, id)?;
    let find = |run: &RunId| {
        let sent = sent(store, run)?.ok_or_else(|| gone(run))?;
        may_ask(store, &sent, &paired)?;
        Ok(sent)
    };
    let mut known = Vec::new();
    for (one, run) in runs {
        match find(run) {
            Ok(sent) => known.push((one, sent)),
            Err(e) => told(one, (None, Err(e))),
        }
    }
    let Some((_, Sent { route, .. })) = known.first() else {
        return Ok(());
    };
    let (only_looks, is_new) = (start.is_none(), Cell::new(false));
    let propose = |talk: &mut Talk, (_, sent): &(&T, Sent)| {
        let found = talk.inspect(&sent.plan)?;
        let mut state = found.state;
        is_new.set(only_looks && state.is_none());
        if is_new.get() {
            return never_began(&sent.plan, &found);
        }
        if state.is_none() {
            // The grant can still be on its way.
            state = talk.reconcile(&sent.plan)?.1.state;
        }
        match left_nothing(&sent.plan, state) {
            Some(answer) => Ok(answer),
            None => {
                still_wanted(&sent.plan.run, not_started)?;
                talk.propose_rollback(&sent.plan)
            }
        }
    };
    let start = start.map(|start| move |(one, _): &(&T, Sent), run: &RunId| start(one, run));
    let told = |(one, sent): &(&T, Sent), (run, ended): Ended| {
        let is_new = is_new.get() && ended.is_ok();
        told(one, (run.or(is_new.then(|| sent.plan.run.clone())), ended));
    };
    each(store, route, &paired, &known, propose, start, told)
}

/// The answer about a run without a journal there. If what it would have placed is there,
/// only that computer can find out whose it is, and only by taking the run back.
fn never_began(plan: &Plan, found: &RunReport) -> Result<Answer, Error> {
    let is_there = |link: &LinkReport| matches!(link.now, Some(Now::AsAfter | Now::Modified));
    if found.links.iter().any(is_there) {
        let message = format!(
            "there is no journal of run {} there, while something is as this run would have \
             left it. Another run can have done that, or the journal is lost",
            plan.run
        );
        return Err(Error::new(ErrorCode::NothingToRollBack, message));
    }
    unreadable(found).map_or(Ok(()), Err)?;
    let state = Some(RunState::Abandoned);
    Ok(left_nothing(plan, state).expect("such a run left nothing"))
}

fn gone(run: &RunId) -> Error {
    let message = format!("the plan of run {run} is not here any more");
    Error::new(ErrorCode::UnknownRun, message)
}

/// Does all of it in one conversation. The other computer ends that after an error,
/// so what comes after an error about one skill gets a new one.
fn each<T>(
    store: &Store,
    route: &Route,
    paired: &Paired,
    mut left: &[T],
    propose: impl Fn(&mut Talk, &T) -> Result<Answer, Error>,
    start: Option<impl Fn(&T, &RunId) -> Result<(), Error>>,
    mut told: impl FnMut(&T, Ended),
) -> Result<(), Error> {
    let mut has_waited = false;
    while !left.is_empty() {
        let (mut run, mut is_lost) = (None, true);
        let result = converse(store, route, paired, LIMIT, |talk| {
            while let [one, rest @ ..] = left {
                run = None;
                let done = propose(talk, one).and_then(|answer| {
                    let Some(start) = &start else {
                        return Ok(Finished::Not(answer));
                    };
                    let approve = |plan: &Plan, clock: &dyn Fn() -> Millis| granted(plan, clock());
                    talk.finish(answer, approve, |plan| {
                        run = Some(plan.run.clone());
                        start(one, &plan.run)
                    })
                });
                is_lost = talk.client.is_over();
                told(one, (None, Ok(done?)));
                left = rest;
            }
            Ok(())
        });
        let Err(e) = result else {
            return Ok(());
        };
        match e.code {
            // It can still be busy with it, so this is no time for another one.
            ErrorCode::OutcomeUnknown => {
                told(&left[0], (run, Err(e)));
                return Ok(());
            }
            // Something else can be in the middle of that run.
            ErrorCode::UnsettledRun | ErrorCode::Busy if !has_waited => {
                has_waited = true;
                sleep(MOMENT);
                continue;
            }
            ErrorCode::UnsettledRun => return Err(e),
            _ if is_lost => return Err(advise(&paired.enrolment.target.id, e)),
            _ => told(&left[0], (None, Err(e))),
        }
        left = &left[1..];
    }
    Ok(())
}

/// What the run did, and what is there now.
pub fn inspect(store: &Store, sent: &Sent, limit: Duration) -> Result<RunReport, Error> {
    about(store, sent, limit, |talk| talk.inspect(&sent.plan))
}

/// Finishes the run there, or puts everything back.
pub fn reconcile(store: &Store, sent: &Sent, limit: Duration) -> Result<Done, Error> {
    let plan = &sent.plan;
    about(store, sent, limit, |talk| {
        let (applied, report) = talk.reconcile(plan)?;
        Ok(done(applied, plan, report))
    })
}

fn done(applied: Applied, plan: &Plan, report: RunReport) -> Done {
    let plan = plan.clone();
    Done {
        applied,
        plan,
        report,
    }
}

/// The outcome, if it really is the one of this plan.
fn certain(plan: &Plan, ended: (Applied, RunReport)) -> Result<(Applied, RunReport), Error> {
    let (_, report) = &ended;
    let checked = report.check(plan).and_then(|()| match report.state {
        Some(_) => Ok(()),
        None => {
            let message = "the computer there says that it did nothing and that it did";
            Err(Error::new(ErrorCode::InvalidMessage, message))
        }
    });
    checked.map(|()| ended).map_err(|e| untold(&plan.run, &e))
}

/// For a run that is known here. It has to be about the installation that this
/// computer is paired with now.
fn about<T>(
    store: &Store,
    sent: &Sent,
    limit: Duration,
    work: impl FnOnce(&mut Talk) -> Result<T, Error>,
) -> Result<T, Error> {
    let plan = &sent.plan;
    let (paired, _) = paired(store, &plan.body.target.id)?;
    may_ask(store, sent, &paired)?;
    with(store, &sent.route, &paired, limit, Some(&plan.run), work)
}

fn may_ask(store: &Store, sent: &Sent, paired: &Paired) -> Result<(), Error> {
    let (plan, known) = (&sent.plan, paired.enrolment.identity());
    plan.check(&plan.run, &known, Millis::MAX)
        .map_err(|e| store.name_file(&path(&plan.run), e))
}

/// One conversation. An error other than `OutcomeUnknown` means that it changed
/// nothing there. The run that it is about can have done so before.
pub(super) fn with<T>(
    store: &Store,
    route: &Route,
    paired: &Paired,
    limit: Duration,
    run: Option<&RunId>,
    work: impl FnOnce(&mut Talk) -> Result<T, Error>,
) -> Result<T, Error> {
    let id = &paired.enrolment.target.id;
    let result = converse(store, route, paired, limit, work);
    result.map_err(|e| match e.code {
        ErrorCode::OutcomeUnknown | ErrorCode::NotApproved => e,
        code => {
            let mut message = format!("{}; this command changed nothing on {id}", advise(id, e));
            if let Some(run) = run {
                message += &format!(", and does not tell what run {run} did before");
            }
            Error::new(code, message)
        }
    })
}

fn converse<T>(
    store: &Store,
    route: &Route,
    paired: &Paired,
    limit: Duration,
    work: impl FnOnce(&mut Talk) -> Result<T, Error>,
) -> Result<T, Error> {
    talk(route, limit, PATIENCE, |connection| {
        let started = Instant::now();
        let (client, welcome) = Client::open(connection, connection, paired)?;
        work(&mut Talk {
            client,
            connection,
            store,
            route,
            there: &paired.enrolment,
            said_ms: welcome.now_ms,
            started,
        })
    })
}

pub(super) struct Talk<'a> {
    pub client: Client<&'a Connection, &'a Connection>,
    pub connection: &'a Connection,
    pub store: &'a Store,
    pub route: &'a Route,
    pub there: &'a Enrolment,
    /// What its clock said.
    said_ms: Millis,
    /// Before it said that, so that a plan it made since is never from the future.
    started: Instant,
}

impl Talk<'_> {
    /// Its clock, so that two clocks that differ do no harm.
    pub fn now(&self) -> Millis {
        let passed = self.started.elapsed().as_millis() as Millis;
        self.said_ms.saturating_add(passed)
    }

    /// `sources` is `None` if everything that can be lacking there is stored here already.
    fn propose(
        &mut self,
        desired: &Desired,
        sources: Option<&str>,
        ask: &Ask,
    ) -> Result<Answer, Error> {
        let (product, _) = asked(desired, ask)?;
        let wanted = Wanted::new(desired, &ask.skill, ask.remove)?;
        self.connection.more_time();
        let mut answer = self.client.propose(ask.clone(), wanted)?;
        check(
            &answer,
            (&ask.target, product, &ask.skill) == (&answer.target, &answer.product, &answer.skill),
        )?;
        match &mut answer.outcome {
            Outcome::Planned(plan) => {
                let now = self.now();
                let (skill, take_over) = (&ask.skill, ask.may());
                match ask.remove {
                    true => self
                        .there
                        .check_removal(plan, desired, product, skill, now)?,
                    false => self
                        .there
                        .check_install(plan, desired, product, skill, take_over, now)?,
                }
                self.is_new(&plan.run)?;
                plan.sources = sources.map(Into::into);
            }
            // There is nothing to compare: it is not there, or so they say.
            Outcome::Unchanged(_) if ask.remove => {}
            Outcome::Unchanged(packages) => {
                desired.check_unchanged(&ask.skill, packages)?;
            }
            Outcome::Refused(_) => {}
        }
        Ok(answer)
    }

    fn propose_rollback(&mut self, undone: &Plan) -> Result<Answer, Error> {
        self.connection.more_time();
        let answer = self.client.propose_rollback(&undone.run)?;
        let body = &undone.body;
        check(
            &answer,
            (&body.target.id, &body.product, &body.skill)
                == (&answer.target, &answer.product, &answer.skill),
        )?;
        if let Outcome::Planned(plan) = &answer.outcome {
            self.there.check_rollback(plan, undone, self.now())?;
            self.is_new(&plan.run)?;
        }
        Ok(answer)
    }

    /// Otherwise a command about one run could do something to another one.
    pub fn is_new(&self, run: &RunId) -> Result<(), Error> {
        match self.store.find_run_or_operation(run.as_str()) {
            Err(e) if e.code == ErrorCode::UnknownRun => Ok(()),
            Err(e) => Err(e),
            Ok(run) => {
                let message = format!("the plan from there has the ID of another run, {run}");
                Err(Error::new(ErrorCode::InvalidMessage, message))
            }
        }
    }

    fn keep(&self, plan: &Plan) -> Result<(), Error> {
        let sent = Sent {
            route: self.route.clone(),
            plan: plan.clone(),
        };
        self.store.create(&path(&plan.run), &encode(&sent)?)
    }

    /// `start` is the last thing before the grant is sent.
    fn finish(
        &mut self,
        answer: Answer,
        approve: impl Approve,
        start: impl FnOnce(&Plan) -> Result<(), Error>,
    ) -> Result<Finished, Error> {
        let Outcome::Planned(plan) = &answer.outcome else {
            return Ok(Finished::Not(answer));
        };
        let (applied, report) = self.carry_out(plan, approve, |talk| {
            talk.keep(plan)?;
            start(plan)
        })?;
        Ok(Finished::Run(Box::new(done(applied, plan, report))))
    }

    fn inspect(&mut self, plan: &Plan) -> Result<RunReport, Error> {
        self.connection.more_time();
        let report = self.client.inspect(&plan.run)?;
        report.check(plan)?;
        Ok(report)
    }

    fn reconcile(&mut self, plan: &Plan) -> Result<(Applied, RunReport), Error> {
        self.connection.more_time();
        let ended = self.client.reconcile(&plan.run)?;
        self.certain(plan, ended)
    }

    /// The outcome, if it really is the one of this plan. That of an undo is written down
    /// here, because `fleet syncs` tells it without asking anybody. If that fails, it stays
    /// unknown here.
    fn certain(
        &self,
        plan: &Plan,
        ended: (Applied, RunReport),
    ) -> Result<(Applied, RunReport), Error> {
        let (applied, report) = certain(plan, ended)?;
        let is_undo = matches!(plan.body.action, PlanAction::Rollback { .. });
        if is_undo && report.state.is_some_and(RunState::is_final) {
            let path = ended_path(&plan.run);
            let _ = encode(&report).and_then(|bytes| self.store.replace(&path, &bytes));
        }
        Ok((applied, report))
    }

    /// `approved` is called before anything more is said. When it returns, this
    /// computer must be able to ask about the run, whatever happens then.
    fn carry_out(
        &mut self,
        plan: &Plan,
        approve: impl Approve,
        approved: impl FnOnce(&Self) -> Result<(), Error>,
    ) -> Result<(Applied, RunReport), Error> {
        // Nobody should approve what cannot be sent.
        let missing = self.missing(plan)?;
        for package in plan.body.arriving() {
            self.collect(plan, package, &missing)?;
        }
        let grant = approve(plan, &|| self.now())?;
        approved(self)?;
        // Somebody may have taken minutes to answer.
        let missing = self.missing(plan)?;
        if !missing.is_empty() {
            self.send(plan, missing)?;
        }
        self.connection.more_time();
        let ended = self.client.apply(&plan.run, &grant)?;
        self.certain(plan, ended)
    }

    /// What the target lacks. It can only ask for files of this plan. In a
    /// rollback they are what was there before, and only the target says what that
    /// was. So then they also have to be files that came from here.
    fn missing(&mut self, plan: &Plan) -> Result<BTreeSet<Digest>, Error> {
        self.connection.more_time();
        let missing = self.client.missing(&plan.run)?;
        if missing.is_empty() {
            return Ok(BTreeSet::new());
        }
        let brought = match plan.body.action {
            PlanAction::Install | PlanAction::Remove => None,
            PlanAction::Rollback { .. } => Some(self.brought()?),
        };
        let (mut planned, mut ours) = (BTreeSet::new(), BTreeSet::new());
        for package in plan.body.arriving() {
            let files = package.files.iter().map(|file| &file.sha256);
            planned.extend(files.clone());
            if brought.as_ref().is_none_or(|b| b.contains(&package.tree)) {
                ours.extend(files);
            }
        }
        for digest in &missing {
            let (code, why) = match (planned.contains(digest), ours.contains(digest)) {
                (true, true) => continue,
                (true, false) => (ErrorCode::MissingObject, "did not come from this one"),
                (false, _) => (ErrorCode::NotPermitted, "is not in the plan"),
            };
            let message = format!("the computer there asks for the file {digest}, which {why}");
            return Err(Error::new(code, message));
        }
        Ok(missing.into_iter().collect())
    }

    /// The trees that this computer planned to bring there. Each was compared with
    /// the lock file.
    fn brought(&self) -> Result<BTreeSet<Digest>, Error> {
        let names = self.store.list("sent")?;
        let runs = names.iter().filter_map(|name| name.strip_suffix(".json"));
        // A damaged one is no evidence of anything.
        let sent = runs.filter_map(|run| sent(self.store, &run.parse().ok()?).ok()?);
        let bodies = sent
            .map(|sent| sent.plan.body)
            .filter(|body| body.action == PlanAction::Install && body.target == self.there.target);
        let trees = |body: PlanBody| {
            let trees = body.arriving().map(|package| package.tree.clone());
            trees.collect::<Vec<_>>()
        };
        Ok(bodies.flat_map(trees).collect())
    }

    /// Copies what is needed of this package to the state folder, where it cannot
    /// change any more without being noticed.
    fn collect(
        &self,
        plan: &Plan,
        package: &Package,
        missing: &BTreeSet<Digest>,
    ) -> Result<(), Error> {
        let digests = package.files.iter().map(|file| file.sha256.clone());
        let digests: Vec<_> = digests.filter(|digest| missing.contains(digest)).collect();
        let lacking = self.store.missing_objects(&digests)?;
        match (lacking.first(), &plan.sources) {
            (None, _) => Ok(()),
            (Some(_), Some(sources)) => self.store.import_package(Path::new(sources), package),
            (Some(digest), None) => {
                let message = format!(
                    "a file of {} is on neither of the two computers any more: {digest}",
                    package.name
                );
                Err(Error::new(ErrorCode::MissingObject, message))
            }
        }
    }

    fn send(&mut self, plan: &Plan, missing: BTreeSet<Digest>) -> Result<(), Error> {
        let (store, connection) = (self.store, self.connection);
        let read = |digest: &Digest| {
            let mut contents = Vec::new();
            store.read_object(digest, &mut contents)?;
            Ok(contents)
        };
        connection.more_time();
        let list = missing.into_iter().collect();
        self.client
            .send(&plan.run, list, read, || connection.time_to_arrive())
    }
}

/// Refuses an answer to another question, and a refusal without a reason.
fn check(answer: &Answer, is_right: bool) -> Result<(), Error> {
    let is_empty = matches!(&answer.outcome, Outcome::Refused(refusals) if refusals.is_empty());
    if is_right && !is_empty {
        return Ok(());
    }
    let message = "the computer there answered another question than it was asked";
    Err(Error::new(ErrorCode::InvalidMessage, message))
}
