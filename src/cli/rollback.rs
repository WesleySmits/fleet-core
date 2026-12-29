use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;
use std::thread::sleep;

use fleet::apply::{carry_out, granted};
use fleet::error::{Error, ErrorCode, quoted};
use fleet::failure::Failure;
use fleet::measure::clock;
use fleet::model::{Route, RunId};
use fleet::plan::{Answer, Outcome};
use fleet::remote::{self, Finished, LIMIT, MOMENT};
use fleet::rollback::propose;
use fleet::rollback::review::{Change, Outcome as Seen, Review, Run, Thing, asked, review};
use fleet::store::Store;
use fleet::sync::{News, made, patiently, undo};
use fleet::syncs::Undos;
use lexopt::{Arg, Parser};

use super::apply::there;
use super::only::{How, release};
use super::terminal::approve;
use super::text::{Text, Yes};
use super::{Reply, find_with, once, plan, sync, usage};

/// What the yes does.
const WHAT: &str = "undo this";

/// `fleet rollback`. Like `plan` and `apply` in one, and it asks nothing: whoever
/// gives this command wants to go back. A program that cannot tell what that means looks
/// with `--review` first, and passes on a yes to that.
pub fn run(args: Parser) -> Result<Reply, Failure> {
    let (args, how) = options(args)?;
    let (root, store, run) = find_with(args, "fleet rollback RUN", Store::find_run_or_sync)?;
    match how {
        How::Review => return look(&root, &store, &run).map_err(Failure::told),
        How::Do(Some(yes)) => return confirmed(&root, &store, &run, &yes),
        How::Do(None) => {}
    }
    if made(&store, &run)?.is_some() {
        let _alone = sync::alone(&store)?;
        // It can have been going on until now. One that started nothing is gone.
        let made = made(&store, &run)?.unwrap_or_default();
        let again = format!(
            "If this stops halfway, give the same command again: fleet rollback {}",
            sync::short(&run)
        );
        let undone = undo(&root, &store, &run, made, &BTreeSet::new(), &|news| {
            tell(news, &again)
        })?;
        return sync::reply(&undone, sync::Did::Undo);
    }
    one(&root, &store, &run).map_err(Failure::told)
}

fn tell(news: News, again: &str) {
    match news {
        News::Starts(_) => sync::say(again),
        News::Done(..) => sync::started(news),
    }
}

/// Takes the options out.
fn options(mut args: Parser) -> Result<(Parser, How), Error> {
    // What is left is no option, whatever it looks like.
    let mut left = vec![OsString::from("--")];
    let (mut is_review, mut yes) = (false, None);
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("review") => is_review = true,
            Arg::Long("yes") => {
                let code = args.value().map_err(usage)?;
                once(&mut yes, "--yes", code.to_string_lossy().parse()?)?;
            }
            Arg::Value(value) => left.push(value),
            other => return Err(usage(other.unexpected())),
        }
    }
    // The list is of use to a person in a terminal too.
    let how = How::new(is_review, yes, true)?;
    Ok((Parser::from_args(left), how))
}

/// `fleet rollback RUN --review`.
fn look(root: &Path, store: &Store, id: &RunId) -> Result<Reply, Error> {
    let (made, is_sync) = asked(store, id)?;
    let mut review = review(root, store, id, &made, is_sync);
    let text = list(store, &review)?;
    let mut shown = text.shown().to_owned();
    if review.planned().is_empty() {
        shown += nothing(&review);
        shown += "\n";
    } else {
        let yes = text.yes(WHAT).to_string();
        let id = sync::short(id);
        let _ = writeln!(
            shown,
            "This only looked. To {WHAT}: fleet rollback {id} --yes {yes}"
        );
        review.question = Some(text.shown().to_owned());
        review.approval_code = Some(yes);
    }
    Reply::new(&review, shown)
}

/// Why there is no question.
fn nothing(review: &Review) -> &'static str {
    let runs = || review.computers.iter().flat_map(|c| &c.runs);
    let has = |outcome| runs().any(|run| run.outcome == outcome);
    if has(Seen::Unknown) {
        "Nothing to undo was found, but Fleet could not look at everything."
    } else if has(Seen::Refused) {
        "Nothing of this can be undone now."
    } else {
        "There is nothing to undo."
    }
}

