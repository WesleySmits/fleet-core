//! What a target decides by itself: who may offer it, who gets in with a code,
//! and who proves later to be that one. Over pipes, without `ssh`.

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

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Output};
use std::rc::Rc;
use std::sync::Barrier;
use std::thread;

use fleet::contract::{decode, digest, encode};
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::measure::clock;
use fleet::model::*;
use fleet::pair::{self, Invitation, Invited, Machine, Offered, Present, Revoked};
use fleet::worker::{Client, Reply, Request, Welcome, serve};
use talk::*;
use terminal::{Done, Terminal, contains, names};
use world::*;

/// The target, and what must not be printed there.
struct One {
    laptop: World,
    hidden: Hidden,
}

impl One {
    fn new() -> Self {
        let (laptop, hidden) = (World::new(), Hidden::default());
        Self { laptop, hidden }
    }

    fn offer(&self) -> Offer {
        let offer = offered_as(&self.laptop, "laptop", "alice");
        self.hidden.hide(offer.code.shown());
        offer
    }

    fn accept(&self, code: &Code) -> Result<Paired, Error> {
        let result = accepted(&self.laptop, code);
        let file = self.laptop.root().join("pairing.json");
        self.hidden.hide_stored(file);
        self.hidden.print(format!("{result:?}"));
        result
    }

    fn pair(&self) -> Paired {
        self.accept(&self.offer().code).unwrap()
    }

    fn pairing(&self) -> Option<Pairing> {
        stored_pairing(&self.laptop)
    }

    /// The program in a terminal, with this answer to its question.
    fn typed(&self, args: &[&str], keys: &str) -> Done {
        let terminal = Terminal::start(self.laptop.command(args));
        if terminal.wait() {
            terminal.answer(keys);
        }
        let done = terminal.end();
        self.hidden.print_screen(&done);
        done
    }
}

impl Drop for One {
    fn drop(&mut self) {
        if !thread::panicking() {
            self.hidden.check();
        }
    }
}

fn id() -> TargetId {
    "laptop".parse().unwrap()
}

/// For the person who offers, the first half of the story.
#[test]
fn an_offer_shows_a_code_that_works_and_revoke_ends_it() {
    let one = One::new();
    let untouched = one.laptop.untouched();
    let args = offer_args(&one.laptop);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let done = one.typed(&args, "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    let [code] = codes(&done)[..] else {
        panic!("{done:?}")
    };
    one.hidden.hide(code.into());
    let mode = |name: &str| {
        let file = fs::metadata(one.laptop.root().join(name)).unwrap();
        file.permissions().mode() & 0o777
    };
    assert_eq!(mode("offer.json"), 0o600);

    // As somebody types it.
    let paired = one.accept(&code.to_lowercase().parse().unwrap()).unwrap();
    let pairing = one.pairing().unwrap();
    assert_eq!(paired.enrolment.target.id, id());
    assert_eq!(pairing.id, paired.enrolment.pairing);
    assert_eq!(pairing.secret.as_ref(), paired.secret.as_ref());
    assert_eq!(pairing.products, paired.enrolment.products);
    assert_eq!(mode("pairing.json"), 0o600);
    assert!(stored_offer(&one.laptop).is_none());

    let revoke = |args: &[&str]| {
        let out = one.laptop.fleet(&[&["pair", "revoke"], args].concat());
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        out
    };
    let revoked: Revoked = decode(&revoke(&["--json"]).stdout).unwrap();
    assert!(revoked.pairing && !revoked.offer);
    assert_eq!(revoked.controller, Some(pairing.controller));
    let text = stdout(&revoke(&[]));
    assert_eq!(text, "This computer was not paired.\n");
    assert_eq!(one.laptop.untouched(), untouched);
}

#[test]
fn offering_needs_a_person_who_says_yes() {
    let one = One::new();
    let args = offer_args(&one.laptop);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    for answer in ["no\n", "y\n", "\n", "YES\n", "yes \n"] {
        let done = one.typed(&args, answer);
        assert_eq!(done.exit, Some(4), "{done:?}");
        assert!(codes(&done).is_empty(), "{done:?}");
        assert!(!one.laptop.root().exists());
    }
    let error = one.laptop.error(&args);
    assert_eq!(error, (ErrorCode::ApprovalRequired, Some(4)));

    // As JSON: everything except the code.
    let json = [&args[..], &["--json"]].concat();
    let done = one.typed(&json, "yes\n");
    let offered: Offered = decode(&done.stdout).unwrap();
    let stored = stored_offer(&one.laptop).unwrap();
    assert_eq!(offered.enrolment, stored.enrolment);
    assert_eq!(offered.expires_at_ms, stored.created_at_ms + OFFER_MS);
    let [code] = codes(&done)[..] else { panic!() };
    one.hidden.hide(code.into());
    assert_eq!(code, stored.code.shown());
    assert!(!contains(&done.stdout, code));

    // Paired now, and it says that a new offer replaces that.
    one.accept(&stored.code).unwrap();
    let done = one.typed(&args, "no\n");
    let name = one.pairing().unwrap().controller;
    let says = format!("It is paired with {name} now.");
    assert!(done.screen.contains(&says), "{done:?}");
}

