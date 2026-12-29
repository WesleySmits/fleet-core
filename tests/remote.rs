//! One skill from the controller to a second computer, over the real `ssh` and
//! `sshd`, and everything that can go wrong on the way.

#[allow(dead_code)]
#[path = "support/route.rs"]
mod route;
#[allow(dead_code)]
mod support;
#[allow(dead_code)]
#[path = "support/talk.rs"]
mod talk;
#[allow(dead_code)]
#[path = "support/terminal.rs"]
mod terminal;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use fleet::apply::{Applied, action};
use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::inspect::RunReport;
use fleet::model::*;
use fleet::plan::{Answer, Ask, Outcome};
use fleet::remote::{self, Done, Finished};
use fleet::worker::{Reply, Request};
use route::*;
use talk::*;
use terminal::{Terminal, bystanders, bystanders_now, each, owner};
use world::*;

const SELECT: [&str; 4] = [
    "--target",
    "laptop",
    "--select",
    "skill:example/format-note",
];

fn apply_args() -> Vec<&'static str> {
    [&["apply"], &SELECT[..]].concat()
}

/// Two computers that know each other.
fn paired_two() -> Two {
    let two = Two::new();
    two.pair();
    bystanders(&two.laptop);
    two
}

fn ask() -> Ask {
    Ask {
        target: id(),
        product: None,
        skill: SKILL.parse().unwrap(),
        take_over: false,
        same: false,
        remove: false,
    }
}

/// What a person approves with `yes`.
fn yes(plan: &Plan, clock: &dyn Fn() -> Millis) -> Result<Grant, Error> {
    let (now, body) = (clock(), &plan.body);
    let person = Actor::person(&body.owner)?;
    Ok(Grant {
        run: plan.run.clone(),
        plan: plan.digest.clone(),
        owner: body.owner.clone(),
        target: body.target.clone(),
        actions: BTreeSet::from([action(&body.action)]),
        granted_to: person.clone(),
        granted_by: person,
        granted_at_ms: now,
        expires_at_ms: plan.valid_until(now)?,
    })
}

fn install(
    two: &Two,
    approve: impl FnOnce(&Plan, &dyn Fn() -> Millis) -> Result<Grant, Error>,
) -> Result<Finished, Error> {
    let (root, desired, sources) = (two.desk.root(), two.desired(), two.desk.path(""));
    let sources = sources.to_str().unwrap();
    let result = remote::install(&root, &desired, sources, ask(), LIMIT, approve);
    two.print(format!("{result:?}"));
    result
}

fn installed(two: &Two) -> Done {
    match install(two, yes) {
        Ok(Finished::Run(done)) => {
            assert_eq!(done.report.state, Some(RunState::Committed), "{done:?}");
            *done
        }
        other => panic!("{other:?}"),
    }
}

/// Every run that the controller knows of.
fn sent(two: &Two) -> Vec<Sent> {
    let store = two.desk.store();
    let names = store.list("sent").unwrap();
    let ids = names.iter().map(|name| name.trim_end_matches(".json"));
    let sent = ids.map(|id| remote::sent(&store, &id.parse().unwrap()));
    sent.map(|sent| sent.unwrap().unwrap()).collect()
}

/// The version that a link on the target leads to.
fn version(two: &Two, name: &str) -> Option<String> {
    let text = fs::read_to_string(two.laptop.skill(name).join("SKILL.md")).ok()?;
    text.split(' ').nth(1).map(Into::into)
}

fn versions(two: &Two) -> [Option<String>; 2] {
    ["format-note", "other"].map(|name| version(two, name))
}

fn both_at(version: &str) -> [Option<String>; 2] {
    [Some(version.into()), Some(version.into())]
}

/// Everything on the target that a run could change.
fn there(two: &Two) -> (Vec<String>, Vec<RunId>) {
    let store = two.laptop.store();
    (two.laptop.untouched(), store.runs().unwrap())
}

/// The program of the target is this one from now on: a worker with somebody in
/// between, who does this job.
fn relay(two: &Two, job: &str) {
    let folder = two.ssh("");
    let folder = folder.to_str().unwrap().trim_end_matches('/');
    let job = match job {
        "" => format!("exec {folder}/fleet worker >&3"),
        job => format!("TEST_RELAY='{job}' exec {} --skip {folder}", test_program()),
    };
    two.script("relay", &job);
    two.configure(&[("ssh/fleet\"", "ssh/relay\"")]);
}

#[test]
fn other_process() {
    if let Ok(job) = std::env::var("TEST_RELAY") {
        let folder = std::env::args().next_back().unwrap();
        carry(&job, Path::new(&folder));
    } else if let Some(folder) = std::env::var_os("TEST_SSHD") {
        connect(Path::new(&folder));
    }
}

/// One frame, or what there is of it.
fn read_one(input: &mut impl Read) -> Vec<u8> {
    let mut frame = Vec::new();
    input.take(5).read_to_end(&mut frame).unwrap();
    if frame.len() == 5 {
        let length = u32::from_be_bytes(frame[1..].try_into().unwrap());
        input.take(length.into()).read_to_end(&mut frame).unwrap();
    }
    frame
}

/// By which the job `clock` puts the clock of the target forward.
const LATER: Millis = 5 * 60_000;

/// Hands on every message. The job can be to cut the connection at one of them,
/// or to change the answers. It also keeps what was said.
fn carry(job: &str, folder: &Path) {
    let words: Vec<_> = job.split(' ').map(str::to_owned).collect();
    let mut worker = Command::new(folder.join("fleet"))
        .arg("worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (mut requests, mut replies) = (worker.stdin.take().unwrap(), worker.stdout.take().unwrap());
    static IS_OVER: AtomicBool = AtomicBool::new(false);
    static COUNTS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    // The kinds of the two sides, `requests` and `replies`.
    let is_cut = {
        let words = words.clone();
        move |side: usize, number: u64, place: &str| {
            let name = ["requests", "replies"][side];
            words == ["cut", name, &number.to_string(), place]
        }
    };
    let cut = {
        let (is_cut, folder) = (is_cut.clone(), folder.to_owned());
        move |side: usize, number: u64, place: &str| {
            if !is_cut(side, number, place) {
                return;
            }
            let pid = fs::read_to_string(folder.join("pid")).unwrap();
            fs::write(folder.join("was-cut"), "").unwrap();
            run("/bin/kill", &["-9", &pid]);
            std::process::exit(1);
        }
    };
    let hand_on = move |side: usize, frame: &[u8], output: &mut dyn Write| {
        let number = COUNTS[side].fetch_add(1, Ordering::Relaxed) + 1;
        cut(side, number, "start");
        // Not even the length is complete, or not all of the contents.
        for (part, place) in [(3, "head"), (5 + (frame.len() - 5) / 2, "middle")] {
            if words.last().is_some_and(|word| word == place) {
                let _ = output.write_all(&frame[..part]);
                let _ = output.flush();
                cut(side, number, place);
                let _ = output.write_all(&frame[part..]);
                let _ = output.flush();
                return;
            }
        }
        // No answer to this message may slip through before the cut.
        if is_cut(side, number, "end") {
            IS_OVER.store(true, Ordering::SeqCst);
        } else if IS_OVER.load(Ordering::SeqCst) {
            loop {
                thread::park();
            }
        }
        let _ = output.write_all(frame);
        let _ = output.flush();
        cut(side, number, "end");
    };
    let end_here = {
        let folder = folder.to_owned();
        move || -> ! {
            let pid = fs::read_to_string(folder.join("pid")).unwrap();
            run("/bin/kill", &["-9", &pid]);
            std::process::exit(1);
        }
    };
    let (job_up, folder_up, worker_up) = (job.to_owned(), folder.to_owned(), worker.id());
    // What this job needs to give both sides another clock.
    let leak = Arc::new(Leak::default());
    let leak_down = leak.clone();
    let known: Option<Paired> =
        (job == "clock").then(|| decode(&fs::read(folder.join("known-pairing")).unwrap()).unwrap());
    let exchanges: Arc<Mutex<Vec<Exchange>>> = Arc::default();
    let opening: Arc<Mutex<Option<Nonce>>> = Arc::default();
    let (known_up, exchanges_up, opening_up) = (known.clone(), exchanges.clone(), opening.clone());
    let (up, mut said) = (
        hand_on.clone(),
        fs::File::create(folder.join("said")).unwrap(),
    );
    thread::spawn(move || {
        loop {
            let mut frame = read_one(&mut std::io::stdin());
            if frame.is_empty() {
                return;
            }
            if let Some(known) = &known_up {
                match decode(&frame[5..]).unwrap() {
                    Request::Hello { session, .. } => {
                        *opening_up.lock().unwrap() = Some(session.unwrap().nonce);
                    }
                    Request::Authenticate { .. } => {
                        let proof = exchanges_up.lock().unwrap()[0]
                            .seal(&known.secret, Purpose::Authenticate);
                        frame = request(&Request::Authenticate { proof });
                    }
                    _ => {}
                }
            }
            said.write_all(&frame).unwrap();
            let is_approval = matches!(decode(&frame[5..]), Ok(Request::Apply { .. }));
            if job_up == "leak" && is_approval {
                frame = leak.approved(&frame);
            }
            if job_up == "hold" && is_approval {
                let pid = worker_up.to_string();
                run("/bin/kill", &["-STOP", &pid]);
                requests.write_all(&frame).unwrap();
                fs::write(folder_up.join("held"), pid).unwrap();
                end_here();
            }
            up(0, &frame, &mut requests);
        }
    });
    let mut output = third();
    loop {
        let mut frame = read_one(&mut replies);
        if frame.is_empty() {
            break;
        }
        if let Some(number) = job.strip_prefix("lie ") {
            let mut answer: Reply = decode(&frame[5..]).unwrap();
            (LIES[number.parse::<usize>().unwrap()].3)(&mut answer);
            frame = reply(&answer);
        }
        if job == "leak" {
            let mut answer: Reply = decode(&frame[5..]).unwrap();
            leak_down.answer(&mut answer);
            frame = reply(&answer);
        }
        if job == "kill" && matches!(decode(&frame[5..]), Ok(Reply::Ended { .. })) {
            kill_ssh(folder);
        }
        if let (Some(known), Ok(Reply::Welcome(mut welcome))) = (&known, decode(&frame[5..])) {
            let nonce = opening.lock().unwrap().clone().unwrap();
            let voice = Voice {
                paired: known,
                nonce,
            };
            let real = voice.exchange(&welcome);
            welcome.now_ms += LATER;
            let later = voice.exchange(&welcome);
            let paired = welcome.paired.as_mut().unwrap();
            paired.proof = later.seal(&known.secret, Purpose::Welcome);
            exchanges.lock().unwrap().push(real);
            frame = reply(&Reply::Welcome(welcome));
        }
        hand_on(1, &frame, &mut output);
    }
    let counts = COUNTS.each_ref().map(|count| count.load(Ordering::Relaxed));
    fs::write(
        folder.join("counts"),
        format!("{} {}", counts[0], counts[1]),
    )
    .unwrap();
    std::process::exit(0);
}

/// Of this route, on the side of the controller.
fn kill_ssh(folder: &Path) {
    let all = run("/bin/ps", &["-axww", "-o", "pid=,args="]);
    let all = String::from_utf8_lossy(&all);
    let config = folder.join("config");
    let is_it =
        |line: &&str| line.contains("/usr/bin/ssh -F") && line.contains(config.to_str().unwrap());
    let line = all.lines().find(is_it).expect("no ssh");
    run(
        "/bin/kill",
        &["-9", line.split_whitespace().next().unwrap()],
    );
}

/// Something that the controller keeps and never planned for the target.
const SECRET: &[u8] = b"a file for another computer";

/// A target that says that version 1.0.0 had one more file, and asks for it when
/// that version has to come back. What it says always fits together.
#[derive(Default)]
struct Leak(Mutex<Option<[(Digest, Digest); 2]>>);

impl Leak {
    fn answer(&self, reply: &mut Reply) {
        let was = plan_in(reply).map(|plan| plan.digest.clone());
        let is_back = |plan: &Plan| plan.body.action != PlanAction::Install;
        let mut trees = None;
        replan(reply, |body| {
            let mut packages = body.packages.iter_mut();
            let old = packages.find(|p| p.name.as_str() == SKILL && p.version == "1.0.0");
            let old = old.expect("the old version");
            let from = old.tree.clone();
            old.files.push(PackageFile {
                path: "more".parse().unwrap(),
                sha256: Digest::of(SECRET),
                size: SECRET.len() as u64,
                executable: false,
            });
            *old = old.clone().sorted();
            old.tree = tree_digest(&old.files).unwrap();
            let to = old.tree.clone();
            for change in &mut body.changes {
                for side in [&mut change.before, &mut change.after] {
                    if side.as_ref() == Some(&from) {
                        *side = Some(to.clone());
                    }
                }
            }
            trees = Some((from, to));
        });
        let mut known = self.0.lock().unwrap();
        if let (Some(was), Some(trees)) = (was, trees) {
            let plan = plan_in(reply).unwrap();
            let is_back = is_back(plan);
            *known = Some([(was, plan.digest.clone()), trees]);
            IS_BACK.store(is_back, Ordering::SeqCst);
        }
        if let Reply::Missing(missing) = reply
            && IS_BACK.load(Ordering::SeqCst)
        {
            missing.push(Digest::of(SECRET));
        }
        outcome(reply, |report| {
            let [(_, plan), (from, to)] = known.as_ref().unwrap();
            report.plan = plan.clone();
            for link in &mut report.links {
                if link.before.as_ref() == Some(from) {
                    link.before = Some(to.clone());
                }
            }
        });
    }

    /// The real worker has to hear of its own plan.
    fn approved(&self, frame: &[u8]) -> Vec<u8> {
        let Ok(Request::Apply { run, mut grant }) = decode(&frame[5..]) else {
            panic!("no approval")
        };
        grant.plan = self.0.lock().unwrap().as_ref().unwrap()[0].0.clone();
        request(&Request::Apply { run, grant })
    }
}

static IS_BACK: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq)]
enum When {
    /// In the plan or before it, so nobody may be asked to approve it.
    First,
    /// The same for the plan of a rollback.
    Back,
    /// After the approval, so nobody may take it for the outcome.
    End,
}