/// `fleet rollback RUN --yes CODE`. It does what that code is about, or nothing.
fn confirmed(root: &Path, store: &Store, id: &RunId, yes: &Yes) -> Result<Reply, Failure> {
    // From before the look until the end, so that no sync can come in between.
    let _alone = sync::alone(store)?;
    let (made, is_sync) = asked(store, id)?;
    let review = review(root, store, id, &made, is_sync);
    // Nobody was asked for a yes to nothing, and what can be undone may differ in a moment.
    if review.planned().is_empty() {
        let message = format!("{} Nothing was changed", nothing(&review));
        return Err(Error::new(ErrorCode::NotApproved, message).into());
    }
    approve(&list(store, &review)?, WHAT, Some(yes))?;
    if !is_sync {
        return one(root, store, id).map_err(Failure::told);
    }
    let again = format!(
        "If this stops halfway, look at what is left: fleet rollback {} --review",
        sync::short(id)
    );
    let made = made.only(&review.runs(Seen::is_for_the_yes));
    let not_started = review.runs(|outcome| outcome == Seen::NotStarted);
    let mut undone = undo(root, store, id, made, &not_started, &|news| {
        tell(news, &again)
    })?;
    review.add_left_out(&mut undone);
    sync::reply(&undone, sync::Did::Undo)
}

/// Everything that the yes is for. What is left alone can change without a new yes.
fn list(store: &Store, review: &Review) -> Result<Text, Error> {
    let mut text = Text::default();
    // An undo that began since makes the code worthless, also if that was undone itself.
    // Otherwise the same code could do the same work twice.
    let undos = Undos::find(store)?;
    let planned = review.planned();
    let begun: Vec<_> = planned.iter().map(|(_, run)| undos.of(&run.run)).collect();
    text.bind(&(&review.id, &planned, begun))?;
    for computer in &review.computers {
        text.append(&Text::passing(format!("{}\n", computer.target)));
        for run in &computer.runs {
            text.append(&Text::passing(lines(run)));
        }
        if let Some(e) = &computer.error {
            let line = format!("  error: {}: {e}\n", e.code);
            text.append(&Text::passing(line));
        }
    }
    for id in &review.undo_first {
        let line = format!(
            "First undo the later sync: fleet rollback {}\n",
            sync::short(id)
        );
        text.append(&Text::passing(line));
    }
    Ok(text)
}

fn lines(run: &Run) -> String {
    let word = match run.outcome {
        Seen::Planned => "undo",
        Seen::NotStarted => {
            "take back what never started, or stops halfway if it starts before that"
        }
        Seen::Unchanged => "as it was before already",
        Seen::Refused => "leave alone",
        Seen::Unknown => "not known",
    };
    let mut text = format!("  {word}: {} for {}\n", run.skill, run.product);
    if let Some(e) = &run.reason {
        let _ = writeln!(text, "    {}: {e}", e.code);
    }
    for Change { path, now, then } in &run.changes {
        let (path, now, then) = (quoted(path), thing(now, true), thing(then, false));
        let _ = writeln!(text, "    {path}: {now} becomes {then}");
    }
    text
}

fn thing(thing: &Thing, is_now: bool) -> String {
    match thing {
        Thing::Nothing => "nothing".into(),
        Thing::Release { version, tree } => release(version, tree),
        Thing::Link { to } => format!("your link to {}", quoted(to)),
        // It is in its own place then.
        Thing::Kept { .. } if is_now => "what you have there".into(),
        Thing::Kept { r#in } => format!("what you had there, kept in {}", quoted(r#in)),
    }
}

/// `fleet rollback` of one run.
fn one(root: &Path, store: &Store, run: &RunId) -> Result<Reply, Error> {
    let sent = remote::sent(store, run)?;
    let route = sent.as_ref().map(|sent| &sent.route);
    let finished = match &sent {
        Some(sent) => {
            let go = || remote::rollback(store, sent, LIMIT, |plan, clock| granted(plan, clock()));
            go().or_else(|e| match e.code {
                // Something else can be in the middle of that run.
                ErrorCode::UnsettledRun => {
                    sleep(MOMENT);
                    go()
                }
                _ => Err(e),
            })?
        }
        None => here(root, store, run)?,
    };
    match finished {
        Finished::Not(answer) => not_now(&answer, run, route),
        Finished::Run(done) => there(*done, route),
    }
}

fn here(root: &Path, store: &Store, run: &RunId) -> Result<Finished, Error> {
    let answer = patiently(store, || propose(store, root, run, clock))?;
    carry_out(store, root, answer).map_err(|e| match e.code {
        ErrorCode::OutcomeUnknown => e,
        code => {
            let message =
                format!("{e}; nothing was changed. 'fleet rollback {run}' tries it again");
            Error::new(code, message)
        }
    })
}

fn not_now(answer: &Answer, run: &RunId, route: Option<&Route>) -> Result<Reply, Error> {
    let there = plan::there(&answer.target, route);
    let Outcome::Refused(refusals) = &answer.outcome else {
        let text = format!(
            "{there}Nothing to change: every link is as it was before run {run}.\nNo plan was stored.\n"
        );
        return Reply::new(answer, text);
    };
    let text = there + &plan::refused(&format!("Run {run} cannot be rolled back"), refusals);
    let mut reply = Reply::new(answer, text)?;
    reply.exit = ErrorCode::NotManaged.exit_code();
    Ok(reply)
}