#[test]
fn an_offer_is_only_about_folders_that_a_plan_can_use() {
    let one = One::new();
    let laptop = &one.laptop;
    fs::create_dir_all(laptop.root()).unwrap();
    chmod(&laptop.root(), 0o700);
    fs::write(laptop.path("file"), "").unwrap();
    std::os::unix::fs::symlink(laptop.path("skills"), laptop.path("link")).unwrap();
    std::os::unix::fs::symlink(laptop.path(""), laptop.path("around")).unwrap();
    let prepare = |folders: &[(&str, &str)]| {
        let path = |folder: &str| laptop.path(folder).to_str().unwrap().to_owned();
        let folders = folders.iter().map(|(n, f)| (n.parse().unwrap(), path(f)));
        let (target, owner) = (id(), "alice".parse().unwrap());
        let (folders, none) = (folders.collect(), Default::default());
        pair::prepare(&laptop.root(), &target, &owner, &folders, &none, &[])
    };
    let before = laptop.state();
    use ErrorCode::*;
    for (folders, code) in [
        (&[("codex", "missing")][..], MissingFile),
        (&[("codex", "file")], InvalidValue),
        (&[("codex", "link")], UnsafePath),
        (&[("codex", "private")], UnsafePath),
        (&[("codex", "private/fleet")], UnsafePath),
        (&[("codex", "skills"), ("other", "skills")], NameConflict),
        (
            &[("codex", "skills"), ("other", "around/skills")],
            NameConflict,
        ),
    ] {
        let error = prepare(folders).unwrap_err();
        assert_eq!(error.code, code, "{folders:?}: {error}");
    }
    // Stored is where it really is, so that nobody can lead it elsewhere later.
    let good = prepare(&[("codex", "around/skills")]).unwrap();
    let folder = good.products.values().next().unwrap();
    assert_eq!(folder, laptop.path("skills").to_str().unwrap());
    assert!(prepare(&[]).unwrap().products.is_empty());
    assert_eq!(laptop.state(), before);

    // It has one name and one owner, and those stay.
    one.offer();
    let as_other = |target: &str, owner: &str| {
        let (target, owner) = (target.parse().unwrap(), owner.parse().unwrap());
        let none = Default::default();
        let result = pair::prepare(&laptop.root(), &target, &owner, &none, &none, &[]);
        result.map_err(|e| e.code)
    };
    assert_eq!(as_other("tablet", "alice"), Err(WrongTarget));
    assert_eq!(as_other("laptop", "bob"), Err(ForeignOwner));
    let first = as_other("laptop", "alice").unwrap();
    assert_eq!(
        first.target,
        stored_offer(&one.laptop).unwrap().enrolment.target
    );
}

#[test]
fn an_offer_is_only_about_instruction_files_that_a_plan_can_place() {
    let one = One::new();
    let laptop = &one.laptop;
    fs::create_dir(laptop.path("home")).unwrap();
    std::os::unix::fs::symlink(laptop.path("home"), laptop.path("link")).unwrap();
    std::os::unix::fs::symlink(laptop.path(""), laptop.path("around")).unwrap();
    let prepare = |files: &[(&str, &str)]| {
        let path = |file: &str| laptop.path(file).to_str().unwrap().to_owned();
        let files = files.iter().map(|(n, f)| (n.parse().unwrap(), path(f)));
        let (target, owner, none) = (id(), "alice".parse().unwrap(), Default::default());
        pair::prepare(
            &laptop.root(),
            &target,
            &owner,
            &none,
            &files.collect(),
            &[],
        )
    };
    use ErrorCode::*;
    for (files, code) in [
        (&[("codex", "missing/AGENTS.md")][..], MissingFile),
        (&[("codex", "link/AGENTS.md")], UnsafePath),
        (&[("codex", "private/AGENTS.md")], UnsafePath),
        (&[("codex", "home/config.toml")], InvalidValue),
        (&[("codex", "home/agents.md")], InvalidValue),
        (&[("codex", "home")], InvalidValue),
        (
            &[
                ("codex", "home/AGENTS.md"),
                ("other", "around/home/AGENTS.md"),
            ],
            NameConflict,
        ),
    ] {
        let error = prepare(files).unwrap_err();
        assert_eq!(error.code, code, "{files:?}: {error}");
    }
    let good = prepare(&[
        ("claude", "home/CLAUDE.md"),
        ("codex", "around/home/AGENTS.md"),
    ]);
    let files: Vec<_> = good.unwrap().instructions.into_values().collect();
    let real = ["home/CLAUDE.md", "home/AGENTS.md"].map(|file| laptop.path(file));
    assert_eq!(files, real.each_ref().map(|file| file.to_str().unwrap()));
    assert!(!laptop.root().exists());

    let args = ["pair", "offer", "--target", "laptop", "--owner", "alice"];
    for wrong in ["codex", "=/x/AGENTS.md"] {
        let args = [&args[..], &["--instructions", wrong]].concat();
        let out = laptop.fleet(&args);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
    }
}

#[test]
fn a_wrong_code_is_counted_and_the_fifth_ends_the_offer() {
    let one = One::new();
    let wrong = Code::from_random([9; 16]);
    let offer = one.offer();
    let error = one.accept(&wrong).unwrap_err();
    assert_eq!(error.code, ErrorCode::NotPermitted);
    assert!(error.to_string().contains("that are left: 4"), "{error}");
    assert!(one.pairing().is_none());
    assert_eq!(stored_offer(&one.laptop).unwrap().tries_left, 4);
    // A mistake is no reason to begin again.
    one.accept(&offer.code).unwrap();

    let old = one.pairing().unwrap().id;
    let offer = one.offer();
    for left in [4, 3, 2, 1, 0] {
        let error = accepted(&one.laptop, &wrong).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotPermitted);
        let stored = stored_offer(&one.laptop).map_or(0, |offer| offer.tries_left);
        assert_eq!(stored, left);
    }
    let before = one.laptop.state();
    let error = accepted(&one.laptop, &offer.code).unwrap_err();
    assert_eq!(error.code, ErrorCode::NoOffer);
    assert_eq!(one.laptop.state(), before);
    assert_eq!(one.pairing().unwrap().id, old);
}