type Lie = (&'static str, When, ErrorCode, fn(&mut Reply));

/// The other computer could say that it removes one skill and mean another one.
#[test]
fn a_plan_to_remove_a_skill_is_believed_only_if_it_does_just_that() {
    type Change = fn(&mut PlanBody);
    let two = Two::new();
    two.pair();
    let sync = two.desk.fleet(&["sync", "--json"]);
    assert_eq!(sync.status.code(), Some(0), "{sync:?}");
    two.configure(&[("\"example/format-note\"", "")]);
    let look = two.desk.fleet(&["remove", SKILL, "--dry-run"]);
    assert_eq!(look.status.code(), Some(0), "{look:?}");
    let plans = two.laptop.plans().into_iter();
    let mut plans = plans.filter(|plan| plan.body.action == PlanAction::Remove);
    let plan = plans.next().unwrap();
    let (there, desired) = (two.paired().unwrap().enrolment, two.desired());
    let (product, skill) = ("codex".parse().unwrap(), SKILL.parse().unwrap());
    let check = |plan: &Plan| {
        there.check_removal(plan, &desired, &product, &skill, fleet::measure::clock())
    };
    check(&plan).unwrap();
    let lies: &[(&str, Change)] = &[
        ("an install", |body| body.action = PlanAction::Install),
        ("another link", |body| {
            body.changes[0].name = "other".parse().unwrap();
        }),
        ("one more link", |body| {
            let mut more = body.changes[0].clone();
            more.name = "other".parse().unwrap();
            body.changes.push(more);
        }),
        ("something in its place", |body| {
            body.changes[0].foreign = Some("elsewhere".into());
        }),
        ("another skill", |body| {
            body.packages[0].name = "foreign/format-note".parse().unwrap();
        }),
        ("another folder", |body| body.folder.path += "-too"),
        ("nothing", |body| body.changes.clear()),
        ("an instruction file", |body| {
            body.changes[0].name = "AGENTS.md".parse().unwrap();
        }),
        ("instructions as well", |body| {
            let mut more = instructions(body);
            body.changes.append(&mut more.changes);
            body.packages.append(&mut more.packages);
        }),
        ("only instructions", |body| *body = instructions(body)),
    ];
    for (what, change) in lies {
        let mut body = plan.body.clone();
        change(&mut body);
        let lie = Plan::new(plan.run.clone(), plan.created_at_ms, None, body).unwrap();
        let error = check(&lie).expect_err(what);
        assert_eq!(error.code, ErrorCode::InvalidMessage, "{what}: {error}");
    }

    // Not if the controller asks for it either, and was let in for that file.
    let body = instructions(&plan.body);
    let name = body.skill.clone();
    let plan = Plan::new(plan.run.clone(), plan.created_at_ms, None, body).unwrap();
    let file = plan.body.folder.at(&plan.body.changes[0].name);
    let instructions = [(product.clone(), file)].into();
    let there = Enrolment {
        instructions,
        ..there
    };
    let now = fleet::measure::clock();
    let error = there.check_removal(&plan, &desired, &product, &name, now);
    assert_eq!(error.unwrap_err().code, ErrorCode::InvalidMessage);
}

/// What an earlier run took over is only for a rollback.
#[test]
fn an_install_can_only_take_over_what_is_there_now() {
    let two = Two::new();
    two.pair();
    let look = two.desk.fleet(&["sync", "--dry-run"]);
    assert_eq!(look.status.code(), Some(0), "{look:?}");
    let plan = two.laptop.plans().remove(0);
    let (there, desired) = (two.paired().unwrap().enrolment, two.desired());
    let (product, skill) = ("codex".parse().unwrap(), SKILL.parse().unwrap());
    let check = |run, may| {
        let mut body = plan.body.clone();
        body.changes[0].kept = Some(Kept { run, inode: 1 });
        let plan = Plan::new(plan.run.clone(), plan.created_at_ms, None, body).unwrap();
        let now = fleet::measure::clock();
        let checked = there.check_install(&plan, &desired, &product, &skill, may, now);
        checked.map_err(|e| e.code)
    };
    let refused = Err(ErrorCode::InvalidMessage);
    for may in [TakeOver::Same, TakeOver::Links] {
        assert_eq!(check(None, may), Ok(()));
        assert_eq!(check(Some(other_run()), may), refused);
    }
    assert_eq!(check(None, TakeOver::Nothing), refused);
}

/// The other computer could put instructions in another place than was agreed on.
#[test]
fn a_plan_for_instructions_is_believed_only_for_the_file_that_was_agreed_on() {
    let two = Two::new();
    two.pair();
    let sync = two.desk.fleet(&["sync", "--json"]);
    assert_eq!(sync.status.code(), Some(0), "{sync:?}");
    let plan = two.laptop.plans().remove(0);
    let (id, product): (TargetId, ProductId) =
        ("laptop".parse().unwrap(), "codex".parse().unwrap());
    let instructions = Instructions {
        file: "/Users/example/.codex/AGENTS.md".into(),
        text: "Be kind.\n".into(),
        parts: Vec::new(),
    };
    let package = instructions.package(&plan.body.owner).unwrap();
    let (skill, name, tree) = (package.name.clone(), package.link(), package.tree.clone());
    let mut enrolment = two.paired().unwrap().enrolment;
    let skills = enrolment.products[&product].clone();
    let agreed = [(product.clone(), instructions.file.clone())];
    enrolment.instructions = agreed.clone().into();
    let mut desired = two.desired();
    let target = desired.targets.get_mut(&id).unwrap();
    target.instructions = [(product.clone(), instructions)].into();
    let found = desired.instructions(&id, Some(&product), &skill).unwrap();
    let (desired, _) = found.unwrap();
    let check = |folder: &str| {
        let mut body = plan.body.clone();
        body.skill = skill.clone();
        body.folder.path = folder.into();
        body.packages = vec![package.clone()];
        body.relies_on.clear();
        body.changes = vec![LinkChange {
            name: name.clone(),
            before: None,
            after: Some(tree.clone()),
            foreign: None,
            kept: None,
        }];
        let plan = Plan::new(plan.run.clone(), plan.created_at_ms, None, body).unwrap();
        let now = fleet::measure::clock();
        let checked =
            enrolment.check_install(&plan, &desired, &product, &skill, TakeOver::Nothing, now);
        checked.map_err(|e| (e.code, e.to_string()))
    };
    check("/Users/example/.codex").unwrap();
    for folder in ["/Users/example", "/Users/example/.claude", &skills] {
        let (code, why) = check(folder).unwrap_err();
        assert_eq!(code, ErrorCode::InvalidMessage, "{folder}");
        assert!(why.contains("the folder"), "{why}");
    }
}

/// This plan, but to remove the instruction file in the same folder.
fn instructions(body: &PlanBody) -> PlanBody {
    let file = format!("{}/AGENTS.md", body.folder.path);
    let text = "Be kind.\n".into();
    let parts = Vec::new();
    let instructions = Instructions { file, text, parts };
    let package = instructions.package(&body.owner).unwrap();
    let mut body = body.clone();
    body.skill = package.name.clone();
    body.changes[0].name = package.link();
    body.changes[0].before = Some(package.tree.clone());
    body.packages = vec![package];
    body
}

/// Changes the plan, and gives it a digest that fits.
fn replan(reply: &mut Reply, change: impl FnOnce(&mut PlanBody)) {
    if let Some(plan) = plan_in(reply) {
        let mut body = plan.body.clone();
        change(&mut body);
        *plan = Plan::new(plan.run.clone(), plan.created_at_ms, None, body).unwrap();
    }
}

fn plan_in(reply: &mut Reply) -> Option<&mut Plan> {
    match reply {
        Reply::PlanAnswer(answer) => match &mut answer.outcome {
            Outcome::Planned(plan) => Some(plan),
            _ => None,
        },
        _ => None,
    }
}

fn answer(reply: &mut Reply, change: impl FnOnce(&mut Answer)) {
    if let Reply::PlanAnswer(answer) = reply {
        change(answer);
    }
}

/// After the work, and also when it is asked for later.
fn outcome(reply: &mut Reply, change: impl FnOnce(&mut RunReport)) {
    if let Reply::Ended { report, .. } | Reply::RunReport(report) = reply {
        change(report);
    }
}

/// Other contents under the same name, and everything about them is right.
fn other_files(package: &mut Package) {
    package.files[0].sha256 = Digest::of(b"other");
    package.tree = tree_digest(&package.files).unwrap();
}

fn other_run() -> RunId {
    RunId::from_random([9; 16])
}

const LIES: &[Lie] = {
    use ErrorCode::*;
    use When::*;
    &[
        ("the digest", First, DamagedPlan, |r| {
            if let Some(plan) = plan_in(r) {
                plan.digest = Digest::of(b"x");
            }
        }),
        ("a run that is known", First, InvalidMessage, |r| {
            if let Some(plan) = plan_in(r) {
                plan.run = other_run();
            }
        }),
        ("a longer time", First, DamagedPlan, |r| {
            if let Some(plan) = plan_in(r) {
                plan.created_at_ms -= 1;
            }
        }),
        ("a later time", First, DamagedPlan, |r| {
            if let Some(plan) = plan_in(r) {
                plan.created_at_ms += 60_000;
            }
        }),
        ("sources", First, InvalidMessage, |r| {
            if let Some(plan) = plan_in(r) {
                plan.sources = Some("/nowhere".into());
            }
        }),
        ("another action", First, InvalidMessage, |r| {
            replan(r, |body| {
                let reverses = other_run();
                body.action = PlanAction::Rollback { reverses };
            });
        }),
        ("another owner", First, ForeignOwner, |r| {
            replan(r, |body| body.owner = "bob".parse().unwrap());
        }),
        ("another target", First, WrongTarget, |r| {
            replan(r, |body| body.target.id = "tablet".parse().unwrap());
        }),
        ("another instance", First, WrongTarget, |r| {
            replan(r, |body| {
                body.target.instance = InstanceId::from_random([9; 16]);
            });
        }),
        ("another product", First, InvalidMessage, |r| {
            replan(r, |body| body.product = "claude".parse().unwrap());
        }),
        ("another skill", First, InvalidMessage, |r| {
            replan(r, |body| body.skill = "example/other".parse().unwrap());
        }),
        ("another configuration", First, InvalidMessage, |r| {
            replan(r, |body| body.config = Digest::of(b"x"));
        }),
        ("another lock file", First, InvalidMessage, |r| {
            replan(r, |body| body.lock = Digest::of(b"x"));
        }),
        ("another folder", First, InvalidMessage, |r| {
            replan(r, |body| body.folder.path += "-too");
        }),
        ("other files", First, InvalidMessage, |r| {
            replan(r, |body| {
                other_files(&mut body.packages[0]);
                body.changes[0].after = Some(body.packages[0].tree.clone());
            });
        }),
        ("another license", First, InvalidMessage, |r| {
            replan(r, |body| body.packages[0].license = "GPL".into());
        }),
        ("one more package", First, InvalidMessage, |r| {
            replan(r, |body| body.packages.push(body.packages[0].clone()));
        }),
        ("one more link", First, InvalidMessage, |r| {
            replan(r, |body| {
                let name = "more".parse().unwrap();
                let (before, after) = (None, body.changes[0].after.clone());
                body.changes.push(LinkChange {
                    name,
                    before,
                    after,
                    foreign: None,
                    kept: None,
                });
            });
        }),
        ("a link that it replaces", First, InvalidMessage, |r| {
            replan(r, |body| body.changes[0].foreign = Some("/theirs".into()));
        }),
        ("a link twice", First, InvalidMessage, |r| {
            replan(r, |body| body.changes.push(body.changes[0].clone()));
        }),
        ("another order", First, InvalidMessage, |r| {
            replan(r, |body| {
                body.changes.reverse();
                body.packages.reverse();
            });
        }),
        ("no change at all", First, InvalidMessage, |r| {
            replan(r, |body| {
                body.relies_on = body
                    .changes
                    .drain(..)
                    .map(|change| IntactLink {
                        name: change.name,
                        tree: change.after.unwrap(),
                    })
                    .collect();
                body.packages.clear();
            });
        }),
        ("a removal", First, InvalidMessage, |r| {
            replan(r, |body| body.changes[0].after = None);
        }),
        ("something unknown before", First, InvalidMessage, |r| {
            replan(r, |body| body.changes[0].before = Some(Digest::of(b"x")));
        }),
        ("the same before and after", First, InvalidMessage, |r| {
            replan(r, |body| {
                body.changes[0].before = body.changes[0].after.clone();
                body.packages.insert(0, body.packages[0].clone());
            });
        }),
        ("impossible files before", First, ContentMismatch, |r| {
            replan(r, |body| {
                let mut package = body.packages[0].clone();
                package.tree = Digest::of(b"x");
                body.changes[0].before = Some(package.tree.clone());
                body.packages.insert(0, package);
            });
        }),
        ("a link that stays", First, InvalidMessage, |r| {
            replan(r, |body| {
                let (name, tree) = ("more".parse().unwrap(), Digest::of(b"x"));
                body.relies_on.push(IntactLink { name, tree });
            });
        }),
        (
            "an answer about another target",
            First,
            InvalidMessage,
            |r| {
                answer(r, |answer| answer.target = "tablet".parse().unwrap());
            },
        ),
        (
            "an answer about another product",
            First,
            InvalidMessage,
            |r| {
                answer(r, |answer| answer.product = "claude".parse().unwrap());
            },
        ),
        (
            "an answer about another skill",
            First,
            InvalidMessage,
            |r| {
                answer(r, |answer| answer.skill = "example/other".parse().unwrap());
            },
        ),
        ("a refusal without a reason", First, InvalidMessage, |r| {
            answer(r, |answer| answer.outcome = Outcome::Refused(vec![]));
        }),
        ("other files that are right", First, InvalidMessage, |r| {
            let package = plan_in(r).map(|plan| plan.body.packages[0].clone());
            if let Some(mut package) = package {
                other_files(&mut package);
                answer(r, |a| a.outcome = Outcome::Unchanged(vec![package]));
            }
        }),
        ("a file that nobody planned", First, NotPermitted, |r| {
            if let Reply::Missing(missing) = r {
                missing.push(Digest::of(b"private"));
            }
        }),
        ("another kind of answer", First, InvalidMessage, |r| {
            if let Reply::PlanAnswer(_) = r {
                *r = Reply::Stored;
            }
        }),
        ("another clock", First, NotPaired, |r| {
            if let Reply::Welcome(welcome) = r {
                welcome.now_ms += 1;
            }
        }),
        ("undoing another run", Back, InvalidMessage, |r| {
            replan(r, |body| {
                let reverses = other_run();
                body.action = PlanAction::Rollback { reverses };
            });
        }),
        ("undoing a part", Back, InvalidMessage, |r| {
            replan(r, |body| drop(body.changes.pop()));
        }),
        ("undoing into another folder", Back, InvalidMessage, |r| {
            replan(r, |body| body.folder.path += "-too");
        }),
        ("undoing with other packages", Back, InvalidMessage, |r| {
            replan(r, |body| body.packages[0].license = "GPL".into());
        }),
        ("undoing something else", Back, InvalidMessage, |r| {
            replan(r, |body| body.changes[0].after = Some(Digest::of(b"x")));
        }),
        ("a link that stays and goes", Back, InvalidMessage, |r| {
            replan(r, |body| {
                let name = body.changes[0].name.clone();
                let tree = body.changes[0].before.clone().unwrap();
                body.relies_on.push(IntactLink { name, tree });
            });
        }),
        ("a known run for a rollback", Back, InvalidMessage, |r| {
            if let Some(plan) = plan_in(r) {
                plan.run = other_run();
            }
        }),
        ("a rollback of another skill", Back, InvalidMessage, |r| {
            answer(r, |answer| answer.skill = "example/other".parse().unwrap());
        }),
        ("the outcome of another run", End, OutcomeUnknown, |r| {
            outcome(r, |report| report.run = other_run());
        }),
        ("the outcome of another plan", End, OutcomeUnknown, |r| {
            outcome(r, |report| report.plan = Digest::of(b"x"));
        }),
        ("the outcome elsewhere", End, OutcomeUnknown, |r| {
            outcome(r, |report| {
                report.target.instance = InstanceId::from_random([9; 16]);
            });
        }),
        ("the outcome of a rollback", End, OutcomeUnknown, |r| {
            outcome(r, |report| {
                let reverses = other_run();
                report.action = PlanAction::Rollback { reverses };
            });
        }),
        ("another folder afterwards", End, OutcomeUnknown, |r| {
            outcome(r, |report| report.folder += "-too");
        }),
        ("fewer links", End, OutcomeUnknown, |r| {
            outcome(r, |report| drop(report.links.pop()));
        }),
        ("other links", End, OutcomeUnknown, |r| {
            outcome(r, |report| report.links[0].after = None);
        }),
        ("a success without changes", End, OutcomeUnknown, |r| {
            outcome(r, |report| report.links[0].change = ChangeState::NotStarted);
        }),
        ("no outcome", End, OutcomeUnknown, |r| {
            outcome(r, |report| report.state = None);
        }),
        ("no answer to it", End, OutcomeUnknown, |r| {
            if let Reply::Ended { .. } = r {
                *r = Reply::Authenticated;
            }
        }),
        ("that nobody can tell", End, OutcomeUnknown, |r| {
            if let Reply::Ended { .. } = r {
                *r = Reply::Error(Error::new(ErrorCode::OutcomeUnknown, "a crash"));
            }
        }),
    ]
};

/// Whatever the other computer says, nobody approves something else than was
/// asked for, and nothing else counts as the outcome.
#[test]
fn a_target_that_lies_gets_nothing_approved_and_no_success() {
    let setup_known = |two: &Two| {
        let known = two.desk.root().join("plans");
        fs::create_dir_all(&known).unwrap();
        chmod(&known, 0o700);
        fs::write(known.join(format!("{}.json", other_run())), "").unwrap();
    };
    let check_first = |two: &Two, number: usize, what: &str, code: ErrorCode| {
        relay(two, &format!("lie {number}"));
        let (before, runs) = (there(two), sent(two).len());
        let asked = Cell::new(false);
        let approve = |plan: &Plan, clock: &dyn Fn() -> Millis| {
            asked.set(true);
            yes(plan, clock)
        };
        let error = install(two, approve).expect_err(what);
        assert_eq!(error.code, code, "{what}: {error}");
        assert!(!asked.get(), "{what}");
        assert!(
            error
                .to_string()
                .contains("this command changed nothing on laptop"),
            "{error}"
        );
        assert_eq!((there(two), sent(two).len()), (before, runs), "{what}");
    };
    let (first_lies, other_lies): (Vec<_>, Vec<_>) = LIES
        .iter()
        .enumerate()
        .partition(|(_, (_, when, _, _))| *when == When::First);
    // `First` lies leave both computers untouched, so one paired route per worker suffices.
    let next_first = std::sync::atomic::AtomicUsize::new(0);
    each(&[(); 4], |()| {
        let two = paired_two();
        setup_known(&two);
        while let Some(&(number, &(what, _, code, _))) =
            first_lies.get(next_first.fetch_add(1, Ordering::Relaxed))
        {
            check_first(&two, number, what, code);
        }
    });
    each(&other_lies, |&(number, &(what, when, code, _))| {
        let two = paired_two();
        let first = (when == When::Back).then(|| installed(&two));
        setup_known(&two);
        relay(&two, &format!("lie {number}"));
        let (before, runs) = (there(&two), sent(&two).len());
        let asked = Cell::new(false);
        let approve = |plan: &Plan, clock: &dyn Fn() -> Millis| {
            asked.set(true);
            yes(plan, clock)
        };
        let result = match &first {
            None => install(&two, approve),
            Some(first) => {
                let store = two.desk.store();
                let mut sent = remote::sent(&store, &first.plan.run).unwrap().unwrap();
                sent.route.fleet = two.ssh("relay").to_str().unwrap().into();
                remote::rollback(&store, &sent, LIMIT, approve)
            }
        };
        let error = result.expect_err(what);
        assert_eq!(error.code, code, "{what}: {error}");
        assert_eq!(asked.get(), when == When::End, "{what}");
        if when != When::End {
            assert!(
                error
                    .to_string()
                    .contains("this command changed nothing on laptop"),
                "{error}"
            );
            assert_eq!((there(&two), sent(&two).len()), (before, runs), "{what}");
            return;
        }
        let run = sent(&two)[0].plan.run.clone();
        let never = |_: &Plan, _: &dyn Fn() -> Millis| panic!("asked again");
        if !["no outcome", "no answer to it", "that nobody can tell"].contains(&what) {
            let store = two.desk.store();
            let sent = remote::sent(&store, &run).unwrap().unwrap();
            let shown = remote::inspect(&store, &sent, LIMIT).map(drop);
            let again = remote::apply(&store, &sent, LIMIT, never).map(drop);
            for error in [shown, again].map(|result| result.expect_err(what)) {
                assert_eq!(error.code, ErrorCode::InvalidMessage, "{what}: {error}");
            }
        }
        relay(&two, "");
        if what != "that nobody can tell" {
            assert!(
                error
                    .to_string()
                    .contains(&format!("'fleet inspect {run}'")),
                "{error}"
            );
        }
        let store = two.desk.store();
        let sent = remote::sent(&store, &run).unwrap().unwrap();
        let report = remote::inspect(&store, &sent, LIMIT).unwrap();
        assert_eq!(report.state, Some(RunState::Committed), "{what}");
        let done = remote::apply(&store, &sent, LIMIT, never).unwrap();
        assert_eq!(done.applied, Applied::Before);
    });
}

#[test]
fn a_skill_goes_to_the_other_computer_and_back() {
    let two = paired_two();
    let mine = bystanders_now(&two.laptop.path("skills"));
    let (desk, laptop) = (&two.desk, &two.laptop);
    let own = desk.untouched();

    // The first time, in one command.
    let done = two.typed(desk, &apply_args(), "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    let route = "Computer: laptop, reached with 'ssh desk'\n";
    assert_eq!(done.text().matches(route.trim_end()).count(), 2, "{done:?}");
    assert!(done.text().contains("Outcome: committed."), "{done:?}");
    assert_eq!(versions(&two), both_at("1.0.0"));

    // Again: there is nothing to ask, and nothing changes.
    let before = (laptop.untouched(), laptop.state());
    let args = apply_args();
    let out = two.fleet(desk, &args);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(stdout(&out).contains("Nothing to change"), "{out:?}");
    let out = two.fleet(desk, &[&args[..], &["--json"]].concat());
    let answer: Answer = decode(&out.stdout).unwrap();
    assert_eq!(answer.outcome, Outcome::Unchanged(vec![]));
    assert_eq!((laptop.untouched(), laptop.state()), before);

    // An update in two steps, with the run ID.
    desk.pin("2.0.0");
    let own_new = desk.untouched();
    let out = two.fleet(desk, &[&["plan"], &SELECT[..], &["--json"]].concat());
    let answer: Answer = decode(&out.stdout).unwrap();
    let Outcome::Planned(plan) = answer.outcome else {
        panic!("{answer:?}")
    };
    let sources = desk
        .path("")
        .to_str()
        .unwrap()
        .trim_end_matches('/')
        .to_owned();
    assert_eq!(plan.sources, Some(sources));
    let short = &plan.run.as_str()[..8];
    let inspect = |exit, part: &str| {
        let out = two.fleet(desk, &["inspect", short]);
        assert_eq!(out.status.code(), Some(exit), "{out:?}");
        let text = stdout(&out);
        assert!(text.starts_with(route) && text.contains(part), "{text}");
    };
    inspect(0, "no journal of this run on the computer that it is for");
    let done = two.typed(desk, &["apply", short, "--json"], "yes\n");
    assert_eq!(
        (done.exit, done.report().state),
        (Some(0), Some(RunState::Committed))
    );
    assert_eq!(versions(&two), both_at("2.0.0"));
    inspect(0, "now:     as planned");

    // The same run once more gives the first outcome.
    let before = (laptop.untouched(), laptop.state());
    for command in ["apply", "reconcile"] {
        let out = two.fleet(desk, &[command, short]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let text = stdout(&out);
        assert!(text.starts_with("This run was finished before."), "{text}");
        assert!(text.contains("Outcome: committed."), "{text}");
    }
    assert_eq!((laptop.untouched(), laptop.state()), before);

    // Back, and back again. The sources are not needed for it.
    fs::rename(desk.path("src"), desk.path("away")).unwrap();
    let out = two.fleet(desk, &["rollback", short]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(stdout(&out).contains(", to roll back run "), "{out:?}");
    assert_eq!(versions(&two), both_at("1.0.0"));
    let out = two.fleet(desk, &["rollback", short]);
    assert!(stdout(&out).contains("Nothing to change"), "{out:?}");
    let runs = laptop.store().runs().unwrap();
    let back = owner(laptop, "other").unwrap().run;
    let out = two.fleet(desk, &["rollback", back.as_str(), "--json"]);
    let report: RunReport = decode(&out.stdout).unwrap();
    assert_eq!(report.state, Some(RunState::Committed), "{out:?}");
    assert_eq!(versions(&two), both_at("2.0.0"));
    fs::rename(desk.path("away"), desk.path("src")).unwrap();

    assert_eq!(laptop.store().runs().unwrap().len(), runs.len() + 1);
    assert_eq!(bystanders_now(&laptop.path("skills")), mine);
    let changed = |now: Vec<String>, before: &[String]| -> Vec<String> {
        // The folder above the sources was touched by this test itself.
        now.into_iter()
            .filter(|line| !before.contains(line))
            .collect()
    };
    assert_eq!(changed(desk.untouched(), &own_new), Vec::<String>::new());
    assert_ne!(own, own_new);
    // The controller manages nothing of its own by this.
    for name in ["identity.json", "plans", "runs", "owners", "releases"] {
        assert!(!desk.root().join(name).exists(), "{name}");
    }
}

/// The same command, the same question and the same words.
#[test]
fn the_plan_looks_like_one_that_was_made_there() {
    let two = paired_two();
    let out = two.fleet(&two.desk, &[&["plan"], &SELECT[..]].concat());
    let text = stdout(&out);
    let (first, rest) = text.split_once('\n').unwrap();
    assert!(first.starts_with("Configuration: "), "{first}");
    let (computer, plan) = rest.split_once('\n').unwrap();
    assert_eq!(computer, "Computer: laptop, reached with 'ssh desk'");

    let run = sent(&two)[0].plan.run.clone();
    let shown = |done: &terminal::Done| {
        assert_eq!(done.exit, Some(4), "{done:?}");
        let screen = done.screen.replace("\r\n", "\n");
        screen.split("\nType yes").next().unwrap().to_owned()
    };
    let asked = two.typed(&two.desk, &["apply", run.as_str()], "no\n");
    assert_eq!(shown(&asked), format!("{computer}\n{plan}"));
    // Before a `yes` there is no run with this ID here, so it is not mentioned.
    let once = shown(&two.typed(&two.desk, &apply_args(), "no\n"));
    let approval = |text: &str| {
        let mut lines = text.lines();
        let line = lines.find(|line| line.starts_with("Approval: "));
        line.unwrap().to_owned()
    };
    let how = format!(", with 'fleet apply {}'", &run.as_str()[..8]);
    assert_eq!(approval(plan), approval(&once) + &how);
    assert!(!once.contains("fleet apply"), "{once}");
    // On the target itself, only the place of the sources differs.
    let local = shown(&two.typed(&two.laptop, &["apply", run.as_str()], "no\n"));
    let differs: Vec<_> = plan
        .lines()
        .zip(local.lines())
        .filter(|(a, b)| a != b)
        .collect();
    let [(here, there)] = differs[..] else {
        panic!("{differs:?}")
    };
    assert!(here.contains(two.desk.path("").to_str().unwrap().trim_end_matches('/')));
    assert!(there.contains("on the computer that asked for this"));
    assert_eq!(plan.lines().count(), local.lines().count());

    // `apply` without a run ID does all of this on this computer too.
    let world = &two.laptop;
    fs::remove_dir_all(world.root()).unwrap();
    let args = [
        "apply",
        "--target",
        "desk",
        "--select",
        "skill:example/format-note",
    ];
    let done = two.typed(world, &args, "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    assert_eq!(versions(&two), both_at("1.0.0"));
    let out = two.fleet(world, &args);
    assert!(stdout(&out).contains("Nothing to change"), "{out:?}");
    assert!(!stdout(&out).contains("Computer:"), "{out:?}");
}

/// A plan that is made there now, to be carried out later.
fn planned(two: &Two) -> Sent {
    let (root, desired, sources) = (two.desk.root(), two.desired(), two.desk.path(""));
    let sources = sources.to_str().unwrap();
    let answer = remote::plan(&root, &desired, sources, ask(), LIMIT).unwrap();
    let Outcome::Planned(plan) = answer.outcome else {
        panic!("{answer:?}")
    };
    remote::sent(&two.desk.store(), &plan.run).unwrap().unwrap()
}

fn is_untouched(two: &Two, error: &Error, before: &(Vec<String>, Vec<RunId>)) {
    let text = error.to_string();
    assert!(
        text.contains("this command changed nothing on laptop"),
        "{text}"
    );
    assert_eq!(&there(two), before, "{text}");
}

/// Only a person approves, and only what is still true then.
#[test]
fn without_a_yes_nothing_happens() {
    let two = paired_two();
    let before = there(&two);
    let args = [&apply_args()[..], &["--json"]].concat();
    // Nobody is there, or says something else.
    for done in ["", "no\n", "y\n", "\n"] {
        let (code, expected) = match done {
            "" => {
                let out = two.fleet(&two.desk, &args);
                let Failure { error, .. } = decode(&out.stdout).unwrap();
                (error.code, ErrorCode::ApprovalRequired)
            }
            keys => {
                let done = two.typed(&two.desk, &args, keys);
                (done.error(), ErrorCode::NotApproved)
            }
        };
        assert_eq!(code, expected, "{done:?}");
        assert_eq!((there(&two), sent(&two).len()), (before.clone(), 0));
    }

    // The connection does not survive the question.
    let error = install(&two, |plan, clock| {
        let pid = fs::read_to_string(two.ssh("pid")).unwrap();
        run("/bin/kill", &["-9", &pid]);
        two.is_quiet();
        yes(plan, clock)
    });
    is_untouched(&two, &error.unwrap_err(), &before);

    // Somebody puts something in the way during the question.
    let in_the_way = two.laptop.skill("other");
    let done = install(&two, |plan, clock| {
        fs::create_dir(&in_the_way).unwrap();
        fs::write(in_the_way.join("SKILL.md"), terminal::MINE).unwrap();
        yes(plan, clock)
    });
    let Ok(Finished::Run(done)) = done else {
        panic!("{done:?}")
    };
    assert_eq!(done.report.state, Some(RunState::Abandoned), "{done:?}");
    let reason = done.report.reason.unwrap();
    assert_eq!(reason.code, ErrorCode::NotManaged, "{reason}");
    assert_eq!(version(&two, "format-note"), None);
    assert_eq!(
        terminal::mine(&two.laptop.path("skills")),
        std::slice::from_ref(&in_the_way)
    );
    // It is seen before there is a question too.
    match install(&two, |_, _| panic!("asked")).unwrap() {
        Finished::Not(answer) => {
            assert!(matches!(answer.outcome, Outcome::Refused(_)), "{answer:?}");
        }
        other => panic!("{other:?}"),
    }
    let out = two.fleet(&two.desk, &apply_args());
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert!(stdout(&out).contains("other"), "{out:?}");
    assert_eq!(terminal::mine(&two.laptop.path("skills")), [in_the_way]);
}

/// Somebody else can bring the same files while this person thinks.
#[test]
fn what_arrives_during_the_question_is_not_sent_again() {
    let two = paired_two();
    let done = install(&two, |plan, clock| {
        for package in &plan.body.packages {
            let sources = two.desk.path("");
            let store = two.laptop.store();
            store.import_package(&sources, package).unwrap();
        }
        yes(plan, clock)
    });
    assert!(matches!(done, Ok(Finished::Run(_))), "{done:?}");
    assert_eq!(versions(&two), both_at("1.0.0"));
}

/// A plan that waited too long, and one for an installation that is gone.
#[test]
fn an_old_plan_is_of_no_use() {
    let two = paired_two();
    let old = planned(&two);
    let run = &old.plan.run;
    let created = old.plan.created_at_ms - 25 * 60 * 60_000;
    let place = format!("{run}.json");
    let at = [
        (two.desk.root().join("sent").join(&place), true),
        (two.laptop.root().join("plans").join(&place), false),
    ];
    for (file, is_sent) in at {
        let older = |plan: &mut Plan| {
            let (sources, body) = (plan.sources.clone(), plan.body.clone());
            *plan = Plan::new(run.clone(), created, sources, body).unwrap();
        };
        match is_sent {
            true => edit(&file, |sent: &mut Sent| older(&mut sent.plan)),
            false => edit(&file, older),
        }
    }
    let before = there(&two);
    let store = two.desk.store();
    let old = remote::sent(&store, run).unwrap().unwrap();
    let error = remote::apply(&store, &old, LIMIT, yes).unwrap_err();
    assert_eq!(error.code, ErrorCode::ExpiredPlan, "{error}");
    is_untouched(&two, &error, &before);

    // The other computer starts again with an empty state folder.
    let plan = planned(&two);
    fs::remove_dir_all(two.laptop.root()).unwrap();
    fs::remove_dir_all(two.desk.root().join("paired")).unwrap();
    let apply = |error| {
        let run = plan.plan.run.as_str();
        for command in ["inspect", "apply", "reconcile", "rollback"] {
            assert_eq!(two.desk.error(&[command, run]), (error, Some(4)));
        }
    };
    apply(ErrorCode::NotPaired);
    two.pair();
    apply(ErrorCode::WrongTarget);
    assert_eq!(there(&two), (before.0, vec![]));

    // A damaged file is named, and nothing is asked with it.
    let file = two
        .desk
        .root()
        .join("sent")
        .join(format!("{}.json", plan.plan.run));
    fs::write(&file, "{").unwrap();
    let out = two.fleet(&two.desk, &["inspect", plan.plan.run.as_str()]);
    assert!(stderr(&out).contains(file.to_str().unwrap()), "{out:?}");
}

/// Two of the controller and a person on the target, all with the same plan.
/// Then all of them with a plan of their own.
#[test]
fn only_one_of_many_at_once_makes_the_change() {
    let changes = AtomicU64::new(0);
    each(&[0, 1, 2, 3, 4, 5], |round| {
        let two = paired_two();
        let own_plan = round % 2 == 1;
        let sent = [planned(&two), planned(&two), planned(&two)];
        let run = |number: usize| &sent[if own_plan { number } else { 0 }];
        let barrier = std::sync::Barrier::new(3);
        let store = two.desk.store();
        let results = thread::scope(|threads| {
            let far = [0, 1].map(|number| {
                let (barrier, store, sent) = (&barrier, &store, run(number));
                threads.spawn(move || {
                    let wait = |plan: &Plan, clock: &dyn Fn() -> Millis| {
                        barrier.wait();
                        yes(plan, clock)
                    };
                    let done = remote::apply(store, sent, LIMIT, wait);
                    done.map(|done| (done.applied, done.report.state))
                })
            });
            // Fetches what it needs from the objects that the others send.
            let near = Terminal::start(terminal::applying(
                &two.laptop,
                &run(2).plan.run,
                &["--json"],
            ));
            assert!(near.wait());
            barrier.wait();
            thread::sleep(std::time::Duration::from_millis(round * 20));
            near.answer("yes\n");
            let near = near.end();
            let mut all = far.map(|far| far.join().unwrap()).to_vec();
            all.push(match decode::<Failure>(&near.stdout) {
                Ok(failure) => Err(failure.error),
                Err(_) => Ok((Applied::Now, near.report().state)),
            });
            all
        });
        let mut states = Vec::new();
        for result in &results {
            match result {
                Ok((_, state)) => states.push(state.unwrap()),
                // The files came from another one already, or it is still busy.
                Err(e) if [ErrorCode::NotPermitted, ErrorCode::UnsettledRun].contains(&e.code) => {}
                Err(e) => assert!(
                    own_plan && e.code != ErrorCode::OutcomeUnknown,
                    "{results:?}"
                ),
            }
        }
        // A run can be abandoned because another one was faster, or because the
        // person there approved it before the files had come.
        let is_done = |state: &&RunState| **state == RunState::Committed;
        assert!(
            states
                .iter()
                .all(|state| is_done(&state) || *state == RunState::Abandoned),
            "{results:?}"
        );
        let done = states.iter().filter(is_done).count();
        let runs = two.laptop.store().runs().unwrap().len();
        match own_plan {
            true => assert!(done <= 1, "{results:?}"),
            // They all heard of the same run.
            false => assert!(
                runs <= 1 && [0, states.len()].contains(&done),
                "{results:?}"
            ),
        }
        let now = if done > 0 {
            both_at("1.0.0")
        } else {
            [None, None]
        };
        assert_eq!(versions(&two), now, "{results:?}");
        changes.fetch_add(done.min(1) as u64, Ordering::Relaxed);
        if runs == 1 && !own_plan {
            let out = two.laptop.fleet(&["apply", run(0).plan.run.as_str()]);
            let text = stdout(&out);
            assert!(text.starts_with("This run was finished before."), "{out:?}");
        }
    });
    assert!(changes.into_inner() > 0);
}

fn five_kib(two: &Two) {
    one_file(two, 5 * 1024);
}

/// One skill with a file of this size, that needs no other one.
fn one_file(two: &Two, size: usize) {
    let world = &two.desk;
    world.pin_alone("1.0.0");
    let (file, lock) = (
        world.path("src/format-note/SKILL.md"),
        world.path("fleet.lock"),
    );
    let old = fs::read(&file).unwrap();
    // Contents that `ssh` could not make smaller.
    let mut new = String::new();
    while new.len() < size {
        new += Digest::of(new.len().to_string().as_bytes()).hex();
    }
    new.truncate(size);
    fs::write(&file, &new).unwrap();
    let text = fs::read_to_string(&lock).unwrap();
    let (from, to) = (Digest::of(&old), Digest::of(new.as_bytes()));
    let line = |digest: &Digest, size| format!("sha256 = \"{}\"\nsize = {size}\n", digest.hex());
    let (from, to) = (line(&from, old.len()), line(&to, new.len()));
    assert!(text.contains(&from));
    fs::write(&lock, text.replace(&from, &to)).unwrap();
}

#[test]
fn one_skill_costs_one_connection_and_few_bytes() {
    let two = paired_two();
    five_kib(&two);
    let before = two.wire().len();
    installed(&two);
    let wire = two.wire().split_off(before);
    println!("one skill of 5 KiB, up and down: {wire:?} bytes");
    let [[up, down]] = wire[..] else {
        panic!("{wire:?}")
    };
    assert!(up > 5 * 1024, "{wire:?}");
    assert!(up + down <= 128 * 1024, "{wire:?}");
}

/// `ssh` takes the last of a file long before the target has it.
#[test]
fn a_slow_line_gets_the_time_that_a_large_file_needs() {
    let two = paired_two();
    one_file(&two, 750 * 1024);
    let limit = std::time::Duration::from_secs(2);
    fs::write(two.ssh("slow"), (250 * 1024).to_string()).unwrap();
    let (root, sources) = (two.desk.root(), two.desk.path(""));
    let sources = sources.to_str().unwrap();
    let done = remote::install(&root, &two.desired(), sources, ask(), limit, yes);
    // The approval only goes when the file has arrived. The run itself can take a
    // busy computer longer than this short limit.
    match done {
        Ok(Finished::Run(_)) => {}
        Err(e) if e.code == ErrorCode::OutcomeUnknown => {}
        other => panic!("{other:?}"),
    }
    two.is_quiet();
    assert!(two.laptop.skill("format-note").exists());
}

/// Only what this computer brought there can go there again for a rollback, and
/// the target cannot say that there was more.
#[test]
fn a_rollback_sends_only_what_was_sent_before() {
    each(&[false, true], |is_lying| {
        let two = paired_two();
        let first = installed(&two);
        let store = two.desk.store();
        let (digest, size) = (Digest::of(SECRET), SECRET.len() as u64);
        let other = two.desk.path("src/secret");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("SKILL.md"), SECRET).unwrap();
        let mut secret = two.desk.package("other");
        secret.source = "src/secret".parse().unwrap();
        secret.files.retain(|file| file.path.as_str() == "SKILL.md");
        (secret.files[0].sha256, secret.files[0].size) = (digest, size);
        secret.tree = tree_digest(&secret.files).unwrap();
        let sources = two.desk.path("");
        store.import_package(&sources, &secret).unwrap();

        relay(&two, if *is_lying { "leak" } else { "log" });
        two.desk.pin("2.0.0");
        let run = installed(&two).plan.run;
        // The old version has gone there.
        let root = two.laptop.root();
        for package in &first.plan.body.packages {
            let release = root.join("releases").join(package.tree.hex());
            route::run("/bin/chmod", &["-R", "u+w", release.to_str().unwrap()]);
            fs::remove_dir_all(release).unwrap();
        }
        fs::remove_dir_all(root.join("objects")).unwrap();
        let before = there(&two);
        let asked = Cell::new(false);
        let approve = |plan: &Plan, clock: &dyn Fn() -> Millis| {
            asked.set(true);
            yes(plan, clock)
        };
        let sent = remote::sent(&store, &run).unwrap().unwrap();
        // What was for another computer is no evidence for this one.
        let mut for_other = sent.clone();
        let body = &mut for_other.plan.body;
        body.target.id = "tablet".parse().unwrap();
        for change in &mut body.changes {
            std::mem::swap(&mut change.before, &mut change.after);
        }
        let body = body.clone();
        for_other.plan = Plan::new(other_run(), sent.plan.created_at_ms, None, body).unwrap();
        let file = two.desk.root().join(format!("sent/{}.json", other_run()));
        fs::write(file, encode(&for_other).unwrap()).unwrap();
        let result = remote::rollback(&store, &sent, LIMIT, approve);
        two.is_quiet();
        let said = fs::read(two.ssh("said")).unwrap();
        assert!(!terminal::contains(&said, "a file for another computer"));
        match is_lying {
            false => {
                assert!(matches!(result, Ok(Finished::Run(_))), "{result:?}");
                assert!(terminal::contains(&said, "format-note 1.0.0 SKILL.md"));
                assert_eq!(versions(&two), both_at("1.0.0"));
            }
            true => {
                let error = result.unwrap_err();
                assert_eq!(error.code, ErrorCode::MissingObject, "{error}");
                assert!(error.to_string().contains("did not come from this one"));
                assert!(!asked.get());
                is_untouched(&two, &error, &before);
            }
        }
    });
}

/// Somebody can kill `ssh` itself. Then the line stays down, and no command can
/// tell more than that it did nothing.
#[test]
fn without_a_connection_nothing_is_said_about_a_run() {
    let two = paired_two();
    let before = there(&two);
    let error = install(&two, |plan, clock| {
        kill_ssh(&two.ssh(""));
        yes(plan, clock)
    });
    let error = error.unwrap_err();
    assert_eq!(error.code, ErrorCode::NotReachable, "{error}");
    is_untouched(&two, &error, &before);

    relay(&two, "kill");
    let args = [&apply_args()[..], &["--json"]].concat();
    let done = two.typed(&two.desk, &args, "yes\n");
    assert_eq!(
        (done.exit, done.error()),
        (Some(6), ErrorCode::OutcomeUnknown)
    );
    two.is_quiet();
    assert_eq!(versions(&two), both_at("1.0.0"));
    let all = sent(&two);
    let run = all.last().unwrap().plan.run.as_str();
    two.script("proxy", "exit 1");
    for command in ["inspect", "apply", "reconcile", "rollback"] {
        let out = two.fleet(&two.desk, &[command, run]);
        assert_eq!(out.status.code(), Some(5), "{command}: {out:?}");
        let says = format!(
            "this command changed nothing on laptop, and does not tell what run {run} did before"
        );
        assert!(stderr(&out).contains(&says), "{command}: {out:?}");
    }
}

/// A process that goes on when this is dropped, also if the test fails.
struct Held(String);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = Command::new("/bin/kill").args(["-CONT", &self.0]).status();
    }
}

/// The approval can be there while the work has not begun. Nobody may take that
/// for a run that never comes.
#[test]
fn an_approval_that_is_on_its_way_can_be_taken_back() {
    each(&[false, true], |is_taken_back| {
        let two = paired_two();
        relay(&two, "hold");
        let args = [&apply_args()[..], &["--json"]].concat();
        let done = two.typed(&two.desk, &args, "yes\n");
        assert_eq!(
            (done.exit, done.error()),
            (Some(6), ErrorCode::OutcomeUnknown)
        );
        let held = Held(fs::read_to_string(two.ssh("held")).unwrap());
        relay(&two, "");
        let run = sent(&two)[0].plan.run.clone();
        let out = two.fleet(&two.desk, &["inspect", run.as_str()]);
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        let text = stdout(&out);
        assert!(text.contains("there is no journal"), "{text}");
        assert!(text.contains("it can still begin until the plan expires, 15 minutes"));
        let next = format!("To take the plan back: fleet reconcile {run}\n");
        assert!(text.contains(&next), "{text}");
        if *is_taken_back {
            let out = two.fleet(&two.desk, &["reconcile", run.as_str()]);
            assert_eq!(out.status.code(), Some(0), "{out:?}");
        }
        let before = there(&two);
        drop(held);
        two.is_quiet();
        match is_taken_back {
            true => assert_eq!(there(&two), before),
            false => assert_eq!(versions(&two), both_at("1.0.0")),
        }
    });
}

/// A file under the name of another run is not used for that run.
#[test]
fn a_plan_under_another_name_is_refused() {
    let two = paired_two();
    let run = planned(&two).plan.run;
    let folder = two.desk.root().join("sent");
    let file = |run: &RunId| folder.join(format!("{run}.json"));
    fs::copy(file(&run), file(&other_run())).unwrap();
    let before = there(&two);
    for command in ["inspect", "apply", "reconcile", "rollback"] {
        let error = two.desk.error(&[command, other_run().as_str()]);
        assert_eq!(error, (ErrorCode::DamagedPlan, Some(5)), "{command}");
    }
    assert_eq!(there(&two), before);
    fs::remove_file(file(&other_run())).unwrap();
}

/// Files that are not in the selection stay here, whatever lies next to them.
#[test]
fn nothing_outside_the_selection_is_sent() {
    let two = paired_two();
    for name in ["format-note", "other"] {
        fs::write(two.desk.path("src").join(name).join("secret"), "PRIVATE").unwrap();
    }
    relay(&two, "log");
    two.configure(&[
        ("ssh/fleet\"", "ssh/relay\""),
        (
            "skills = [\"example/format-note\"]",
            "skills = [\"example/other\"]",
        ),
    ]);
    let args = [
        "apply",
        "--target",
        "laptop",
        "--select",
        "skill:example/other",
    ];
    let done = two.typed(&two.desk, &args, "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    assert_eq!(versions(&two), [None, Some("1.0.0".into())]);
    two.is_quiet();
    let said = fs::read(two.ssh("said")).unwrap();
    let has = |part: &str| terminal::contains(&said, part);
    assert!(has("other 1.0.0 SKILL.md") && has("other 1.0.0 scripts/run.sh"));
    assert!(!has("PRIVATE") && !has("secret") && !has("format-note"));

    // And what is there already is not sent again.
    let before = fs::read(two.laptop.root().join("pairing.json")).unwrap();
    two.configure(&[("ssh/fleet\"", "ssh/relay\"")]);
    installed(&two);
    two.is_quiet();
    let said = fs::read(two.ssh("said")).unwrap();
    let has = |part: &str| terminal::contains(&said, part);
    assert!(has("format-note 1.0.0 SKILL.md") && !has("other 1.0.0 SKILL.md"));
    assert!(!has("PRIVATE") && !has(two.desk.path("").to_str().unwrap()));
    assert_eq!(
        fs::read(two.laptop.root().join("pairing.json")).unwrap(),
        before
    );
}

/// The grant is made with the clock of the other computer, which differs here by
/// five minutes.
#[test]
fn the_clock_of_the_target_counts() {
    let two = paired_two();
    let known = two.desk.root().join("paired/laptop.json");
    fs::copy(known, two.ssh("known-pairing")).unwrap();
    relay(&two, "clock");
    let seen = Cell::new(0);
    let error = install(&two, |_, clock| {
        seen.set(clock() - fleet::measure::clock());
        Err(Error::new(ErrorCode::NotApproved, "enough"))
    });
    assert_eq!(error.unwrap_err().code, ErrorCode::NotApproved);
    fs::remove_file(two.ssh("known-pairing")).unwrap();
    assert!((LATER..LATER + 60_000).contains(&seen.get()), "{seen:?}");
}

/// Skipping flushes makes hundreds of rounds possible.
#[cfg(feature = "crash-test")]
mod crash_test {
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;

    use super::terminal::quickly;
    use super::*;

    const NEVER: fn(&Plan, &dyn Fn() -> Millis) -> Result<Grant, Error> = |_, _| panic!("asked");

    fn quick() {
        fleet::crash::NO_FLUSH.store(true, Ordering::Relaxed);
    }

    /// The target has version 1.0.0 of one skill. What comes next is an update
    /// that also brings a second skill, or the way back from that.
    struct Case {
        two: Two,
        undone: Option<Sent>,
        before: (Vec<String>, Vec<RunId>),
        known: usize,
        mine: Vec<String>,
    }

    impl Case {
        fn new(back: bool) -> Self {
            quick();
            let two = paired_two();
            relay(&two, "");
            two.desk.pin_alone("1.0.0");
            installed(&two);
            two.desk.pin("2.0.0");
            let undone = back.then(|| {
                let run = installed(&two).plan.run;
                remote::sent(&two.desk.store(), &run).unwrap().unwrap()
            });
            Self {
                undone,
                before: there(&two),
                known: sent(&two).len(),
                mine: bystanders_now(&two.laptop.path("skills")),
                two,
            }
        }

        fn act(&self) -> Result<Finished, Error> {
            match &self.undone {
                None => install(&self.two, yes),
                Some(undone) => remote::rollback(&self.two.desk.store(), undone, LIMIT, yes),
            }
        }

        /// One of the two, and never something in between.
        fn is_new(&self) -> bool {
            let old = [Some("1.0.0".into()), None];
            let (from, to) = match self.undone {
                None => (old, both_at("2.0.0")),
                Some(_) => (both_at("2.0.0"), old),
            };
            let now = versions(&self.two);
            assert!(now == from || now == to, "{now:?}");
            now == to
        }

        /// What the controller heard is true, and it can find out the rest over
        /// a new connection. Then the work can still be done.
        fn settle(&self, what: &str, heard: Result<Finished, Error>) {
            let two = &self.two;
            two.is_quiet();
            let store = two.desk.store();
            let mut new = sent(two);
            new.retain(|sent| !self.before.1.contains(&sent.plan.run));
            assert_eq!(new.len(), sent(two).len() - self.known, "{what}");
            let mut runs = two.laptop.store().runs().unwrap();
            runs.retain(|run| !self.before.1.contains(run));
            assert!(runs.len() <= 1 && new.len() <= 1, "{what}");
            match &heard {
                Ok(Finished::Run(done)) => {
                    assert_eq!(done.report.state, Some(RunState::Committed), "{what}");
                    assert!(self.is_new(), "{what}");
                }
                Ok(other) => panic!("{what}: {other:?}"),
                Err(error) if error.code == ErrorCode::OutcomeUnknown => {
                    let ask = format!("'fleet inspect {}'", new[0].plan.run);
                    assert!(error.to_string().contains(&ask), "{what}: {error}");
                }
                Err(error) => is_untouched(two, error, &self.before),
            }
            let Some(asked) = new.first() else {
                assert_eq!(runs, [], "{what}");
                self.finish(what);
                return;
            };

            let seen = there(two);
            let report = remote::inspect(&store, asked, LIMIT).unwrap();
            assert_eq!(there(two), seen, "{what}");
            assert_eq!(report.state.is_some(), !runs.is_empty(), "{what}");
            let Some(state) = report.state else {
                // The run never began, so it can still be approved.
                assert_eq!(there(two), self.before, "{what}");
                let done = remote::apply(&store, asked, LIMIT, yes).unwrap();
                assert_eq!(done.applied, Applied::Now, "{what}");
                assert_eq!(done.report.state, Some(RunState::Committed), "{what}");
                self.finish(what);
                return;
            };
            if !state.is_final() {
                let error = remote::apply(&store, asked, LIMIT, NEVER).unwrap_err();
                assert_eq!(error.code, ErrorCode::UnsettledRun, "{what}: {error}");
                let next = format!("is not finished; run 'fleet reconcile {}'", asked.plan.run);
                assert!(error.to_string().contains(&next), "{what}: {error}");
                let says = format!("does not tell what run {} did", asked.plan.run);
                assert!(error.to_string().contains(&says), "{what}: {error}");
                assert_eq!(there(two), seen, "{what}");
            }
            let settled = remote::reconcile(&store, asked, LIMIT).unwrap();
            let state = settled.report.state.unwrap();
            assert_eq!(self.is_new(), state == RunState::Committed, "{what}");
            let seen = there(two);
            let again = remote::apply(&store, asked, LIMIT, NEVER).unwrap();
            assert_eq!(
                (again.applied, again.report.state),
                (Applied::Before, Some(state)),
                "{what}"
            );
            assert_eq!(there(two), seen, "{what}");
            self.finish(what);
        }

        fn finish(&self, what: &str) {
            if !self.is_new() {
                let done = self.act().unwrap_or_else(|e| panic!("{what}: {e}"));
                assert!(matches!(done, Finished::Run(_)), "{what}: {done:?}");
            }
            assert!(self.is_new(), "{what}");
            let mine = bystanders_now(&self.two.laptop.path("skills"));
            assert_eq!(mine, self.mine, "{what}");
        }
    }

    /// Before the whole message, in its length, in its contents and after it.
    #[test]
    fn a_connection_can_be_cut_anywhere() {
        let mut cuts = Vec::new();
        for back in [false, true] {
            let case = Case::new(back);
            relay(&case.two, "log");
            let done = case.act();
            case.two.is_quiet();
            let counts = fs::read_to_string(case.two.ssh("counts")).unwrap();
            let mut counts = counts.split(' ').map(|count| count.parse::<u64>().unwrap());
            let counts = [counts.next().unwrap(), counts.next().unwrap()];
            case.settle("no cut", done);
            assert!(counts[0] >= 6 && counts[1] >= 6, "{counts:?}");
            for (side, name) in ["requests", "replies"].into_iter().enumerate() {
                for number in 1..=counts[side] {
                    for place in ["start", "head", "middle", "end"] {
                        // Only the last answer is not followed by a request.
                        if side == 1 && place == "end" && number < counts[1] {
                            continue;
                        }
                        let job = format!("cut {name} {number} {place}");
                        cuts.push((back, job, number == counts[side], place));
                    }
                }
            }
        }
        println!("{} cuts", cuts.len());
        each(&cuts, |(back, job, is_last, place)| {
            let case = Case::new(*back);
            relay(&case.two, job);
            let heard = case.act();
            assert!(case.two.ssh("was-cut").exists(), "{job}");
            relay(&case.two, "");
            // The last request is the approval, and the last answer the outcome.
            let is_heard = heard.is_ok();
            let is_unknown =
                matches!(&heard, Err(error) if error.code == ErrorCode::OutcomeUnknown);
            let may_be_heard = job.contains("replies") && *place == "end" && *is_last;
            assert!(!is_heard || may_be_heard, "{job}");
            assert_eq!(is_unknown || is_heard, *is_last, "{job}: {heard:?}");
            case.settle(job, heard);
        });
    }

    /// The work for step 1, 2 and so on, until there is no such step.
    fn at_every_step(least: usize, work: impl Fn(usize) -> bool + Sync) {
        quick();
        let (next, end) = (AtomicUsize::new(1), AtomicUsize::new(usize::MAX));
        thread::scope(|threads| {
            for _ in 0..6 {
                threads.spawn(|| {
                    loop {
                        let step = next.fetch_add(1, Ordering::Relaxed);
                        if step >= end.load(Ordering::Relaxed) {
                            return;
                        }
                        if !work(step) {
                            end.fetch_min(step, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        let steps = end.into_inner() - 1;
        println!("{steps} steps");
        assert!(steps >= least, "only {steps} steps");
    }

    /// Sampled across the run. `tests/target.rs` takes every step without `ssh`.
    #[test]
    fn the_target_can_be_killed_at_any_step() {
        let is_all = std::env::var_os("FLEET_TEST_ALL").is_some();
        let (stride, least) = if is_all { (3, 40) } else { (6, 20) };
        at_every_step(least, |step| {
            let step = stride * step - 1;
            let case = Case::new(false);
            case.two.serve(&[("FLEET_CRASH_AT", step.to_string())]);
            let heard = case.act();
            case.two.serve(&[]);
            let was_killed = heard.is_err();
            case.settle(&format!("killed at step {step}"), heard);
            was_killed
        });
    }

    /// What the controller has to know of a run is stored before the target can
    /// begin it, also when this computer stops or its disk fails.
    #[test]
    fn the_controller_can_be_killed_at_every_step() {
        for (variable, least) in [("FLEET_CRASH_AT", 8), ("FLEET_FAIL_AT", 5)] {
            at_every_step(least, |step| {
                let case = Case::new(false);
                let two = &case.two;
                let args = [&apply_args()[..], &["--json"]].concat();
                let what = format!("{variable} {step}");
                let done = quickly(two.desk.command(&args), &[(variable, step.to_string())]).end();
                let is_changed = {
                    two.is_quiet();
                    there(two) != case.before
                };
                assert!(!is_changed || sent(two).len() > case.known, "{what}");
                if done.exit == Some(0) {
                    assert!(is_changed, "{what}");
                    return false;
                }
                let heard = match done.signal {
                    Some(_) => ErrorCode::OutcomeUnknown,
                    None => done.error(),
                };
                // A disk that fails stops the work before the approval leaves.
                assert!(done.signal.is_some() || !is_changed, "{what}: {done:?}");
                let mut run = sent(two).into_iter().map(|sent| sent.plan.run);
                let run = run.rfind(|run| !case.before.1.contains(run));
                let error = match run {
                    Some(run) => Error::new(heard, format!("'fleet inspect {run}'")),
                    None => Error::new(heard, "nothing"),
                };
                if done.signal.is_some() && sent(two).len() > case.known {
                    case.settle(&what, Err(error));
                } else {
                    assert_eq!(there(two), case.before, "{what}");
                    case.finish(&what);
                }
                true
            });
        }
    }

    /// A crash can have left the stored plan in a state that a loss of power
    /// undoes. Nobody can ask about a run that this computer has forgotten.
    #[test]
    fn a_plan_that_may_be_lost_is_not_carried_out() {
        let case = Case::new(false);
        let two = &case.two;
        let run = planned(two).plan.run;
        let args = ["apply", run.as_str(), "--json"];
        // With this answer every file is here already, so that nothing else has
        // to be made durable.
        assert_eq!(two.typed(&two.desk, &args, "no\n").exit, Some(4));
        let before = there(two);
        let fails = [("FLEET_FAIL_AT", "1".to_owned())];
        let done = quickly(two.desk.command(&args), &fails).end();
        assert_ne!(done.exit, Some(0), "{done:?}");
        two.is_quiet();
        assert_eq!(there(two), before);
        assert_eq!(two.typed(&two.desk, &args, "yes\n").exit, Some(0));
        assert!(case.is_new());
    }

    /// The person there takes the pairing back while a run is held in the middle.
    /// That waits, and after it nothing changes any more.
    #[test]
    fn a_revoke_waits_for_a_run_and_ends_it_all() {
        let held = AtomicUsize::new(0);
        let is_all = std::env::var_os("FLEET_TEST_ALL").is_some();
        let steps: &[usize] = if is_all {
            &[90, 100, 110, 120, 130, 140, 150]
        } else {
            &[100, 120, 140]
        };
        each(steps, |step| {
            let case = Case::new(false);
            let two = &case.two;
            two.serve(&[("FLEET_PAUSE_AT", step.to_string())]);
            let plan = Cell::new(None);
            let approve = |shown: &Plan, clock: &dyn Fn() -> Millis| {
                plan.set(Some(shown.clone()));
                yes(shown, clock)
            };
            let desired = two.desired();
            let sources = two.desk.path("");
            let limit = Duration::from_millis(1500);
            let is_over = AtomicBool::new(false);
            let (error, after) = thread::scope(|threads| {
                let revoke = threads.spawn(|| {
                    let runs = || two.laptop.store().runs().unwrap().len();
                    let started = std::time::Instant::now();
                    while runs() == case.before.1.len() {
                        // Whatever is held before its run goes on when the
                        // controller gives up, and that is not what this is about.
                        let is_late = started.elapsed() > limit * 3 / 4;
                        if is_late || is_over.load(Ordering::Relaxed) {
                            return None;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    let started = std::time::Instant::now();
                    fleet::pair::revoke(&two.laptop.root()).unwrap();
                    // As long as the controller had patience, or nearly.
                    let waited = started.elapsed();
                    assert!(waited > limit / 4, "{step}: {waited:?}");
                    Some((two.laptop.state(), two.laptop.untouched()))
                });
                let error = remote::install(
                    &two.desk.root(),
                    &desired,
                    sources.to_str().unwrap(),
                    ask(),
                    limit,
                    approve,
                )
                .unwrap_err();
                is_over.store(true, Ordering::Relaxed);
                (error, revoke.join().unwrap())
            });
            // It was held before the run began, which is something else.
            let Some(after) = after else { return };
            held.fetch_add(1, Ordering::Relaxed);
            assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{step}: {error}");
            two.is_quiet();
            assert_eq!(
                (two.laptop.state(), two.laptop.untouched()),
                after,
                "{step}"
            );
            // The run was finished, and only the person there can tell now.
            assert!(case.is_new(), "{step}");
            let run = plan.take().unwrap().run;
            two.serve(&[]);
            for command in ["inspect", "apply", "reconcile", "rollback"] {
                let (code, _) = two.desk.error(&[command, run.as_str()]);
                assert_eq!(code, ErrorCode::NotPaired, "{command}");
            }
            assert_eq!(
                (two.laptop.state(), two.laptop.untouched()),
                after,
                "{step}"
            );
            let (report, _) = terminal::inspected(&two.laptop, &run);
            assert_eq!(report.state, Some(RunState::Committed), "{step}");
        });
        let held = held.into_inner();
        let least = if is_all { 3 } else { 2 };
        assert!(held >= least, "only {held} runs were held");
    }
}
