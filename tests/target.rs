//! What a paired controller can have done on a target, and what the target never
//! does for it. Over pipes, without `ssh`.

#[allow(dead_code)]
#[path = "support/counted.rs"]
mod counted;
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

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::process::{Child, ChildStdin, ChildStdout, Command};
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use fleet::apply::{Applied, action};
use fleet::contract::{MAX_MESSAGE_BYTES, encode};
use fleet::error::{Error, ErrorCode};
use fleet::inspect::RunReport;
use fleet::measure::clock;
use fleet::model::*;
use fleet::pair;
use fleet::plan::{Ask, Outcome};
use fleet::worker::{Client, Reply, Request, serve};
use rustix::process::{Pid, Signal, kill_process};
use talk::*;
use terminal::{applied, apply, bystanders, bystanders_now, names, owner};
use world::*;

/// A controller and its worker, which are both about this world. The sources are
/// only for the controller.
struct Talk {
    client: Client<ChildStdout, ChildStdin>,
    child: Child,
}

impl Talk {
    fn new(world: &World, known: &Paired) -> Self {
        Self::with(worker(world), known)
    }

    fn with(mut command: Command, known: &Paired) -> Self {
        let mut child = command.spawn().unwrap();
        let (output, input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let (client, _) = Client::open(output, input, known).unwrap();
        Self { client, child }
    }

    fn outcome(&mut self, world: &World) -> Outcome {
        self.client.propose(ask(), wanted(world)).unwrap().outcome
    }

    fn planned(&mut self, world: &World) -> Plan {
        match self.outcome(world) {
            Outcome::Planned(plan) => *plan,
            other => panic!("{other:?}"),
        }
    }

    fn send(&mut self, world: &World, run: &RunId, list: Vec<Digest>) -> Result<(), Error> {
        let contents = contents(world);
        let read = |digest: &Digest| Ok(contents[digest].clone());
        self.client.send(run, list, read, || {})
    }

    /// Everything from the plan to its outcome.
    fn install(&mut self, world: &World) -> (Plan, RunReport) {
        let plan = self.planned(world);
        let missing = self.client.missing(&plan.run).unwrap();
        self.send(world, &plan.run, missing).unwrap();
        let (now, report) = self.client.apply(&plan.run, &grant(&plan)).unwrap();
        assert_eq!(now, Applied::Now);
        assert_eq!(report.state, Some(RunState::Committed), "{report:?}");
        (plan, report)
    }

    /// Nothing was wrong on the other side.
    fn end(self) {
        drop(self.client);
        let out = self.child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
    }
}

fn ask() -> Ask {
    Ask {
        target: "desk".parse().unwrap(),
        product: Some("codex".parse().unwrap()),
        skill: SKILL.parse().unwrap(),
        take_over: false,
        same: false,
        remove: false,
    }
}

fn wanted(world: &World) -> Wanted {
    let desired = world.checked().desired.unwrap();
    Wanted::new(&desired, &SKILL.parse().unwrap(), false).unwrap()
}

/// Every file of both packages as it is now, by its digest.
fn contents(world: &World) -> BTreeMap<Digest, Vec<u8>> {
    let files = ["format-note", "other"].into_iter().flat_map(|name| {
        ["SKILL.md", "scripts/run.sh"].map(|file| world.path("src").join(name).join(file))
    });
    let files = files.map(|file| fs::read(file).unwrap());
    files.map(|bytes| (Digest::of(&bytes), bytes)).collect()
}

fn grant(plan: &Plan) -> Grant {
    let (now, body) = (clock(), &plan.body);
    let person = Actor::person(&body.owner).unwrap();
    Grant {
        run: plan.run.clone(),
        plan: plan.digest.clone(),
        owner: body.owner.clone(),
        target: body.target.clone(),
        actions: BTreeSet::from([action(&body.action)]),
        granted_to: person.clone(),
        granted_by: person,
        granted_at_ms: now,
        expires_at_ms: plan.valid_until(now).unwrap(),
    }
}

/// The version that a link leads to, by the contents of the skill.
fn version(world: &World, name: &str) -> Option<String> {
    let text = fs::read_to_string(world.skill(name).join("SKILL.md")).ok()?;
    text.split(' ').nth(1).map(Into::into)
}

/// The same files and links, whoever asks for them.
#[test]
fn a_controller_gets_the_same_plan_and_the_same_result_as_a_person_there() {
    let world = World::new();
    bystanders(&world);
    let mine = bystanders_now(&world.path("skills"));
    let known = paired(&world);
    let mut talk = Talk::new(&world, &known);

    let plan = talk.planned(&world);
    assert_eq!(plan.sources, None);
    assert_eq!(world.planned().body, plan.body);
    assert_eq!(world.plan(&plan.run).unwrap(), Some(plan.clone()));
    let missing = talk.client.missing(&plan.run).unwrap();
    let all: Vec<_> = contents(&world).into_keys().collect();
    assert_eq!(missing, all);
    // What is there already does not have to come again.
    talk.send(&world, &plan.run, missing[1..].to_vec()).unwrap();
    assert_eq!(talk.client.missing(&plan.run).unwrap(), missing[..1]);
    talk.send(&world, &plan.run, missing[..1].to_vec()).unwrap();
    assert_eq!(talk.client.missing(&plan.run).unwrap(), []);
    assert_eq!(version(&world, "format-note"), None);

    let (applied, first) = talk.client.apply(&plan.run, &grant(&plan)).unwrap();
    assert_eq!(applied, Applied::Now);
    assert_eq!(first.state, Some(RunState::Committed));
    for name in ["format-note", "other"] {
        assert_eq!(version(&world, name).as_deref(), Some("1.0.0"));
        assert_eq!(owner(&world, name).unwrap().run, plan.run);
    }
    assert_eq!(talk.outcome(&world), Outcome::Unchanged(vec![]));

    // Once more is not a second time.
    let before = world.state();
    for _ in 0..2 {
        let (applied, again) = talk.client.apply(&plan.run, &grant(&plan)).unwrap();
        assert_eq!((applied, &again), (Applied::Before, &first));
        let (applied, again) = talk.client.reconcile(&plan.run).unwrap();
        assert_eq!((applied, again.state), (Applied::Before, first.state));
    }
    assert_eq!(talk.client.missing(&plan.run).unwrap(), []);
    assert_eq!(world.state(), before);

    // An update, and back.
    world.pin("2.0.0");
    let (second, _) = talk.install(&world);
    assert_eq!(version(&world, "other").as_deref(), Some("2.0.0"));
    let answer = talk.client.propose_rollback(&second.run).unwrap();
    let Outcome::Planned(back) = answer.outcome else {
        panic!("{answer:?}")
    };
    assert_eq!(talk.client.missing(&back.run).unwrap(), []);
    let (_, report) = talk.client.apply(&back.run, &grant(&back)).unwrap();
    assert_eq!(report.state, Some(RunState::Committed));
    assert_eq!(version(&world, "other").as_deref(), Some("1.0.0"));
    assert_eq!(owner(&world, "other").unwrap().run, back.run);

    // A plan that nobody wants any more never happens.
    let third = talk.planned(&world);
    let (applied, report) = talk.client.reconcile(&third.run).unwrap();
    assert_eq!(applied, Applied::Now);
    assert_eq!(report.reason.unwrap().code, ErrorCode::Withdrawn);
    let (applied, report) = talk.client.apply(&third.run, &grant(&third)).unwrap();
    assert_eq!(applied, Applied::Before);
    assert_eq!(report.state, Some(RunState::Abandoned));
    talk.end();
    assert_eq!(version(&world, "other").as_deref(), Some("1.0.0"));
    assert_eq!(bystanders_now(&world.path("skills")), mine);
}

/// Every request that changes something ends the conversation if it is refused,
/// so each of these needs a new one.
#[test]
fn what_a_controller_wants_is_checked_like_a_lock_file() {
    type Change = fn(&mut Ask, &mut Wanted);
    /// A package that says of itself that it is right.
    fn repair(wanted: &mut Wanted) {
        for package in &mut wanted.packages {
            package.tree = tree_digest(&package.files).unwrap();
        }
    }
    use ErrorCode::*;
    let cases: &[(&str, ErrorCode, Change)] = &[
        ("another target", WrongTarget, |ask, _| {
            ask.target = "lap".parse().unwrap();
        }),
        ("another owner", ForeignOwner, |_, wanted| {
            wanted.owner = "bob".parse().unwrap();
        }),
        ("a product of nobody", InvalidValue, |ask, _| {
            ask.product = Some("claude".parse().unwrap());
        }),
        ("a skill without a package", MissingPin, |ask, _| {
            ask.skill = "example/third".parse().unwrap();
        }),
        ("one package too few", MissingPin, |_, wanted| {
            wanted
                .packages
                .retain(|package| package.name.as_str() == SKILL);
        }),
        ("one package too many", InvalidValue, |ask, _| {
            ask.skill = "example/other".parse().unwrap();
        }),
        ("packages to remove something", InvalidValue, |ask, _| {
            ask.remove = true;
        }),
        ("the same package twice", InvalidValue, |_, wanted| {
            wanted.packages.push(wanted.packages[0].clone());
        }),
        ("a circle", DependencyCycle, |_, wanted| {
            for package in &mut wanted.packages {
                package.requires = [SKILL.parse().unwrap()].into();
            }
        }),
        ("a name that two have", NameConflict, |_, wanted| {
            let mut third = wanted.packages[0].clone();
            third.name = "foreign/format-note".parse().unwrap();
            third.requires = Default::default();
            for package in &mut wanted.packages {
                if package.name.as_str() == SKILL {
                    package.requires.insert(third.name.clone());
                }
            }
            wanted.packages.push(third);
        }),
        ("another tree", ContentMismatch, |_, wanted| {
            wanted.packages[0].files[0].executable ^= true;
        }),
        ("no SKILL.md", MissingFile, |_, wanted| {
            wanted.packages[0]
                .files
                .retain(|file| file.path.as_str() != "SKILL.md");
            repair(wanted);
        }),
        ("a file as a folder", NameConflict, |_, wanted| {
            let file = PackageFile {
                path: "SKILL.md/more".parse().unwrap(),
                ..wanted.packages[0].files[0].clone()
            };
            wanted.packages[0].files.push(file);
            repair(wanted);
        }),
        ("too large", PackageTooLarge, |_, wanted| {
            wanted.packages[0].files[0].size = MAX_PACKAGE_BYTES;
            repair(wanted);
        }),
        ("larger than a number", PackageTooLarge, |_, wanted| {
            wanted.packages[0]
                .files
                .iter_mut()
                .for_each(|file| file.size = u64::MAX);
            repair(wanted);
        }),
        ("a version with a line", InvalidValue, |_, wanted| {
            wanted.packages[0].version = "1\nOwner: bob".into();
        }),
        ("no license", InvalidValue, |_, wanted| {
            wanted.packages[0].license = " ".into();
        }),
    ];
    let world = World::new();
    let known = paired(&world);
    let before = (world.state(), world.untouched());
    for (what, code, change) in cases {
        let (mut ask, mut wanted) = (ask(), wanted(&world));
        change(&mut ask, &mut wanted);
        let mut talk = Talk::new(&world, &known);
        let error = talk.client.propose(ask, wanted).unwrap_err();
        assert_eq!(error.code, *code, "{what}: {error}");
        assert!(talk.client.observe().is_err(), "{what}");
        talk.end();
        assert_eq!((world.state(), world.untouched()), before, "{what}");
    }
    // Nothing in the way of the right one.
    Talk::new(&world, &known).install(&world);
}

/// The requests as text, because the types leave no room for these.
#[test]
fn a_request_cannot_say_where_something_goes() {
    let world = World::new();
    let known = paired(&world);
    let desired = Box::new(wanted(&world));
    let good = encode(&Request::Propose {
        ask: ask(),
        desired,
    });
    let good = String::from_utf8(good.unwrap()).unwrap();
    let before = (world.state(), world.untouched());
    for (from, to) in [
        (r#""ask":{"#, r#""ask":{"folder":"/tmp","#),
        (r#""desired":{"#, r#""desired":{"products":{},"#),
        (r#""desired":{"#, r#""desired":{"releases":"/tmp","#),
        (r#""propose":{"#, r#""propose":{"sources":"/tmp","#),
        ("scripts/run.sh", "../run.sh"),
        ("scripts/run.sh", "/tmp/run.sh"),
        ("scripts/run.sh", "scripts//run.sh"),
        ("src/other", "../other"),
        ("example/other", "example/../other"),
    ] {
        assert!(good.contains(from), "{from}");
        let bad = good.replace(from, to);
        let input = frame(b'J', bad.as_bytes());
        let (input, output, given) = scripted(&known, &input[..]);
        serve(input, output, &here(&world.root()), || {
            panic!("nobody asked")
        })
        .unwrap();
        let [_, _, Reply::Error(error)] = &answers(&given.take())[..] else {
            panic!("{to}")
        };
        assert_eq!(error.code, ErrorCode::InvalidMessage, "{to}: {error}");
        assert_eq!((world.state(), world.untouched()), before);
    }
}

/// The objects in the store, whatever their contents.
fn objects(world: &World) -> Vec<String> {
    let folder = world.root().join("objects");
    let folders = names(&folder).into_iter();
    folders.flat_map(|name| names(&folder.join(name))).collect()
}

#[test]
fn only_what_the_plan_names_and_lacks_is_taken() {
    let world = World::new();
    let known = paired(&world);
    let mut talk = Talk::new(&world, &known);
    let run = talk.planned(&world).run;
    let list = talk.client.missing(&run).unwrap();
    talk.send(&world, &run, list[..1].to_vec()).unwrap();
    // Another plan, which is about other contents.
    world.pin("2.0.0");
    let other = talk.planned(&world).run;
    let of_other = talk.client.missing(&other).unwrap();
    talk.end();
    world.pin("1.0.0");
    let contents = contents(&world);
    let whole = |digest: &Digest| frame(b'B', &contents[digest]);

    let asking = |list: &[Digest]| {
        request(&Request::Objects {
            run: run.clone(),
            list: list.to_vec(),
        })
    };
    let one = &list[1..2];
    let (right, size) = (&contents[&one[0]], contents[&one[0]].len());
    let mut changed = right.clone();
    changed[0] ^= 1;
    let too_long = [&right[..], b"x"].concat();
    use ErrorCode::*;
    let cases = [
        ("there already", &list[..1], whole(&list[0]), NotPermitted),
        (
            "twice",
            &[one, one].concat()[..],
            whole(&one[0]),
            NotPermitted,
        ),
        ("of another run", &of_other[..1], vec![], NotPermitted),
        ("of no run", &[Digest::of(b"x")], vec![], NotPermitted),
        (
            "other contents",
            one,
            frame(b'B', &changed),
            ContentMismatch,
        ),
        ("too much", one, frame(b'B', &too_long), MessageTooLarge),
        (
            "too much, in parts",
            one,
            { [frame(b'B', &right[..1]), frame(b'B', right)].concat() },
            MessageTooLarge,
        ),
        (
            "nothing",
            one,
            [frame(b'B', b""), whole(&one[0])].concat(),
            InvalidMessage,
        ),
        ("a request", one, asking(&[]), InvalidMessage),
        ("the end", one, vec![], InvalidMessage),
        ("too little", one, frame(b'B', &right[1..]), InvalidMessage),
        (
            "half a frame",
            one,
            whole(&one[0])[..size].to_vec(),
            InvalidMessage,
        ),
    ];
    let before = (world.untouched(), objects(&world));
    assert_eq!(before.1.len(), 1);
    for (what, list, bytes, code) in cases {
        // What comes after it is not taken for a request.
        let after = request(&Request::Missing { run: run.clone() });
        let is_cut = matches!(what, "the end" | "too little" | "half a frame");
        let after = if is_cut { &[][..] } else { &after };
        let input = [&asking(list), &bytes[..], after].concat();
        let (input, output, given) = scripted(&known, &input[..]);
        serve(input, output, &here(&world.root()), || {
            panic!("nobody asked")
        })
        .unwrap();
        let [_, _, Reply::Error(error)] = &answers(&given.take())[..] else {
            panic!("{what}")
        };
        assert_eq!(error.code, code, "{what}: {error}");
        assert_eq!((world.untouched(), objects(&world)), before, "{what}");
    }

    // In parts of any size, and then it is there.
    let parts: Vec<_> = right.chunks(5).flat_map(|p| frame(b'B', p)).collect();
    let input = [asking(one), parts].concat();
    let (input, output, given) = scripted(&known, &input[..]);
    serve(input, output, &here(&world.root()), || {
        panic!("nobody asked")
    })
    .unwrap();
    assert_eq!(answers(&given.take())[2], Reply::Stored);
    assert_eq!(objects(&world).len(), 2);
}

/// A size in a request costs nothing until the bytes are there.
#[test]
fn a_large_file_is_not_believed_before_it_comes() {
    let world = World::new();
    let known = paired(&world);
    let mut wanted = wanted(&world);
    let large = &mut wanted.packages[0];
    let already: u64 = large.files[1..].iter().map(|file| file.size).sum();
    large.files[0].size = MAX_PACKAGE_BYTES - already;
    large.files[0].sha256 = Digest::of(b"never");
    large.tree = tree_digest(&large.files).unwrap();
    let mut talk = Talk::new(&world, &known);
    let Outcome::Planned(plan) = talk.client.propose(ask(), wanted).unwrap().outcome else {
        panic!()
    };
    talk.end();
    let list = vec![Digest::of(b"never")];
    let objects = request(&Request::Objects {
        run: plan.run.clone(),
        list,
    });
    let part = frame(b'B', &vec![b'x'; MAX_MESSAGE_BYTES]);
    let input = [&objects[..], &part, &b"B\0\x10\0\0"[..]].concat();
    let (input, output, given) = scripted(&known, &input[..]);
    let (result, most) = counted::most_held(|| {
        let root = world.root();
        serve(input, output, &here(&root), || panic!("nobody asked"))
    });
    assert_eq!(result, Ok(()));
    assert!(matches!(answers(&given.take())[2], Reply::Error(_)));
    assert!(most < 6 * MAX_MESSAGE_BYTES, "{most}");
}

#[test]
fn a_grant_has_to_be_for_exactly_this_plan() {
    let world = World::new();
    let known = paired(&world);
    let mut talk = Talk::new(&world, &known);
    let plan = talk.planned(&world);
    let missing = talk.client.missing(&plan.run).unwrap();
    talk.send(&world, &plan.run, missing).unwrap();
    talk.end();
    fn bob() -> Actor {
        Actor::person(&"bob".parse().unwrap()).unwrap()
    }
    use ErrorCode::*;
    type Case = (&'static str, ErrorCode, fn(&mut Grant));
    let cases: &[Case] = &[
        ("run", NotPermitted, |g| g.run = RunId::from_random([5; 16])),
        ("plan", NotPermitted, |g| g.plan = Digest::of(b"x")),
        ("owner", ForeignOwner, |g| g.owner = "bob".parse().unwrap()),
        ("instance", NotPermitted, |g| {
            g.target.instance = InstanceId::from_random([1; 16]);
        }),
        ("action", NotPermitted, |g| {
            g.actions = [Action::Rollback].into()
        }),
        ("actor", NotPermitted, |g| g.granted_to = bob()),
        ("giver", NotPermitted, |g| g.granted_by = bob()),
        ("past", GrantExpired, |g| {
            g.granted_at_ms -= 60_000;
            g.expires_at_ms = g.granted_at_ms + 1;
        }),
        ("future", NotPermitted, |g| g.granted_at_ms += 120_000),
        ("length", NotPermitted, |g| g.expires_at_ms += 120_000),
    ];
    let before = (world.state(), world.untouched());
    for (what, code, change) in cases {
        let mut grant = grant(&plan);
        change(&mut grant);
        let mut talk = Talk::new(&world, &known);
        let error = talk.client.apply(&plan.run, &grant).unwrap_err();
        assert_eq!(error.code, *code, "{what}: {error}");
        talk.end();
        assert_eq!((world.state(), world.untouched()), before, "{what}");
    }
    // The grant is good, but the plan is not any more.
    let old = Plan::new(
        RunId::from_random([5; 16]),
        clock() - PLAN_MS,
        None,
        plan.body.clone(),
    );
    let old = old.unwrap();
    fleet::plan::keep(&world.store(), &old).unwrap();
    let grant = Grant {
        run: old.run.clone(),
        ..grant(&plan)
    };
    for step in 0..2 {
        let mut talk = Talk::new(&world, &known);
        let error = match step {
            0 => talk.client.missing(&old.run).unwrap_err(),
            _ => talk.client.apply(&old.run, &grant).unwrap_err(),
        };
        assert_eq!(error.code, ErrorCode::ExpiredPlan);
    }
    assert_eq!(names(&world.path("skills")), Vec::<String>::new());
}

/// The person there can manage more than the controller may.
#[test]
fn a_controller_can_do_nothing_about_another_folder() {
    let world = World::new();
    let known = paired(&world);
    fs::create_dir(world.path("more")).unwrap();
    let (skills, more) = (world.path("skills"), world.path("more"));
    let (skills, more) = (skills.to_str().unwrap(), more.to_str().unwrap());
    world.configure(&[(skills, more)]);
    let run = world.planned();
    assert_eq!(apply(&world, &run.run).exit, Some(0));
    world.pin("2.0.0");
    let next = world.planned();
    for plan in [&run, &next] {
        nothing_can_be_done(&world, &known, plan, "more");
    }
}

/// Not with a plan of the person there either, which is about this folder.
fn nothing_can_be_done(world: &World, known: &Paired, plan: &Plan, folder: &str) {
    type Try = fn(&mut Talk, &World, &Plan) -> Result<(), Error>;
    let tries: [Try; 5] = [
        |talk, _, plan| talk.client.missing(&plan.run).map(drop),
        |talk, world, plan| talk.send(world, &plan.run, vec![]),
        |talk, _, plan| talk.client.apply(&plan.run, &grant(plan)).map(drop),
        |talk, _, plan| talk.client.reconcile(&plan.run).map(drop),
        |talk, _, plan| talk.client.propose_rollback(&plan.run).map(drop),
    ];
    let before = (world.state(), snapshot(&world.path(folder)));
    for (number, attempt) in tries.iter().enumerate() {
        let mut talk = Talk::new(world, known);
        let error = attempt(&mut talk, world, plan).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotPermitted, "{number}: {error}");
        talk.end();
        assert_eq!((world.state(), snapshot(&world.path(folder))), before);
    }
}

/// A pairing for this folder with skills, and this instruction file.
fn agreed(world: &World, skills: Option<&str>, file: Option<&str>) -> Paired {
    let map = |path: Option<&str>| {
        let path = path.map(|path| world.path(path).to_str().unwrap().to_owned());
        let codex: ProductId = "codex".parse().unwrap();
        path.map(|path| (codex, path)).into_iter().collect()
    };
    let (target, owner) = ("desk".parse().unwrap(), "alice".parse().unwrap());
    let (folders, files) = (map(skills), map(file));
    let enrolment = pair::prepare(&world.root(), &target, &owner, &folders, &files, &[]);
    let offer = pair::offer(&world.root(), enrolment.unwrap(), clock).unwrap();
    accepted(world, &offer.code).unwrap()
}

/// What a controller wants for `codex` if this is the file in its configuration.
fn text_for(name: &str) -> (Ask, Wanted) {
    let owner: OwnerId = "alice".parse().unwrap();
    let instructions = Instructions {
        file: format!("/Users/example/{name}"),
        text: "Be kind.\n".into(),
        parts: Vec::new(),
    };
    let package = instructions.package(&owner).unwrap();
    let ask = Ask {
        skill: package.name.clone(),
        ..ask()
    };
    let wanted = Wanted {
        owner,
        config: Digest::of(b"config"),
        lock: Digest::of(b"lock"),
        packages: vec![package],
    };
    (ask, wanted)
}

/// Being allowed to place one file is no permission for anything else in that folder,
/// and neither is a folder for skills one for instructions.
#[test]
fn a_controller_can_place_exactly_the_instruction_file_that_was_agreed_on() {
    let world = World::new();
    fs::create_dir(world.path("home")).unwrap();
    let file = "home/AGENTS.md";
    let refused = |known: &Paired, (ask, wanted): (Ask, Wanted), code: ErrorCode, what: &str| {
        let before = (
            world.state(),
            snapshot(&world.path("home")),
            world.untouched(),
        );
        let mut talk = Talk::new(&world, known);
        let error = talk.client.propose(ask, wanted).unwrap_err();
        assert_eq!(error.code, code, "{what}: {error}");
        talk.end();
        let now = (
            world.state(),
            snapshot(&world.path("home")),
            world.untouched(),
        );
        assert_eq!(now, before, "{what}");
    };
    use ErrorCode::*;
    let known = agreed(&world, Some("skills"), None);
    refused(&known, text_for("AGENTS.md"), NotPermitted, "only skills");
    let known = agreed(&world, None, Some(file));
    let skill = || (ask(), wanted(&world));
    refused(&known, skill(), InvalidValue, "only instructions");

    let known = agreed(&world, Some("skills"), Some(file));
    refused(&known, text_for("CLAUDE.md"), NotPermitted, "another name");
    for (what, product) in [("another program", Some("claude")), ("no program", None)] {
        let (mut ask, wanted) = text_for("AGENTS.md");
        ask.product = product.map(|product| product.parse().unwrap());
        refused(&known, (ask, wanted), NotPermitted, what);
    }
    let (ask, mut both) = text_for("AGENTS.md");
    both.packages.extend(wanted(&world).packages);
    refused(&known, (ask, both), InvalidValue, "skills as well");
    let (ask, mut runs) = text_for("AGENTS.md");
    runs.packages[0].files[0].executable = true;
    runs.packages[0].tree = tree_digest(&runs.packages[0].files).unwrap();
    refused(&known, (ask, runs), InvalidValue, "a program");
    let (ask, mut two) = text_for("AGENTS.md");
    let more = PackageFile {
        path: "MORE.md".parse().unwrap(),
        ..two.packages[0].files[0].clone()
    };
    two.packages[0].files.push(more);
    two.packages[0].tree = tree_digest(&two.packages[0].files).unwrap();
    refused(&known, (ask, two), InvalidValue, "two files");
    let (ask, mut disguised) = text_for("AGENTS.md");
    disguised.packages[0].kind = ResourceKind::Skill;
    refused(&known, (ask, disguised), MissingFile, "as a skill");
    let (ask, mut disguised) = skill();
    for package in &mut disguised.packages {
        package.kind = ResourceKind::Instructions;
    }
    refused(&known, (ask, disguised), NotPermitted, "a skill as this");

    // Where it goes is what was agreed on, not what the controller has.
    let mut talk = Talk::new(&world, &known);
    let (ask, wanted) = text_for("AGENTS.md");
    let answer = talk.client.propose(ask, wanted).unwrap();
    let Outcome::Planned(plan) = answer.outcome else {
        panic!("{answer:?}")
    };
    let home = world.path("home");
    assert_eq!(plan.body.folder.path, home.to_str().unwrap());
    let missing = talk.client.missing(&plan.run).unwrap();
    let read = |_: &Digest| Ok(b"Be kind.\n".to_vec());
    talk.client.send(&plan.run, missing, read, || {}).unwrap();
    let (_, report) = talk.client.apply(&plan.run, &grant(&plan)).unwrap();
    assert_eq!(report.state, Some(RunState::Committed));
    talk.end();
    assert_eq!(names(&home), ["AGENTS.md"]);
    let text = fs::read_to_string(world.path(file)).unwrap();
    assert_eq!(text, "Be kind.\n");
    // The same pairing still places skills, and those go to their own folder.
    Talk::new(&world, &known).install(&world);
    assert_eq!(names(&home), ["AGENTS.md"]);
}

/// A pairing with instructions still lets a skill go, and only that.
#[test]
fn a_controller_removes_a_skill_and_no_instructions() {
    let world = World::new();
    fs::create_dir(world.path("home")).unwrap();
    let known = agreed(&world, Some("skills"), Some("home/AGENTS.md"));
    let mut talk = Talk::new(&world, &known);
    talk.install(&world);
    let (text, wanted) = text_for("AGENTS.md");
    let answer = talk.client.propose(text.clone(), wanted.clone()).unwrap();
    let Outcome::Planned(plan) = answer.outcome else {
        panic!("{answer:?}")
    };
    let missing = talk.client.missing(&plan.run).unwrap();
    let read = |_: &Digest| Ok(b"Be kind.\n".to_vec());
    talk.client.send(&plan.run, missing, read, || {}).unwrap();
    talk.client.apply(&plan.run, &grant(&plan)).unwrap();

    let mut remove = |ask: Ask| {
        let packages = Vec::new();
        let wanted = Wanted {
            packages,
            ..wanted.clone()
        };
        let ask = Ask {
            remove: true,
            ..ask
        };
        let outcome = talk.client.propose(ask, wanted).unwrap().outcome;
        if let Outcome::Planned(plan) = &outcome {
            let (_, report) = talk.client.apply(&plan.run, &grant(plan)).unwrap();
            assert_eq!(report.state, Some(RunState::Committed));
        }
        outcome
    };
    assert_eq!(remove(text), Outcome::Unchanged(vec![]));
    assert!(matches!(remove(ask()), Outcome::Planned(_)));
    talk.end();
    assert_eq!(version(&world, "format-note"), None);
    assert!(version(&world, "other").is_some());
    assert_eq!(names(&world.path("home")), ["AGENTS.md"]);
}

/// The person there may place both in one folder. A controller only has what it was
/// let in for.
#[test]
fn a_plan_there_gives_a_controller_no_other_folder_for_skills_or_instructions() {
    let world = World::new();
    fs::create_dir(world.path("home")).unwrap();
    let known = agreed(&world, Some("skills"), Some("home/AGENTS.md"));
    let (skills, home) = (world.path("skills"), world.path("home"));
    let (skills, home) = (skills.to_str().unwrap(), home.to_str().unwrap());

    // Instructions next to the skills.
    fs::write(world.path("text.md"), "Be kind.").unwrap();
    let file = format!(
        "[targets.desk.products.codex.instructions]\nfile = \"{skills}/AGENTS.md\"\n\
         parts = [\"text.md\"]\n\n[profiles.work]"
    );
    world.configure(&[("[profiles.work]", &file)]);
    let out = world.fleet(&["sync"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let runs = world.store().runs().unwrap();
    let plans = runs.iter().map(|run| world.plan(run).unwrap().unwrap());
    let is_text = |plan: &Plan| plan.body.skill.as_str() == "alice/instructions";
    let plan = plans.into_iter().find(is_text).unwrap();
    nothing_can_be_done(&world, &known, &plan, "skills");

    // A skill next to the instructions.
    world.configure(&[(skills, home)]);
    let plan = world.planned();
    nothing_can_be_done(&world, &known, &plan, "home");
}

/// Both can happen at the same time on one computer, and what the controller
/// planned for is not there any more.
#[test]
fn what_the_person_there_did_in_the_meantime_is_kept() {
    let world = World::new();
    let known = paired(&world);
    let mut talk = Talk::new(&world, &known);
    let plan = talk.planned(&world);
    let missing = talk.client.missing(&plan.run).unwrap();
    talk.send(&world, &plan.run, missing).unwrap();
    // A file of the person, who knows nothing of a plan.
    fs::write(world.skill("format-note"), "mine").unwrap();
    let before = world.untouched();
    let (_, report) = talk.client.apply(&plan.run, &grant(&plan)).unwrap();
    assert_eq!(report.state, Some(RunState::Abandoned));
    assert_eq!(report.reason.unwrap().code, ErrorCode::NotManaged);
    let path = world.skill("format-note").to_str().unwrap().to_owned();
    assert_eq!(report.left_alone.paths, [path]);
    assert_eq!(world.untouched(), before);
    assert!(matches!(talk.outcome(&world), Outcome::Refused(_)));
    talk.end();

    fs::remove_file(world.skill("format-note")).unwrap();
    let mut talk = Talk::new(&world, &known);
    let plan = talk.planned(&world);
    let theirs = applied(&world);
    let (_, report) = talk.client.apply(&plan.run, &grant(&plan)).unwrap();
    assert_eq!(report.reason.unwrap().code, ErrorCode::OutdatedPlan);
    assert_eq!(owner(&world, "format-note").unwrap().run, theirs.run);
}

/// A plan whose files never came changes nothing.
#[test]
fn a_run_without_its_files_changes_nothing() {
    let world = World::new();
    let known = paired(&world);
    let mut talk = Talk::new(&world, &known);
    let plan = talk.planned(&world);
    let missing = talk.client.missing(&plan.run).unwrap();
    talk.send(&world, &plan.run, missing[1..].to_vec()).unwrap();
    let before = world.untouched();
    let (_, report) = talk.client.apply(&plan.run, &grant(&plan)).unwrap();
    assert_eq!(report.state, Some(RunState::Abandoned));
    assert_eq!(report.reason.unwrap().code, ErrorCode::MissingObject);
    assert_eq!(world.untouched(), before);
    talk.end();
}

/// Whatever is asked in this conversation or a new one.
#[test]
fn after_a_revoke_no_request_changes_anything() {
    let world = World::new();
    let known = paired(&world);
    let mut talk = Talk::new(&world, &known);
    let plan = talk.planned(&world);
    let missing = talk.client.missing(&plan.run).unwrap();
    talk.end();
    type Try = fn(&mut Talk, &World, &Plan, &[Digest]) -> Result<(), Error>;
    let tries: [Try; 6] = [
        |talk, world, _, _| talk.client.propose(ask(), wanted(world)).map(drop),
        |talk, _, plan, _| talk.client.missing(&plan.run).map(drop),
        |talk, world, plan, list| talk.send(world, &plan.run, list.to_vec()),
        |talk, _, plan, _| talk.client.apply(&plan.run, &grant(plan)).map(drop),
        |talk, _, plan, _| talk.client.reconcile(&plan.run).map(drop),
        |talk, _, plan, _| talk.client.propose_rollback(&plan.run).map(drop),
    ];
    let mut talks: Vec<_> = tries.iter().map(|_| Talk::new(&world, &known)).collect();
    pair::revoke(&world.root()).unwrap();
    let before = (world.state(), world.untouched());
    for (number, (talk, attempt)) in talks.iter_mut().zip(tries).enumerate() {
        let error = attempt(talk, &world, &plan, &missing).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotPaired, "{number}: {error}");
        assert_eq!((world.state(), world.untouched()), before);
    }
    talks.into_iter().for_each(Talk::end);
}

/// A controller can stop in the middle of a file and stay connected. The person
/// there does not have to wait for it.
#[test]
fn a_silent_controller_does_not_hold_up_a_revoke() {
    let world = World::new();
    let known = paired(&world);
    let mut talk = Talk::new(&world, &known);
    let run = talk.planned(&world).run;
    let list = talk.client.missing(&run).unwrap();
    talk.end();
    let contents = contents(&world);
    let (first, second) = (&contents[&list[0]], &contents[&list[1]]);
    let second = frame(b'B', second);
    let (sent, rest) = second.split_at(second.len() / 2);

    let mut child = worker(&world).spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    opened(&mut input, &mut output, &known);
    let list = list[..2].to_vec();
    let asked = request(&Request::Objects { run, list });
    let asked = [&asked[..], &frame(b'B', first), sent].concat();
    input.write_all(&asked).unwrap();
    let folder = world.root().join("objects");
    while !folder.exists() || objects(&world).is_empty() {
        thread::sleep(Duration::from_millis(2));
    }
    let (done, is_done) = channel();
    let root = world.root();
    let revoke = thread::spawn(move || {
        pair::revoke(&root).unwrap();
        let _ = done.send(());
    });
    if is_done.recv_timeout(Duration::from_secs(5)).is_err() {
        drop(input);
        revoke.join().unwrap();
        panic!("the revoke waited for the controller");
    }
    let before = (world.state(), world.untouched());
    input.write_all(rest).unwrap();
    let [Reply::Error(error)] = &answers(&next(&mut output))[..] else {
        panic!("no error")
    };
    assert_eq!(error.code, ErrorCode::NotPaired, "{error}");
    drop(input);
    assert_eq!(child.wait().unwrap().code(), Some(0));
    assert_eq!((world.state(), world.untouched()), before);
}

/// An approval can be on its way for long. It counts for as long as the plan does,
/// but not after somebody took the plan back.
#[test]
fn an_approval_that_comes_after_a_reconcile_changes_nothing() {
    for is_taken_back in [false, true] {
        let world = World::new();
        let known = paired(&world);
        let mut talk = Talk::new(&world, &known);
        let plan = talk.planned(&world);
        let run = plan.run.clone();
        let missing = talk.client.missing(&run).unwrap();
        talk.send(&world, &run, missing).unwrap();

        // This worker has the approval, but does not get to it.
        let mut child = worker(&world).spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        opened(&mut input, &mut output, &known);
        let pid = Pid::from_child(&child);
        kill_process(pid, Signal::STOP).unwrap();
        let grant = Box::new(grant(&plan));
        let asked = Request::Apply {
            run: run.clone(),
            grant,
        };
        input.write_all(&request(&asked)).unwrap();
        assert_eq!(talk.client.inspect(&run).unwrap().state, None);
        if is_taken_back {
            let (_, report) = talk.client.reconcile(&run).unwrap();
            assert_eq!(report.reason.unwrap().code, ErrorCode::Withdrawn);
        }
        let before = (world.state(), world.untouched());
        kill_process(pid, Signal::CONT).unwrap();

        let answer = answers(&next(&mut output)).remove(0);
        let Reply::Ended { applied, report } = answer else {
            panic!("{answer:?}")
        };
        let new = version(&world, "format-note");
        match is_taken_back {
            true => {
                assert_eq!(applied, Applied::Before);
                assert_eq!(report.state, Some(RunState::Abandoned));
                assert_eq!((world.state(), world.untouched()), before);
                assert_eq!(new, None);
            }
            false => {
                assert_eq!(applied, Applied::Now);
                assert_eq!(new.as_deref(), Some("1.0.0"));
            }
        }
        drop(input);
        assert_eq!(child.wait().unwrap().code(), Some(0));
        talk.end();
    }
}

#[cfg(feature = "crash-test")]
mod interrupted {
    use rustix::event::{PollFd, PollFlags, poll};
    use std::io::{BufRead, BufReader, Read};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::terminal::{inspected, link_text};
    use super::*;

    fn quick(world: &World, variable: &str, step: usize) -> Command {
        let mut command = worker(world);
        command.env("FLEET_NO_FLUSH", "1");
        command.env(variable, step.to_string());
        command
    }

    /// Runs this for step 1, 2 and so on until it says that there was no such
    /// step, each time with a new world that has version 1.0.0 and pins 2.0.0.
    fn at_every_step(least: usize, work: impl Fn(&World, &Paired, usize) -> bool + Sync) {
        fleet::crash::NO_FLUSH.store(true, Ordering::Relaxed);
        let (next, end) = (AtomicUsize::new(1), AtomicUsize::new(usize::MAX));
        thread::scope(|threads| {
            for _ in 0..4 {
                threads.spawn(|| {
                    loop {
                        let step = next.fetch_add(1, Ordering::Relaxed);
                        if step >= end.load(Ordering::Relaxed) {
                            return;
                        }
                        let world = World::new();
                        world.pin_alone("1.0.0");
                        world.install("format-note");
                        world.pin("2.0.0");
                        bystanders(&world);
                        let known = paired(&world);
                        if !work(&world, &known, step) {
                            end.fetch_min(step, Ordering::Relaxed);
                        }
                    }
                });
            }
        });
        let steps = end.into_inner() - 1;
        assert!(steps >= least, "only {steps} steps");
    }

    /// One of the two, and never something in between.
    fn check(world: &World, is_new: bool) {
        let now = ["format-note", "other"].map(|name| version(world, name));
        let new = [Some("2.0.0".into()), Some("2.0.0".into())];
        let old = [Some("1.0.0".into()), None];
        assert_eq!(now, if is_new { new } else { old });
    }

    /// The target is killed at each step of the whole conversation. What the
    /// controller heard is never more than what is true.
    #[test]
    fn a_killed_worker_leaves_a_run_that_can_be_told_and_finished() {
        at_every_step(60, |world, known, step| {
            let before = bystanders_now(&world.path("skills"));
            let mut talk = Talk::with(quick(world, "FLEET_CRASH_AT", step), known);
            let run = (|| {
                let answer = talk.client.propose(ask(), wanted(world))?;
                let Outcome::Planned(plan) = answer.outcome else {
                    panic!()
                };
                let missing = talk.client.missing(&plan.run)?;
                talk.send(world, &plan.run, missing)?;
                Ok::<_, Error>(*plan)
            })();
            let heard = run.as_ref().ok().map(|plan| {
                let grant = grant(plan);
                (plan.clone(), talk.client.apply(&plan.run, &grant))
            });
            drop(talk.client);
            talk.child.wait().unwrap();
            let Some((plan, heard)) = heard else {
                // Before the grant, nothing can have happened.
                check(world, false);
                return true;
            };
            let is_told = heard.is_ok();
            if let Err(error) = heard {
                assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{step}: {error}");
            }

            // Asking again changes nothing. Once it is settled, it stays like that.
            let mut talk = Talk::with(quick(world, "FLEET_CRASH_AT", 0), known);
            let seen = world.untouched();
            talk.client.inspect(&plan.run).unwrap();
            assert_eq!(world.untouched(), seen);
            let (_, settled) = talk.client.reconcile(&plan.run).unwrap();
            let state = settled.state.unwrap();
            assert!(state.is_final(), "{step}: {state:?}");
            check(world, state == RunState::Committed);
            assert!(!is_told || state == RunState::Committed);
            let (applied, again) = talk.client.apply(&plan.run, &grant(&plan)).unwrap();
            assert_eq!((applied, again.state), (Applied::Before, Some(state)));
            assert_eq!(bystanders_now(&world.path("skills")), before);
            // And a new plan can follow.
            if state != RunState::Committed {
                talk.install(world);
                check(world, true);
            }
            !is_told
        });
    }

    /// Whatever was started is finished, although nobody listens any more.
    #[test]
    fn a_worker_whose_controller_has_gone_finishes_what_it_began() {
        at_every_step(25, |world, known, step| {
            let mut talk = Talk::with(quick(world, "FLEET_PAUSE_AT", 0), known);
            let plan = talk.planned(world);
            let missing = talk.client.missing(&plan.run).unwrap();
            talk.send(world, &plan.run, missing).unwrap();
            talk.end();

            let mut child = quick(world, "FLEET_PAUSE_AT", step).spawn().unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut output = child.stdout.take().unwrap();
            opened(&mut input, &mut output, known);
            let grant = Box::new(grant(&plan));
            let run = plan.run.clone();
            input
                .write_all(&request(&Request::Apply { run, grant }))
                .unwrap();
            let mut errors = child.stderr.take().unwrap();
            // Without a pause, the answer comes and the worker waits for more.
            let is_paused = {
                let mut ends = [
                    PollFd::new(&errors, PollFlags::IN),
                    PollFd::new(&output, PollFlags::IN),
                ];
                poll(&mut ends, None).unwrap();
                ends[1].revents().is_empty()
            };
            // Both ends at once, like a connection that is cut.
            drop((input, output));
            let mut text = String::new();
            errors.read_to_string(&mut text).unwrap();
            assert_eq!(text.lines().count(), usize::from(is_paused), "{text}");
            assert_eq!(child.wait().unwrap().code(), Some(0), "{step}");
            let (report, _) = inspected(world, &plan.run);
            assert_eq!(report.state, Some(RunState::Committed), "{step}");
            check(world, true);
            is_paused
        });
    }

    /// The change is made and then nothing can be told about it, because the
    /// stored plan was damaged in the meantime. That is not a run that failed.
    #[test]
    fn a_change_that_cannot_be_told_is_not_called_a_failure() {
        let world = World::new();
        let known = paired(&world);
        let mut talk = Talk::new(&world, &known);
        let plan = talk.planned(&world);
        let run = plan.run.clone();
        let missing = talk.client.missing(&run).unwrap();
        talk.send(&world, &run, missing).unwrap();
        talk.end();

        let mut command = worker(&world);
        command
            .env("FLEET_NO_FLUSH", "1")
            .env("FLEET_PAUSE_AT", "1-");
        let mut child = command.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        opened(&mut input, &mut output, &known);
        let grant = Box::new(grant(&plan));
        let asked = Request::Apply {
            run: run.clone(),
            grant,
        };
        input.write_all(&request(&asked)).unwrap();
        let file = world.root().join("plans").join(format!("{run}.json"));
        let stored = fs::read(&file).unwrap();
        let pauses = BufReader::new(child.stderr.take().unwrap()).lines();
        let answer = thread::scope(|threads| {
            threads.spawn(|| {
                let mut input = input;
                for _ in pauses.map(Result::unwrap) {
                    if version(&world, "other").is_some() {
                        fs::write(&file, "{").unwrap();
                    }
                    input.write_all(b"\n").unwrap();
                }
            });
            let answer = answers(&next(&mut output)).remove(0);
            // It waits for a next request, and there is none.
            kill_process(Pid::from_child(&child), Signal::KILL).unwrap();
            answer
        });
        child.wait().unwrap();
        let Reply::Error(error) = answer else {
            panic!("{answer:?}")
        };
        assert_eq!(error.code, ErrorCode::OutcomeUnknown, "{error}");
        let ask = format!("'fleet inspect {run}'");
        assert!(error.to_string().contains(&ask), "{error}");
        fs::write(&file, stored).unwrap();
        let (report, _) = inspected(&world, &run);
        assert_eq!(report.state, Some(RunState::Committed));
        assert_eq!(version(&world, "format-note").as_deref(), Some("1.0.0"));
    }

    /// The person there takes the pairing back while the controller is busy. That
    /// waits for what goes on, and after it nothing changes any more.
    #[test]
    fn a_revoke_has_the_last_word_at_every_step() {
        at_every_step(60, |world, known, step| {
            let mut child = quick(world, "FLEET_PAUSE_AT", step).spawn().unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut output = child.stdout.take().unwrap();
            opened(&mut input, &mut output, known);
            let mut errors = BufReader::new(child.stderr.take().unwrap());
            let (paused, pauses) = std::sync::mpsc::channel();
            let listening = thread::spawn(move || {
                let mut line = String::new();
                while errors.read_line(&mut line).unwrap() > 0 {
                    paused.send(()).unwrap();
                }
            });
            let (told, answers_) = std::sync::mpsc::channel();
            let hearing = thread::spawn(move || {
                let mut byte = [0; 5];
                while output.read_exact(&mut byte).is_ok() {
                    let length = u32::from_be_bytes(byte[1..].try_into().unwrap());
                    let mut payload = vec![0; length as usize];
                    output.read_exact(&mut payload).unwrap();
                    if told.send([&byte[..], &payload].concat()).is_err() {
                        return;
                    }
                }
            });
            // The conversation, up to where the worker waits.
            let mut revoked = None;
            let mut ask_for = |asked: Vec<u8>| -> Option<Reply> {
                let _ = input.write_all(&asked);
                loop {
                    if let Ok(answer) = answers_.try_recv() {
                        return Some(answers(&answer).remove(0));
                    }
                    if pauses.try_recv().is_ok() {
                        let after = thread::scope(|threads| {
                            let root = world.root();
                            let revoke = threads.spawn(move || {
                                pair::revoke(&root).unwrap();
                                (world.state(), world.untouched())
                            });
                            let mut waited = 0;
                            while !revoke.is_finished() && waited < 50 {
                                thread::sleep(Duration::from_millis(2));
                                waited += 1;
                            }
                            input.write_all(b"\n").unwrap();
                            revoke.join().unwrap()
                        });
                        revoked = Some(after);
                    }
                    if hearing.is_finished() {
                        return answers_.try_recv().ok().map(|a| answers(&a).remove(0));
                    }
                    thread::sleep(Duration::from_millis(1));
                }
            };
            (|| {
                let desired = Box::new(wanted(world));
                let asked = request(&Request::Propose {
                    ask: ask(),
                    desired,
                });
                let Reply::PlanAnswer(answer) = ask_for(asked)? else {
                    return None;
                };
                let Outcome::Planned(plan) = answer.outcome else {
                    panic!()
                };
                let run = plan.run.clone();
                let asked = request(&Request::Missing { run: run.clone() });
                let Reply::Missing(list) = ask_for(asked)? else {
                    return None;
                };
                let contents = contents(world);
                let parts = list
                    .iter()
                    .flat_map(|digest| frame(b'B', &contents[digest]));
                let parts: Vec<u8> = parts.collect();
                let objects = request(&Request::Objects {
                    run: run.clone(),
                    list: list.clone(),
                });
                let Reply::Stored = ask_for([objects, parts].concat())? else {
                    return None;
                };
                let grant = Box::new(grant(&plan));
                ask_for(request(&Request::Apply { run, grant }))
            })();
            drop(input);
            listening.join().unwrap();
            hearing.join().unwrap();
            assert_eq!(child.wait().unwrap().code(), Some(0), "{step}");
            let Some(after) = revoked else {
                return false;
            };
            assert_eq!((world.state(), world.untouched()), after, "{step}");
            assert!(link_text(&world.skill("format-note")).is_some());
            let new = version(world, "format-note").as_deref() == Some("2.0.0");
            check(world, new);
            true
        });
    }
}