#[test]
fn a_code_works_once_and_only_while_the_offer_stands() {
    let one = One::new();
    let refused = |code: &Code, says: &str| {
        let before = one.laptop.state();
        let error = one.accept(code).unwrap_err();
        assert_eq!(error.code, ErrorCode::NoOffer, "{error}");
        assert!(error.to_string().contains(says), "{error}");
        assert_eq!(one.laptop.state(), before);
    };
    // Nothing was ever offered, and asking for it leaves no trace.
    refused(&Code::from_random([1; 16]), "nobody offers");
    assert!(!one.laptop.root().exists());

    let offer = one.offer();
    one.accept(&offer.code).unwrap();
    refused(&offer.code, "nobody offers");

    let at = |time: Millis| {
        let mut enrolment = one.offer().enrolment;
        enrolment.pairing = PairingId::from_random([2; 16]);
        let offer = pair::offer(&one.laptop.root(), enrolment, || time).unwrap();
        one.hidden.hide(offer.code.shown());
        offer
    };
    refused(&at(clock() - OFFER_MS).code, "has expired");
    // The clock was set back since. Otherwise this would work for an hour.
    refused(&at(clock() + 3_600_000).code, "clock was set back");

    // A new offer ends the one before it.
    let (first, second) = (one.offer(), one.offer());
    let error = one.accept(&first.code).unwrap_err();
    assert_eq!(error.code, ErrorCode::NotPermitted);
    let revoked = pair::revoke(&one.laptop.root()).unwrap();
    assert!(revoked.offer && revoked.pairing);
    refused(&second.code, "nobody offers");
}

/// A worker that this test talks to by itself.
struct Raw {
    child: Child,
    said: Vec<u8>,
}

impl Raw {
    fn new(world: &World) -> Self {
        let child = worker(world).spawn().unwrap();
        Self {
            child,
            said: Vec::new(),
        }
    }

    fn say(&mut self, bytes: &[u8]) -> Reply {
        self.child.stdin.as_mut().unwrap().write_all(bytes).unwrap();
        let answer = next(self.child.stdout.as_mut().unwrap());
        self.said.extend(&answer);
        answers(&answer).remove(0)
    }

    fn welcome(&mut self, hello: &[u8]) -> Welcome {
        match self.say(hello) {
            Reply::Welcome(welcome) => welcome,
            other => panic!("{other:?}"),
        }
    }

    fn end(mut self) -> Vec<u8> {
        drop(self.child.stdin.take());
        assert_eq!(self.child.wait().unwrap().code(), Some(0));
        self.said
    }
}

#[track_caller]
fn refuses(reply: Reply, code: ErrorCode) {
    let Reply::Error(e) = reply else {
        panic!("{reply:?}")
    };
    assert_eq!(e.code, code, "{e}");
}

fn observe() -> Vec<u8> {
    request(&Request::Observe)
}

/// The first request to pair, as a controller with this code makes it.
fn pairing(welcome: &Welcome, code: &Code, purpose: Purpose) -> Vec<u8> {
    let controller: TargetId = "lab".parse().unwrap();
    let nonce = Nonce::from_random([3; 32]);
    let agreement = Agreement {
        controller: controller.clone(),
        enrolment: None,
    };
    let exchange = Exchange {
        controller: nonce.clone(),
        target: welcome.nonce.clone(),
        agreed: digest(&agreement).unwrap(),
    };
    request(&Request::Pair {
        controller,
        nonce,
        proof: exchange.seal(code, purpose),
    })
}

/// Somebody recorded everything and says it again to either side.
#[test]
fn a_recorded_conversation_is_worth_nothing() {
    let one = One::new();
    let laptop = &one.laptop;

    // How they were paired.
    let offer = one.offer();
    let mut raw = Raw::new(laptop);
    let accept = pairing(&raw.welcome(&hello()), &offer.code, Purpose::Accept);
    let Reply::Paired { enrolment, proof } = raw.say(&accept) else {
        panic!()
    };
    let said = raw.end();
    let secret = one.pairing().unwrap().secret;

    // The worker: once without an offer, and once with one, where it is a wrong
    // code like any other.
    let before = laptop.state();
    let mut raw = Raw::new(laptop);
    raw.welcome(&hello());
    refuses(raw.say(&accept), ErrorCode::NoOffer);
    raw.end();
    assert_eq!(laptop.state(), before);
    let again = one.offer();
    let mut raw = Raw::new(laptop);
    raw.welcome(&hello());
    refuses(raw.say(&accept), ErrorCode::NotPermitted);
    raw.end();
    assert_eq!(stored_offer(&one.laptop).unwrap().tries_left, 4);

    // The controller, which has another nonce now.
    let (mut client, welcome) = Client::connect(&said[..], io::sink()).unwrap();
    let error = client.pair(&welcome, &"lab".parse().unwrap(), &offer.code);
    assert_eq!(error.unwrap_err().code, ErrorCode::NotPaired);
    drop(again);

    // A conversation of a pair.
    let known = Paired { enrolment, secret };
    let voice = Voice::new(&known, 1);
    let mut raw = Raw::new(laptop);
    let proved = voice.authenticate(&raw.welcome(&voice.hello()));
    assert_eq!(raw.say(&proved), Reply::Authenticated);
    assert!(matches!(raw.say(&observe()), Reply::Status(_)));
    let said = raw.end();

    let before = laptop.state();
    let mut raw = Raw::new(laptop);
    raw.welcome(&voice.hello());
    refuses(raw.say(&proved), ErrorCode::NotPaired);
    refuses(raw.say(&observe()), ErrorCode::NotPaired);
    raw.end();
    assert_eq!(laptop.state(), before);

    let mut asked = Vec::new();
    let error = Client::open(&said[..], &mut asked, &known).err().unwrap();
    assert_eq!(error.code, ErrorCode::NotPaired);
    assert!(error.to_string().contains("cannot prove"), "{error}");
    // It said hello, and nothing more to somebody who proved nothing.
    let length = 5 + u32::from_be_bytes(asked[1..5].try_into().unwrap()) as usize;
    assert_eq!(asked.len(), length);
    // The proof itself says nothing about who it is from.
    drop(proof);
}

#[test]
fn a_proof_is_for_one_purpose_and_one_direction() {
    let one = One::new();
    let laptop = &one.laptop;
    let offer = one.offer();
    use Purpose::*;
    for purpose in [Enrol, Share, Welcome, Authenticate] {
        let mut raw = Raw::new(laptop);
        let asked = pairing(&raw.welcome(&hello()), &offer.code, purpose);
        refuses(raw.say(&asked), ErrorCode::NotPermitted);
        raw.end();
    }
    let known = one.pair();
    let voice = Voice::new(&known, 1);
    let before = laptop.state();
    for purpose in [Accept, Enrol, Share, Welcome] {
        let mut raw = Raw::new(laptop);
        let welcome = raw.welcome(&voice.hello());
        let proof = voice.exchange(&welcome).seal(&known.secret, purpose);
        // The first thing to try is what the worker itself just said.
        let theirs = welcome.paired.unwrap().proof;
        assert_eq!(theirs == proof, purpose == Welcome);
        let asked = request(&Request::Authenticate { proof });
        refuses(raw.say(&asked), ErrorCode::NotPaired);
        raw.end();
    }
    assert_eq!(laptop.state(), before);
}

/// Says to a client what a worker with this secret would, except for one thing.
struct Impostor<'a> {
    known: &'a Paired,
    change: fn(&mut Welcome),
    purpose: Purpose,
    heard: Rc<RefCell<Vec<u8>>>,
    says: io::Cursor<Vec<u8>>,
}

impl Read for Impostor<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.says.get_ref().is_empty() {
            let heard = self.heard.borrow();
            let Request::Hello { session, .. } = decode(&heard[5..]).unwrap() else {
                panic!()
            };
            let mut voice = Voice::new(self.known, 0);
            voice.nonce = session.unwrap().nonce;
            let mut welcome = Welcome {
                protocol: fleet::contract::Version { major: 1, minor: 0 },
                program: PROGRAM.into(),
                platform: self.known.enrolment.platform.clone(),
                now_ms: 1000,
                nonce: Nonce::from_random([4; 32]),
                paired: None,
            };
            let proof = voice
                .exchange(&welcome)
                .seal(&self.known.secret, self.purpose);
            welcome.paired = Some(fleet::worker::Known {
                target: self.known.enrolment.target.clone(),
                proof,
            });
            (self.change)(&mut welcome);
            let mut says = reply(&Reply::Welcome(welcome));
            says.extend(reply(&Reply::Authenticated));
            self.says = io::Cursor::new(says);
        }
        self.says.read(buffer)
    }
}

#[test]
fn a_controller_notices_every_change_to_what_a_worker_proves() {
    let one = One::new();
    let known = one.pair();
    let open = |purpose, change: fn(&mut Welcome)| {
        let (_, output, heard) = scripted(&known, io::empty());
        let input = Impostor {
            known: &known,
            change,
            purpose,
            heard,
            says: io::Cursor::default(),
        };
        Client::open(input, output, &known).map(|_| ())
    };
    assert_eq!(open(Purpose::Welcome, |_| {}), Ok(()));
    for purpose in [
        Purpose::Accept,
        Purpose::Enrol,
        Purpose::Share,
        Purpose::Authenticate,
    ] {
        let error = open(purpose, |_| {}).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotPaired, "{purpose:?}");
    }
    let changes: [fn(&mut Welcome); 5] = [
        |w| w.now_ms += 1,
        |w| w.platform = "other".into(),
        |w| w.nonce = Nonce::from_random([5; 32]),
        |w| w.paired.as_mut().unwrap().target.id = "tablet".parse().unwrap(),
        |w| w.paired.as_mut().unwrap().target.instance = InstanceId::from_random([5; 16]),
    ];
    for (n, change) in changes.into_iter().enumerate() {
        let error = open(Purpose::Welcome, change).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotPaired, "{n}");
        assert!(error.to_string().contains("cannot prove"), "{n}: {error}");
    }
}

#[test]
fn each_step_works_once_and_in_its_own_place() {
    let one = One::new();
    let laptop = &one.laptop;
    let known = one.pair();
    let voice = Voice::new(&known, 1);
    let zero = "0".repeat(64).parse().unwrap();
    let nothing = request(&Request::Authenticate { proof: zero });
    use ErrorCode::*;

    // Before hello, and with nothing to prove.
    let mut raw = Raw::new(laptop);
    refuses(raw.say(&nothing), InvalidMessage);
    let welcome = raw.welcome(&hello());
    assert_eq!(welcome.paired, None);
    refuses(raw.say(&observe()), NotPaired);
    refuses(raw.say(&nothing), InvalidMessage);
    // That was the one attempt.
    let offer = one.offer();
    let accept = pairing(&welcome, &offer.code, Purpose::Accept);
    refuses(raw.say(&accept), InvalidMessage);
    raw.end();

    // A conversation about a pairing cannot make another one.
    let mut raw = Raw::new(laptop);
    let welcome = raw.welcome(&voice.hello());
    refuses(raw.say(&observe()), NotPaired);
    let accept = pairing(&welcome, &offer.code, Purpose::Accept);
    refuses(raw.say(&accept), InvalidMessage);
    refuses(raw.say(&voice.authenticate(&welcome)), InvalidMessage);
    refuses(raw.say(&observe()), NotPaired);
    raw.end();

    // The right proof after a wrong one is too late.
    let mut raw = Raw::new(laptop);
    let welcome = raw.welcome(&voice.hello());
    refuses(raw.say(&nothing), NotPaired);
    refuses(raw.say(&voice.authenticate(&welcome)), InvalidMessage);
    raw.end();

    // The same proof twice.
    let mut raw = Raw::new(laptop);
    let welcome = raw.welcome(&voice.hello());
    assert_eq!(raw.say(&voice.authenticate(&welcome)), Reply::Authenticated);
    refuses(raw.say(&voice.authenticate(&welcome)), InvalidMessage);
    refuses(raw.say(&observe()), NotPaired);
    raw.end();

    // The right code after a wrong one, in the same conversation.
    let mut raw = Raw::new(laptop);
    let welcome = raw.welcome(&hello());
    let wrong = pairing(&welcome, &Code::from_random([8; 16]), Purpose::Accept);
    refuses(raw.say(&wrong), NotPermitted);
    let accept = pairing(&welcome, &offer.code, Purpose::Accept);
    refuses(raw.say(&accept), InvalidMessage);
    raw.end();
    assert_eq!(stored_offer(&one.laptop).unwrap().tries_left, 4);
    assert_eq!(one.pairing().unwrap().id, known.enrolment.pairing);

    // Being paired does not count as having proved it.
    let mut raw = Raw::new(laptop);
    let accept = pairing(&raw.welcome(&hello()), &offer.code, Purpose::Accept);
    assert!(matches!(raw.say(&accept), Reply::Paired { .. }));
    refuses(raw.say(&observe()), NotPaired);
    refuses(raw.say(&accept), InvalidMessage);
    raw.end();
}

#[test]
fn taking_a_pairing_back_ends_what_is_going_on() {
    let one = One::new();
    let known = one.pair();
    let voice = Voice::new(&known, 1);
    for replace in [false, true] {
        let known = one.pair();
        let voice = Voice {
            paired: &known,
            nonce: voice.nonce.clone(),
        };
        let mut raw = Raw::new(&one.laptop);
        let welcome = raw.welcome(&voice.hello());
        assert_eq!(raw.say(&voice.authenticate(&welcome)), Reply::Authenticated);
        assert!(matches!(raw.say(&observe()), Reply::Status(_)));
        match replace {
            false => drop(pair::revoke(&one.laptop.root()).unwrap()),
            true => drop(one.pair()),
        }
        refuses(raw.say(&observe()), ErrorCode::NotPaired);
        raw.end();
    }
}

/// The answer to a question from before does not go out either. And the next
/// question is not even worked on.
#[test]
fn an_answer_is_not_sent_if_the_pairing_ends_during_the_work() {
    for replace in [false, true] {
        let one = One::new();
        let known = one.pair();
        let count = Cell::new(0);
        let measure = || {
            count.set(count.get() + 1);
            match replace {
                false => drop(pair::revoke(&one.laptop.root()).unwrap()),
                true => drop(one.pair()),
            }
            let nothing = || Err(Error::new(ErrorCode::Internal, "no sensor"));
            Attempt {
                at_ms: clock(),
                cpu: BasisPoints::try_from(1234),
                memory: nothing(),
                disk: nothing(),
            }
        };
        let asked = [observe(), observe()].concat();
        let (input, output, given) = scripted(&known, &asked[..]);
        serve(input, output, &here(&one.laptop.root()), measure).unwrap();
        let mut replies = answers(&given.take());
        assert_eq!(replies.len(), 4);
        refuses(replies.remove(3), ErrorCode::NotPaired);
        refuses(replies.remove(2), ErrorCode::NotPaired);
        assert_eq!(count.get(), 1);
    }
}

/// Two people, or one person twice. This computer still gets one random ID, and
/// both offers name that one.
#[test]
fn two_first_offers_are_about_the_same_installation() {
    let one = One::new();
    let root = one.laptop.root();
    let prepare = || {
        let (target, owner) = (id(), "alice".parse().unwrap());
        let none = Default::default();
        pair::prepare(&root, &target, &owner, &none, &none, &[]).unwrap()
    };
    let both = [prepare(), prepare()];
    assert_ne!(both[0].target, both[1].target);
    let offers = both.map(|enrolment| {
        let offer = pair::offer(&root, enrolment, clock).unwrap();
        one.hidden.hide(offer.code.shown());
        offer
    });
    let known = one.accept(&offers[1].code).unwrap();
    assert_eq!(offers[0].enrolment.target, offers[1].enrolment.target);
    let mut child = worker(&one.laptop).spawn().unwrap();
    let (output, input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    assert!(Client::open(output, input, &known).is_ok());
    child.wait().unwrap();
}

/// Whoever comes with the right ID gets nothing from a pairing that is not for
/// this user, or not on this installation.
#[test]
fn a_pairing_is_for_one_user_and_one_installation() {
    let one = One::new();
    let known = one.pair();
    let voice = Voice::new(&known, 1);
    let (pairing, identity) = ("pairing.json", "identity.json");
    let file = |name: &str| one.laptop.root().join(name);
    let say_hello = || {
        let before = one.laptop.state();
        let mut raw = Raw::new(&one.laptop);
        let reply = raw.say(&voice.hello());
        raw.end();
        assert_eq!(one.laptop.state(), before);
        reply
    };
    edit::<Pairing>(&file(pairing), |pairing| pairing.uid += 1);
    refuses(say_hello(), ErrorCode::NotPermitted);
    edit::<Pairing>(&file(pairing), |pairing| pairing.uid -= 1);

    let open = || {
        let mut child = worker(&one.laptop).spawn().unwrap();
        let (output, input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let result = Client::open(output, input, &known).map(|_| ());
        child.wait().unwrap();
        result.map_err(|e| e.code)
    };
    assert_eq!(open(), Ok(()));
    let own = fs::read(file(identity)).unwrap();
    edit::<Identity>(&file(identity), |i| {
        i.instance = InstanceId::from_random([1; 16]);
    });
    assert_eq!(open(), Err(ErrorCode::WrongTarget));
    fs::remove_file(file(identity)).unwrap();
    assert_eq!(open(), Err(ErrorCode::NotPaired));
    fs::write(file(identity), own).unwrap();
    edit::<Pairing>(&file(pairing), |p| p.id = PairingId::from_random([1; 16]));
    assert_eq!(open(), Err(ErrorCode::NotPaired));
}

#[test]
fn a_damaged_file_is_named_and_revoke_removes_it() {
    let one = One::new();
    let known = one.pair();
    let offer = one.offer();
    let root = one.laptop.root();
    for contents in ["", "{}", "{\"secret\":\"x\"}"] {
        fs::write(root.join("offer.json"), contents).unwrap();
        fs::write(root.join("pairing.json"), contents).unwrap();
        let error = accepted(&one.laptop, &offer.code).unwrap_err();
        assert!(error.to_string().contains("offer.json"), "{error}");
        let voice = Voice::new(&known, 1);
        let mut raw = Raw::new(&one.laptop);
        let Reply::Error(error) = raw.say(&voice.hello()) else {
            panic!()
        };
        assert!(error.to_string().contains("pairing.json"), "{error}");
        raw.end();
        let revoked = pair::revoke(&root).unwrap();
        assert!(revoked.offer && revoked.pairing && revoked.controller.is_none());
        assert!(!root.join("offer.json").exists() && !root.join("pairing.json").exists());
    }
}

#[test]
fn two_that_come_with_the_same_code_do_not_both_get_in() {
    let one = One::new();
    for _ in 0..10 {
        let offer = one.offer();
        let start = Barrier::new(4);
        let results: Vec<_> = thread::scope(|threads| {
            let one = || {
                start.wait();
                one.accept(&offer.code)
            };
            let all = [0; 4].map(|_| threads.spawn(one));
            all.map(|one| one.join().unwrap()).into()
        });
        let (good, bad): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
        let [Ok(paired)] = &good[..] else {
            panic!("{good:?}")
        };
        assert!(
            bad.iter()
                .all(|e| e.as_ref().unwrap_err().code == ErrorCode::NoOffer)
        );
        // The one that got in is the one that the target knows.
        let pairing = one.pairing().unwrap();
        assert_eq!(pairing.secret.as_ref(), paired.secret.as_ref());
    }
}

#[cfg(feature = "crash-test")]
mod crash_test {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use super::*;

    /// Each attempt gets the number of the step at which to stop, and says
    /// whether it came that far.
    fn at_every_step(least: usize, attempt: impl Fn(&One, usize) -> bool) {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let count = (1..).take_while(|step| attempt(&One::new(), *step)).count();
        assert!(count >= least, "stopped only {count} times");
    }

    fn ids(one: &One) -> (Option<PairingId>, Option<PairingId>) {
        let offered = stored_offer(&one.laptop).map(|offer| offer.enrolment.pairing);
        (offered, one.pairing().map(|pairing| pairing.id))
    }

    /// Whatever happened before: a new offer, and then it works.
    fn recovers(one: &One) {
        let paired = one.pair();
        assert_eq!(ids(one), (None, Some(paired.enrolment.pairing)));
    }

    #[test]
    fn a_killed_offer_is_there_or_not() {
        at_every_step(14, |one, step| {
            let args = offer_args(&one.laptop);
            let args: Vec<_> = args.iter().map(String::as_str).collect();
            let mut command = one.laptop.command(&args);
            command.env("FLEET_CRASH_AT", step.to_string());
            let terminal = Terminal::open(command, Some("yes\n"), Stdio::piped());
            let done = terminal.end();
            let stored = stored_offer(&one.laptop);
            if done.signal != Some(9) {
                assert_eq!(done.exit, Some(0), "{done:?}");
                assert_eq!(codes(&done), [stored.unwrap().code.shown()]);
                return false;
            }
            // Nobody saw the code, so nobody can use what is there.
            assert!(codes(&done).is_empty(), "{done:?}");
            assert_eq!(one.pairing().map(|p| p.id), None);
            recovers(one);
            true
        });
    }

    /// A worker that stops at this step.
    fn accept_until(one: &One, code: &Code, variable: &str, step: usize) -> Result<Paired, Error> {
        let mut command = worker(&one.laptop);
        command.env(variable, step.to_string());
        let mut child = command.spawn().unwrap();
        let (output, input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let (mut client, welcome) = Client::connect(output, input).unwrap();
        let result = client.pair(&welcome, &"lab".parse().unwrap(), code);
        drop(client);
        child.wait().unwrap();
        result
    }

    #[test]
    fn a_target_that_is_killed_never_takes_a_code_twice() {
        for variable in ["FLEET_CRASH_AT", "FLEET_FAIL_AT"] {
            let least = if variable == "FLEET_CRASH_AT" { 9 } else { 3 };
            at_every_step(least, |one, step| {
                let old = one.pair().enrolment.pairing;
                let offer = one.offer();
                let new = offer.enrolment.pairing.clone();
                let Err(error) = accept_until(one, &offer.code, variable, step) else {
                    return false;
                };
                let expected = match variable {
                    "FLEET_CRASH_AT" => ErrorCode::OutcomeUnknown,
                    _ if error.code == ErrorCode::Internal => ErrorCode::Internal,
                    _ => ErrorCode::NotDurable,
                };
                assert_eq!(error.code, expected, "{error}");
                let now = ids(one);
                let possible = [
                    (Some(new.clone()), Some(old.clone())),
                    (None, Some(old)),
                    (None, Some(new.clone())),
                ];
                assert!(possible.contains(&now), "{now:?}");
                assert_eq!(one.accept(&offer.code).is_ok(), now.0.is_some());
                recovers(one);
                true
            });
        }
    }

    /// Lets a worker stop at this step while it handles the code, does `other`
    /// next to it, and lets the worker go on. `other` gets some time to finish
    /// first, and may have to wait. `None` if the worker did not come that far.
    fn meanwhile<T: Send>(
        one: &One,
        code: &Code,
        step: usize,
        other: impl FnOnce() -> T + Send,
    ) -> Option<T> {
        let mut command = worker(&one.laptop);
        command.env("FLEET_PAUSE_AT", step.to_string());
        let mut child = command.spawn().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        input.write_all(&hello()).unwrap();
        let Reply::Welcome(welcome) = answers(&next(&mut output)).remove(0) else {
            panic!()
        };
        let asked = pairing(&welcome, code, Purpose::Accept);
        input.write_all(&asked).unwrap();
        // It pauses or it answers. Whatever comes first.
        let (tell, first) = channel();
        let tell_pause = tell.clone();
        let errors = BufReader::new(child.stderr.take().unwrap());
        let pauses = thread::spawn(move || {
            for line in errors.lines() {
                assert!(line.unwrap().starts_with("paused at: "));
                let _ = tell_pause.send(true);
            }
        });
        let answer = thread::spawn(move || {
            next(&mut output);
            let _ = tell.send(false);
        });
        let paused = first.recv_timeout(Duration::from_secs(30)).unwrap();
        let result = paused.then(|| {
            thread::scope(|threads| {
                let other = threads.spawn(other);
                let started = Instant::now();
                while !other.is_finished() && started.elapsed() < Duration::from_millis(200) {
                    thread::sleep(Duration::from_millis(2));
                }
                input.write_all(b"\n").unwrap();
                other.join().unwrap()
            })
        });
        answer.join().unwrap();
        drop(input);
        child.wait().unwrap();
        pauses.join().unwrap();
        result
    }

    /// Revoke has the last word, wherever the other one is.
    #[test]
    fn nobody_gets_in_after_a_revoke_that_is_done() {
        at_every_step(9, |one, step| {
            let offer = one.offer();
            let revoke = || pair::revoke(&one.laptop.root()).unwrap();
            let done = meanwhile(one, &offer.code, step, revoke).is_some();
            assert!(!done || ids(one) == (None, None), "{step}");
            done
        });
    }

    /// Counting a wrong code writes the offer again, but never an older one.
    #[test]
    fn a_new_offer_is_not_replaced_by_the_one_before_it() {
        let wrong = Code::from_random([9; 16]);
        at_every_step(5, |one, step| {
            let old = one.offer();
            let Some(new) = meanwhile(one, &wrong, step, || one.offer()) else {
                return false;
            };
            assert_ne!(old.enrolment.pairing, new.enrolment.pairing);
            assert_eq!(ids(one).0, Some(new.enrolment.pairing), "{step}");
            one.accept(&new.code).unwrap();
            true
        });
    }

    #[test]
    fn a_wrong_code_is_counted_before_anybody_hears_that_it_is_wrong() {
        let wrong = Code::from_random([9; 16]);
        at_every_step(5, |one, step| {
            let offer = one.offer();
            let error = accept_until(one, &wrong, "FLEET_CRASH_AT", step).unwrap_err();
            let left = stored_offer(&one.laptop).unwrap().tries_left;
            if error.code == ErrorCode::NotPermitted {
                assert_eq!(left, 4);
                return false;
            }
            assert_eq!(error.code, ErrorCode::OutcomeUnknown);
            assert!(left == 4 || left == 5);
            one.accept(&offer.code).unwrap();
            true
        });
        // And the last one: the offer is gone before the answer comes.
        at_every_step(3, |one, step| {
            one.offer();
            let path = one.laptop.root().join("offer.json");
            edit::<Offer>(&path, |offer| offer.tries_left = 1);
            let error = accept_until(one, &wrong, "FLEET_CRASH_AT", step).unwrap_err();
            let told = error.code == ErrorCode::NotPermitted;
            assert!(!told || !path.exists());
            !told
        });
    }

    #[test]
    fn a_killed_revoke_can_be_done_again() {
        at_every_step(6, |one, step| {
            one.pair();
            one.offer();
            let mut command = one.laptop.command(&["pair", "revoke"]);
            command.env("FLEET_CRASH_AT", step.to_string());
            let killed = !command.output().unwrap().status.success();
            let now = ids(one);
            // Never an offer without the pairing: it could become a new one.
            assert!(now.0.is_none() || now.1.is_some(), "{now:?}");
            assert!(killed || now == (None, None));
            pair::revoke(&one.laptop.root()).unwrap();
            assert_eq!(ids(one), (None, None));
            recovers(one);
            killed
        });
    }
}

/// What the controller sends to the hidden command, and what comes back.
fn invited(one: &One, line: &[u8]) -> Output {
    let mut command = one.laptop.command(&["pair", "invite", "--json"]);
    command.stdin(std::process::Stdio::piped());
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    let mut child = command.spawn().unwrap();
    // It stays open, as over `ssh`.
    let mut input = child.stdin.take().unwrap();
    input.write_all(&[line, b"\n"].concat()).unwrap();
    let out = child.wait_with_output().unwrap();
    one.hidden.print(stderr(&out));
    out
}

/// As `laptop` is at this moment.
fn machine(one: &One) -> Machine {
    let bytes = fs::read(one.laptop.root().join("identity.json")).ok();
    let identity = bytes.map(|bytes| decode::<Identity>(&bytes).unwrap());
    Machine {
        installation: identity.map(|identity| identity.instance),
        boot: fleet::measure::about::boot().unwrap(),
    }
}

fn invitation(one: &One) -> Invitation {
    let path = |below: &str| one.laptop.path(below).to_str().unwrap().to_owned();
    let codex = "codex".parse::<ProductId>().unwrap();
    Invitation {
        machine: machine(one),
        target: id(),
        owner: "alice".parse().unwrap(),
        products: [(codex.clone(), path("private/.agents/skills"))].into(),
        instructions: [(codex, path("private/.codex/AGENTS.md"))].into(),
        changes: Change::ALL.to_vec(),
        replaces: Present::Nothing,
    }
}

/// Who is logged in already can get an offer without a person here, and only for what
/// was here when somebody said yes.
#[test]
fn a_controller_that_is_logged_in_asks_for_an_offer_itself() {
    let one = One::new();
    let wanted = invitation(&one);
    fs::create_dir(one.laptop.path("private/.codex")).unwrap();
    let out = invited(&one, &encode(&wanted).unwrap());
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(stderr(&out), "");
    let answer: Invited = decode(&out.stdout).unwrap();
    one.hidden.hide(answer.code.shown());
    assert_eq!(answer.enrolment.products, wanted.products);
    assert_eq!(answer.enrolment.instructions, wanted.instructions);
    assert_eq!(answer.enrolment.changes, Change::ALL);
    let folder = one.laptop.path("private/.agents/skills");
    assert_eq!(names(&folder), [""; 0]);
    let first = one.accept(&answer.code).unwrap().enrolment.pairing;

    // Now there is a pairing, which this controller has to know about.
    let before = one.laptop.state();
    let other = PairingId::from_random([1; 16]);
    for replaces in [Present::Nothing, Present::Damaged, Present::Pairing(other)] {
        let mut wanted = invitation(&one);
        wanted.replaces = replaces;
        wanted.products.insert(
            "other".parse().unwrap(),
            one.laptop.path("private/more").to_str().unwrap().into(),
        );
        let out = invited(&one, &encode(&wanted).unwrap());
        assert_eq!(out.status.code(), Some(5), "{out:?}");
        // The controller can be a Fleet that knows no `action`, and would not read it.
        let Failure { error, action } = decode(&out.stdout).unwrap();
        assert_eq!((error.code, action), (ErrorCode::Busy, None));
        assert_eq!(one.laptop.state(), before);
        assert!(!one.laptop.path("private/more").exists());
    }
    // Another computer with the same name, a copy of its disk, and one that started again.
    let here = machine(&one);
    let number = InstanceId::from_random([1; 16]);
    let more = one.laptop.path("private/more");
    let known = Present::Pairing(first.clone());
    for (installation, boot, replaces, code) in [
        (Some(number), &*here.boot, &known, ErrorCode::WrongTarget),
        (
            here.installation.clone(),
            "another",
            &known,
            ErrorCode::WrongTarget,
        ),
        (None, "another", &known, ErrorCode::WrongTarget),
        // The same one, and somebody paired it for the first time since then.
        (None, &here.boot, &Present::Nothing, ErrorCode::Busy),
    ] {
        let mut wanted = invitation(&one);
        wanted.replaces = replaces.clone();
        let folder = more.to_str().unwrap().to_owned();
        wanted.products.insert("other".parse().unwrap(), folder);
        wanted.machine = Machine {
            installation,
            boot: boot.to_owned(),
        };
        let out = invited(&one, &encode(&wanted).unwrap());
        let error = decode::<Failure>(&out.stdout).unwrap().error;
        assert_eq!(error.code, code, "{error}");
        assert_eq!(one.laptop.state(), before);
        assert!(!more.exists());
    }
    // It works until the new one does.
    let mut wanted = invitation(&one);
    wanted.replaces = Present::Pairing(first.clone());
    let out = invited(&one, &encode(&wanted).unwrap());
    let answer: Invited = decode(&out.stdout).unwrap();
    one.hidden.hide(answer.code.shown());
    assert_eq!(one.pairing().unwrap().id, first);
    let second = one.accept(&answer.code).unwrap().enrolment.pairing;
    assert_eq!(one.pairing().unwrap().id, second);

    // A damaged one lets nobody in. Only who does not know that something is there is told.
    fs::write(one.laptop.root().join("pairing.json"), "{}").unwrap();
    for replaces in [Present::Pairing(second), Present::Damaged] {
        wanted.replaces = replaces;
        let out = invited(&one, &encode(&wanted).unwrap());
        let answer: Invited = decode(&out.stdout).unwrap();
        one.hidden.hide(answer.code.shown());
    }
    let out = invited(&one, &encode(&invitation(&one)).unwrap());
    assert_eq!(
        decode::<Failure>(&out.stdout).unwrap().error.code,
        ErrorCode::Busy
    );

    // Without `--json` there is an offer, but nobody sees its code.
    let mut command = one.laptop.command(&["pair", "invite"]);
    let input = one.laptop.path("invitation");
    fs::write(&input, encode(&wanted).unwrap()).unwrap();
    command.stdin(fs::File::open(&input).unwrap());
    let out = command.output().unwrap();
    one.hidden
        .hide(stored_offer(&one.laptop).unwrap().code.shown());
    one.hidden.print(stdout(&out) + &stderr(&out));
    assert!(stdout(&out).starts_with("The offer is stored."), "{out:?}");
}

/// A key can be limited to `fleet worker`. Whoever has that key gets no other rights
/// with it than those that a person gave.
#[test]
fn a_worker_gives_nobody_an_offer() {
    let one = One::new();
    let wanted = String::from_utf8(encode(&invitation(&one)).unwrap()).unwrap();
    let data = wanted.split_once("\"data\":").unwrap().1;
    let data = data.split_once(",\"schema\"").unwrap().0;
    let as_request = |name: &str| {
        format!(
            "{{\"data\":{{\"{name}\":{data}}},\"schema\":\"fleet.request\",\
             \"version\":{{\"major\":1,\"minor\":2}}}}"
        )
    };
    let paired = one.pair();
    let before = one.laptop.state();
    for line in [
        wanted.clone(),
        as_request("invite"),
        as_request("invitation"),
    ] {
        // From somebody unknown, and from the controller that is paired.
        for known in [false, true] {
            let mut child = worker(&one.laptop).spawn().unwrap();
            let mut input = child.stdin.take().unwrap();
            let mut output = child.stdout.take().unwrap();
            match known {
                true => drop(opened(&mut input, &mut output, &paired)),
                false => {
                    input.write_all(&hello()).unwrap();
                    next(&mut output);
                }
            }
            input.write_all(&frame(b'J', line.as_bytes())).unwrap();
            let answer = next(&mut output);
            assert!(matches!(&answers(&answer)[..], [Reply::Error(_)]));
            drop(input);
            child.wait().unwrap();
        }
    }
    assert_eq!(one.laptop.state(), before);
}
