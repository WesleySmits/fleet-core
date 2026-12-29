//! Two computers that get to know each other and then talk, over the real `ssh`
//! and `sshd`.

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
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use fleet::contract::{decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::failure::Failure;
use fleet::measure::clock;
use fleet::model::*;
use fleet::overview::Overview;
use fleet::pair::Revoked;
use fleet::plan::{Ask, Outcome};
use fleet::remote;
use fleet::status::{self, Status};
use route::*;
use talk::*;
use terminal::{Done, Terminal, contains};
use world::*;

/// What a script of the route starts. A normal run of the tests has no job.
#[test]
fn other_process() {
    perform();
}

fn offer_in_terminal(two: &Two, answer: &str) -> Done {
    let args = offer_args(&two.laptop);
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    two.typed(&two.laptop, &args, answer)
}

const ACCEPT: [&str; 4] = ["pair", "accept", "laptop", "--json"];
const STATUS: [&str; 3] = ["status", "--target", "laptop"];
const REFRESH: [&str; 5] = ["status", "--target", "laptop", "--refresh", "--json"];

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn measured_at(status: &Status) -> Option<Millis> {
    Some(status.cpu.reading.last_good.as_ref()?.measured_at_ms)
}

#[test]
fn two_computers_pair_once_and_then_one_tells_the_other_how_it_is() {
    let two = Two::new();
    let untouched = (two.laptop.untouched(), two.desk.untouched(), two.settings());

    let done = offer_in_terminal(&two, "yes\n");
    assert_eq!(done.exit, Some(0), "{done:?}");
    for part in [
        "alice",
        "in exactly these folders",
        two.laptop.path("skills").to_str().unwrap(),
        "fleet pair revoke",
        "fleet pair accept laptop",
        "10 minutes",
    ] {
        assert!(done.screen.contains(part), "{part}: {}", done.screen);
    }
    let [code] = codes(&done)[..] else {
        panic!("{done:?}")
    };
    two.hide(code.into());
    let offer = two.laptop.root().join("offer.json");
    assert_eq!(mode(&offer), 0o600);

    // As somebody types it: in lowercase, and with a mistake that is put right.
    let typed = format!("{}x\u{7f}\n", code.to_lowercase());
    let asked = clock();
    let done = two.typed(&two.desk, &ACCEPT, &typed);
    assert_eq!(done.exit, Some(0), "{done:?}");
    assert!(!done.screen.contains(&code.to_lowercase()), "{done:?}");
    let enrolment: Enrolment = decode(&done.stdout).unwrap();
    assert_eq!(enrolment.target.id, id());

    // Both keep the same, and only for their own user.
    let (known, pairing) = (two.paired().unwrap(), two.pairing().unwrap());
    assert_eq!(known.enrolment, enrolment);
    assert_eq!(known.secret.as_ref(), pairing.secret.as_ref());
    assert_eq!(pairing.id, enrolment.pairing);
    assert_eq!(pairing.products, enrolment.products);
    assert_eq!(mode(&two.laptop.root().join("pairing.json")), 0o600);
    assert_eq!(mode(&two.desk.root().join("paired/laptop.json")), 0o600);
    assert!(!offer.exists());

    let out = two.fleet(&two.desk, &STATUS);
    assert!(stdout(&out).contains("fleet status --target laptop --refresh"));
    let out = two.fleet(&two.desk, &REFRESH);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let first: Status = decode(&out.stdout).unwrap();
    assert!(!first.has_failure() && !first.is_empty());
    let at = measured_at(&first).unwrap();
    assert!(asked < at && at <= first.now_ms);

    // Without a connection: there is no way to get one.
    fs::rename(two.ssh("proxy"), two.ssh("away")).unwrap();
    let before = two.desk.state();
    let out = two.fleet(&two.desk, &[&STATUS[..], &["--json"]].concat());
    assert_eq!(out.status.code(), Some(0));
    let stored: Status = decode(&out.stdout).unwrap();
    assert_eq!(stored.cpu.reading, first.cpu.reading);
    assert_eq!(stored.disk.reading, first.disk.reading);
    let text = stdout(&two.fleet(&two.desk, &STATUS));
    assert!(text.starts_with("Target: laptop\nCPU: "), "{text}");
    assert_eq!(two.desk.state(), before);
    // The controller itself was never measured.
    assert!(stdout(&two.fleet(&two.desk, &["status"])).contains("Nothing was measured"));

    // The last answer stays, with its own time, and it says that it is old.
    let out = two.fleet(&two.desk, &REFRESH);
    assert_eq!(out.status.code(), Some(1));
    let old: Status = decode(&out.stdout).unwrap();
    assert_eq!(measured_at(&old), Some(at));
    let failure = old.cpu.reading.failure.unwrap().error;
    assert_eq!(failure.code, ErrorCode::NotReachable);
    assert!(
        failure.to_string().contains("no connection with desk"),
        "{failure}"
    );
    let text = stdout(&two.fleet(&two.desk, &STATUS));
    assert!(text.contains("This value is old."), "{text}");
    fs::rename(two.ssh("away"), two.ssh("proxy")).unwrap();

    let out = two.fleet(&two.laptop, &["pair", "revoke", "--json"]);
    let revoked: Revoked = decode(&out.stdout).unwrap();
    assert!(revoked.pairing && !revoked.offer);
    assert_eq!(revoked.controller, Some(pairing.controller));
    let failure = two.failure();
    assert_eq!(failure.code, ErrorCode::NotPaired);
    assert!(
        failure.to_string().contains("pair accept laptop"),
        "{failure}"
    );
    assert_eq!(measured_at(&two.refresh().unwrap()), Some(at));
    let text = stdout(&two.fleet(&two.laptop, &["pair", "revoke"]));
    assert_eq!(text, "This computer was not paired.\n");

    let now = (two.laptop.untouched(), two.desk.untouched(), two.settings());
    assert_eq!(now, untouched);
}

/// Neither pairing nor asking changes anything then, on either side.
#[test]
fn ssh_decides_who_is_there_and_who_may_come_in() {
    let two = Two::new();
    let known = two.pair();
    let config = fs::read_to_string(two.ssh("config")).unwrap();
    let own = "/user\n";
    let as_other = config.replace(own, "/other-user\n");
    let as_nobody = config.lines().map(|line| match line.starts_with("User ") {
        true => "User nobody\n".into(),
        false => format!("{line}\n"),
    });
    let as_nobody: String = as_nobody.collect();
    // It depends on the system how `sshd` turns away a user it cannot become.
    let nobody = "closed by remote host";
    for (known, config, says) in [
        (None, &config, "Host key verification failed"),
        (Some("other-host"), &config, "Host key verification failed"),
        (Some("host"), &as_other, "Permission denied"),
        (Some("host"), &as_nobody, nobody),
    ] {
        match known {
            None => fs::write(two.ssh("known"), "").unwrap(),
            Some(key) => two.know(key),
        }
        fs::write(two.ssh("config"), config).unwrap();
        let offer = two.offer();
        let before = two.both();
        let error = two.accept(&offer.code).unwrap_err();
        for error in [error, two.failure()] {
            assert_eq!(error.code, ErrorCode::NotReachable, "{says}: {error}");
            let text = error.to_string();
            let denied = says == nobody && text.contains("Permission denied");
            assert!(text.contains(says) || denied, "{text}");
            assert!(text.contains("no connection with desk"), "{text}");
        }
        assert_eq!(two.both(), before, "{says}");
    }
    // The pairing from before still works, and so does the offer.
    two.know("host");
    fs::write(two.ssh("config"), config).unwrap();
    assert!(!two.refresh().unwrap().has_failure());
    assert_eq!(two.paired().unwrap().enrolment, known.enrolment);
}

#[test]
fn only_the_two_that_were_paired_talk() {
    let two = Two::new();
    // This controller was never paired.
    let error = two.refresh().unwrap_err();
    assert_eq!(error.code, ErrorCode::NotPaired);
    assert!(!two.desk.root().exists() && !two.laptop.root().exists());

    let known = two.pair();
    let pairing = two.laptop.root().join("pairing.json");
    let identity = two.laptop.root().join("identity.json");
    let paired = two.desk.root().join("paired/laptop.json");
    let refused = |code: ErrorCode, hint: &str| {
        let before = two.both();
        let error = two.failure();
        assert_eq!(error.code, code, "{error}");
        assert!(error.to_string().contains(hint), "{error}");
        assert_eq!(two.both(), before);
    };
    let (good, own) = (fs::read(&pairing).unwrap(), fs::read(&identity).unwrap());

    edit::<Pairing>(&pairing, |pairing| pairing.uid += 1);
    refused(ErrorCode::NotPermitted, "another user");

    // It knows the ID of the pairing, but not the secret.
    edit::<Pairing>(&pairing, |pairing| {
        pairing.uid -= 1;
        pairing.secret = "1".repeat(64).try_into().unwrap();
    });
    refused(ErrorCode::NotPaired, "cannot prove");

    edit::<Pairing>(&pairing, |p| p.id = PairingId::from_random([1; 16]));
    refused(ErrorCode::NotPaired, "does not know this pairing");

    fs::write(&pairing, "{").unwrap();
    refused(ErrorCode::InvalidMessage, "fleet pair revoke");
    fs::remove_file(&pairing).unwrap();
    refused(ErrorCode::NotPaired, "does not know this pairing");
    fs::write(&pairing, &good).unwrap();

    // The same secret on another installation, such as a copy of the disk.
    edit::<Identity>(&identity, |i| i.instance = InstanceId::from_random([1; 16]));
    refused(ErrorCode::WrongTarget, "another installation");
    edit::<Identity>(&identity, |i| i.target = "tablet".parse().unwrap());
    refused(ErrorCode::WrongTarget, "another installation");
    fs::remove_file(&identity).unwrap();
    refused(ErrorCode::NotPaired, "does not know this pairing");
    fs::write(&identity, own).unwrap();

    // Another controller that got to know everything but the secret.
    edit::<Paired>(&paired, |p| p.secret = "2".repeat(64).try_into().unwrap());
    refused(ErrorCode::NotPaired, "cannot prove");
    fs::write(&paired, "{").unwrap();
    let error = two.refresh().unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidMessage);
    assert!(error.to_string().contains("pair accept laptop"), "{error}");
    fs::write(&paired, encode(&known).unwrap()).unwrap();
    assert!(!two.refresh().unwrap().has_failure());
}

#[test]
fn the_other_computer_has_to_be_what_the_configuration_says() {
    let two = Two::new();
    let skills = two.laptop.path("skills").to_str().unwrap().to_owned();
    let other = match fleet::version::platform() {
        "macos-arm64" => "linux-x86_64",
        _ => "macos-arm64",
    };
    let platform = (fleet::version::platform(), other);
    use ErrorCode::*;
    for (n, ((from, to), code, says)) in [
        (
            ("owner = \"alice\"", "owner = \"bob\""),
            ForeignOwner,
            "bob",
        ),
        (platform, WrongTarget, other),
        ((".codex]", ".claude]"), NotPermitted, "codex is nothing"),
        ((&*skills, "/elsewhere"), NotPermitted, "/elsewhere"),
    ]
    .into_iter()
    .enumerate()
    {
        two.configure(&[]);
        let offer = two.offer();
        two.configure(&[(from, to)]);
        let before = two.desk.state();
        let error = two.accept(&offer.code).unwrap_err();
        assert_eq!(error.code, code, "{error}");
        let text = error.to_string();
        assert!(
            text.contains(says) && text.contains("Nothing was stored here"),
            "{text}"
        );
        assert!(text.contains("Make a new offer there"), "{text}");
        assert_eq!(two.desk.state(), before);
        // What the message says about the other side is true.
        assert!(two.pairing().is_some(), "{n}");
        assert!(!two.laptop.root().join("offer.json").exists());
    }

    // Another name than the target has.
    two.configure(&[("targets.laptop", "targets.tablet")]);
    let offer = two.offer();
    let tablet = "tablet".parse().unwrap();
    let (root, desired) = (two.desk.root(), two.desired());
    let error = remote::accept(&root, &desired, &tablet, &offer.code, LIMIT).unwrap_err();
    assert_eq!(error.code, WrongTarget);
    assert!(!two.desk.root().exists());
    let error = remote::accept(&root, &desired, &id(), &offer.code, LIMIT).unwrap_err();
    assert_eq!(error.code, InvalidValue);

    // The configuration can also change afterwards. Then nothing is asked.
    two.configure(&[]);
    two.pair();
    two.configure(&[(&skills, "/elsewhere")]);
    let before = (two.laptop.state(), two.desk.state());
    let error = two.refresh().unwrap_err();
    assert_eq!(error.code, NotPermitted);
    assert!(error.to_string().contains("pair accept laptop"), "{error}");
    assert_eq!((two.laptop.state(), two.desk.state()), before);
}

/// The worker decides about codes. This is what becomes of that on the way.
#[test]
fn a_code_that_is_refused_changes_nothing_on_the_controller() {
    let two = Two::new();
    let offer = two.offer();
    let error = two.accept(&Code::from_random([9; 16])).unwrap_err();
    assert_eq!(error.code, ErrorCode::NotPermitted);
    assert!(error.to_string().contains("that are left: 4"), "{error}");
    assert!(!two.desk.root().exists() && two.pairing().is_none());
    assert_eq!(stored_offer(&two.laptop).unwrap().tries_left, 4);
    // A mistake is no reason to begin again.
    two.accept(&offer.code).unwrap();
    let before = two.both();
    let error = two.accept(&offer.code).unwrap_err();
    assert_eq!(error.code, ErrorCode::NoOffer);
    assert_eq!(two.both(), before);
}

#[test]
fn two_that_come_with_the_same_code_do_not_both_get_in() {
    let two = Two::new();
    let offer = two.offer();
    let results = thread::scope(|threads| {
        let all = [0; 2].map(|_| threads.spawn(|| two.accept(&offer.code)));
        all.map(|one| one.join().unwrap())
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(!two.refresh().unwrap().has_failure());
}

#[test]
fn a_new_pairing_forgets_what_was_known_under_that_name() {
    let two = Two::new();
    two.pair();
    assert!(!two.refresh().unwrap().is_empty());
    let history = || fleet::status::history(&two.desk.store(), Some(&id())).unwrap();
    assert_ne!(history(), DayHistory::empty(0));
    two.pair();
    let (root, desired) = (two.desk.root(), two.desired());
    let status = remote::stored(&root, &desired, &id(), clock).unwrap();
    assert!(status.is_empty());
    assert_eq!(history(), DayHistory::empty(0));
}

#[test]
fn a_login_script_that_prints_something_is_in_the_way_and_nothing_more() {
    let two = Two::new();
    two.pair();
    let offer = two.offer();
    let before = two.both();
    // A shell that `sshd` starts reads one of these, whichever shell it is.
    let greet = |line: &str| {
        for name in ["private/.zshenv", "private/.bashrc"] {
            fs::write(two.laptop.path(name), line).unwrap();
        }
    };
    greet("echo Welcome to desk\n");
    let error = two.accept(&offer.code).unwrap_err();
    for error in [error, two.failure()] {
        assert_eq!(error.code.exit_code(), 3, "{error}");
        assert!(error.to_string().contains("login script"), "{error}");
    }
    assert_eq!(two.both(), before);
    // On the other stream it is in nobody's way.
    greet("echo Welcome to desk >&2\n");
    assert!(!two.refresh().unwrap().has_failure());

    // No Fleet at that path. The shell says so.
    let missing = two.ssh("missing");
    let fleet = two.ssh("fleet");
    two.configure(&[(fleet.to_str().unwrap(), missing.to_str().unwrap())]);
    let error = two.failure();
    assert!(error.to_string().contains("ssh says"), "{error}");
    assert!(error.to_string().contains("missing"), "{error}");
}

const SHORT: Duration = Duration::from_millis(600);

/// The question has its own time, and does not have to do with what is left.
#[test]
fn a_slow_proof_takes_no_time_from_the_answer() {
    let two = Two::new();
    two.pair();
    with_worker(&two, "slow");
    let limit = Duration::from_millis(1800);
    let ask = Ask {
        target: id(),
        product: None,
        skill: SKILL.parse().unwrap(),
        take_over: false,
        same: false,
        remove: false,
    };
    let checked = two.desk.checked();
    let sources = checked.folder.to_str().unwrap();
    let started = Instant::now();
    let answer = remote::plan(&two.desk.root(), &two.desired(), sources, ask, limit).unwrap();
    assert!(matches!(answer.outcome, Outcome::Planned(_)), "{answer:?}");
    assert!(started.elapsed() > limit);
}

/// But for a measurement there is one limit for everything together.
#[test]
fn a_slow_proof_takes_time_from_the_measurement() {
    let two = Two::new();
    two.pair();
    with_worker(&two, "slow");
    let started = Instant::now();
    let status = two.refresh_within(Duration::from_secs(2)).unwrap();
    let took = started.elapsed();
    let error = status.cpu.reading.failure.unwrap().error;
    assert!(error.to_string().contains("within 2 s"), "{error}");
    assert!(took < Duration::from_millis(2500), "{took:?}");
}

/// Otherwise a value could be older than it seems.
#[test]
fn a_value_has_the_time_from_before_the_question() {
    let two = Two::new();
    two.pair();
    let (proxy, away) = (two.ssh("proxy"), two.ssh("away"));
    fs::rename(&proxy, &away).unwrap();
    // Only after the first look at the clock there is a way to ask.
    let looks = Cell::new(0);
    let clock = || {
        if looks.replace(looks.get() + 1) == 0 {
            fs::rename(&away, &proxy).unwrap();
        }
        1000 * looks.get()
    };
    let (root, desired) = (two.desk.root(), two.desired());
    let refreshed = remote::refresh(&root, &desired, &id(), LIMIT, clock).unwrap();
    let status = refreshed.status;
    assert!(!status.has_failure(), "{status:?}");
    assert_eq!(measured_at(&status), Some(1000));
    assert!(status.now_ms > 1000);
    assert_eq!(status.cpu.age_ms, Some(status.now_ms - 1000));
}

#[test]
fn an_answer_from_before_a_new_pairing_is_not_stored() {
    let two = Two::new();
    two.pair();
    let looks = Cell::new(0);
    // After it read the pairing, and before it asks.
    let clock = || {
        if looks.replace(looks.get() + 1) == 0 {
            two.pair();
        }
        clock()
    };
    let (root, desired) = (two.desk.root(), two.desired());
    let error = remote::refresh(&root, &desired, &id(), LIMIT, clock).unwrap_err();
    assert_eq!(error.code, ErrorCode::Busy, "{error}");
    let status = remote::stored(&root, &desired, &id(), clock).unwrap();
    assert!(status.is_empty(), "{status:?}");
    assert!(!two.refresh().unwrap().has_failure());
}

/// The highest of the processor in each quarter of an hour in which something was measured.
fn peaks(day: &DayHistory) -> Vec<u64> {
    let day = serde_json::to_value(day).unwrap();
    let steps = day["cpu"].as_array().unwrap().iter();
    steps.filter_map(serde_json::Value::as_u64).collect()
}

/// Makes the last question about what `laptop` measured itself an hour older.
fn forget_when_it_was_asked(two: &Two) -> PathBuf {
    let file = two.desk.root().join("theirs/targets/laptop.json");
    let text = fs::read_to_string(&file).unwrap();
    let asked = text.split("\"asked_ms\":").nth(1).unwrap();
    let asked = asked.split(',').next().unwrap();
    let before = asked.parse::<Millis>().unwrap() - 60 * 60 * 1000;
    let text = text.replace(
        &format!("\"asked_ms\":{asked}"),
        &format!("\"asked_ms\":{before}"),
    );
    fs::write(&file, text).unwrap();
    file
}

/// Fleet 0.3.0 leaves the averages and the reasons when somebody pairs again, and 0.4.0 the reasons.
#[test]
fn a_reason_stays_with_its_pairing() {
    let two = Two::new();
    let fails = |message: &str| {
        let error = Error::new(ErrorCode::NotReachable, message);
        let at_ms = clock();
        let one = Attempt {
            at_ms,
            cpu: Err(error.clone()),
            memory: Err(error.clone()),
            disk: Err(error),
        };
        status::refresh(&two.desk.store(), Some(&id()), || one, || at_ms).unwrap();
    };
    let shown = || {
        let shown = status::detailed(&two.desk.store(), Some(&id()), clock).unwrap();
        let all = shown.failures.iter().map(|one| one.error.to_string());
        all.collect::<Vec<_>>()
    };
    two.pair();
    fails("the old one");
    assert_eq!(shown(), ["the old one"]);
    let files = ["averages", "gaps"].map(|folder| {
        let file = two
            .desk
            .root()
            .join(format!("{folder}/targets/laptop.json"));
        let bytes = fs::read(&file).unwrap();
        (file, bytes)
    });
    two.pair();
    fails("the new one");
    for (file, bytes) in &files {
        fs::write(file, bytes).unwrap();
    }
    assert_eq!(shown(), [""; 0]);
    fails("the new one");
    assert_eq!(shown(), ["the new one"]);
    // After the pairing has ended, nobody knows of which one they are.
    fs::remove_file(two.desk.root().join("paired/laptop.json")).unwrap();
    assert_eq!(shown(), [""; 0]);
}

#[test]
fn what_it_measured_while_nobody_asked_comes_with_the_next_answer() {
    const HOUR: Millis = 60 * 60 * 1000;
    let two = Two::new();
    let on_laptop = |ago: Millis, cpu: u16| {
        let at_ms = clock() - ago;
        let one = Attempt {
            at_ms,
            cpu: BasisPoints::try_from(cpu),
            memory: Usage::new(1, 4),
            disk: Usage::new(1, 2),
        };
        status::refresh(&two.laptop.store(), None, || one, || at_ms).unwrap();
        at_ms
    };
    let shown = || status::detailed(&two.desk.store(), Some(&id()), clock).unwrap();
    let since = on_laptop(5 * HOUR, 10_000);
    // It sleeps for two hours.
    on_laptop(3 * HOUR, 9998);
    two.pair();
    assert_eq!(shown().from_there, None);

    assert!(!two.refresh().unwrap().has_failure());
    let first = shown();
    let there = first.from_there.clone().unwrap();
    assert_eq!((there.since_ms, there.error), (Some(since), None));
    assert_eq!(first.day.cpu.average().unwrap().1, 3);
    assert_eq!(first.day.cpu.highest().unwrap().1, Some(since));
    let args = ["status", "--all", "--json"];
    let all: Overview = decode(&two.fleet(&two.desk, &args).stdout).unwrap();
    let peaks_of = |all: &Overview| peaks(all.computers[1].history.as_ref().unwrap());
    let before = peaks_of(&all);
    assert_eq!((before.len(), &before[..2]), (3, &[10_000, 9998][..]));
    // What was measured from here stays apart.
    let known = status::history(&two.desk.store(), Some(&id())).unwrap();
    assert_eq!(peaks(&known).len(), 1);
    let text = stdout(&two.fleet(&two.desk, &["status", "--history", "--target", "laptop"]));
    assert!(
        text.contains("includes what laptop measured itself"),
        "{text}"
    );
    // The other computer tells it to nobody but the one that asked it, and keeps no copy.
    assert!(!two.laptop.root().join("theirs").exists());

    // It is not asked again at once.
    on_laptop(2 * HOUR, 9997);
    two.refresh().unwrap();
    assert_eq!(shown().from_there.unwrap().read_ms, there.read_ms);
    let file = forget_when_it_was_asked(&two);
    let all: Overview = decode(
        &two.fleet(&two.desk, &[&args[..], &["--refresh"]].concat())
            .stdout,
    )
    .unwrap();
    assert_eq!(peaks_of(&all)[..3], [10_000, 9998, 9997]);
    assert_eq!(shown().day.cpu.average().unwrap().1, 3 + 1 + 2);

    // Without its pairing nobody knows any more about which computer this was.
    let pairing = two.desk.root().join("paired/laptop.json");
    let bytes = fs::read(&pairing).unwrap();
    fs::remove_file(&pairing).unwrap();
    assert_eq!(shown().from_there, None);
    fs::write(&pairing, bytes).unwrap();
    assert!(shown().from_there.is_some());

    // Another computer under the same name, also if an older Fleet left the file there.
    let old = fs::read(&file).unwrap();
    fs::remove_file(two.laptop.root().join("identity.json")).unwrap();
    two.pair();
    assert!(!file.exists());
    fs::write(&file, old).unwrap();
    assert_eq!(shown().from_there, None);
    assert_eq!(shown().day.cpu.highest(), None);
}

/// The options that Fleet gives to `ssh` do not reach a jump host.
#[test]
fn an_unknown_jump_host_is_refused_without_a_question() {
    let two = Two::new();
    two.pair();
    let refresh = || {
        let mut command = two.desk.command(&REFRESH);
        own_terminal(&mut command);
        let started = Instant::now();
        let terminal = Terminal::start(command);
        // Whoever gets asked has the answer already.
        terminal.answer("yes\n");
        let done = terminal.end();
        two.print(done.text());
        assert!(!done.screen.contains("authenticity"), "{done:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{done:?}");
        (done.exit, decode::<Status>(&done.stdout).unwrap())
    };
    let before = two.both();
    let (exit, status) = two.behind_jump(refresh);
    assert_eq!(exit, Some(1));
    let error = status.cpu.reading.failure.unwrap().error;
    assert_eq!(error.code, ErrorCode::NotReachable);
    assert!(
        error.to_string().contains("Host key verification failed"),
        "{error}"
    );
    two.is_quiet();
    let not_config = |all: Vec<String>| -> Vec<String> {
        let config = format!("{:?}", two.ssh("config"));
        all.into_iter()
            .filter(|l| !l.starts_with(&config))
            .collect()
    };
    assert_eq!(not_config(two.both()), not_config(before));

    // One that is known is no problem.
    let known = fs::read_to_string(two.ssh("known")).unwrap();
    let jump = known.replace("desk.example", "jump.example");
    fs::write(two.ssh("known"), known + &jump).unwrap();
    let (exit, status) = two.behind_jump(refresh);
    assert_eq!((exit, status.has_failure()), (Some(0), false), "{status:?}");
}

/// Each of these would take the conversation away from Fleet, or leave `ssh`
/// behind in the background.
#[test]
fn settings_for_other_uses_of_ssh_do_no_harm() {
    let two = Two::new();
    let config = fs::read_to_string(two.ssh("config")).unwrap();
    let bad = "ForkAfterAuthentication yes\nStdinNull yes\nSessionType none\n\
               RemoteCommand echo hello\n";
    fs::write(two.ssh("config"), format!("{bad}{config}")).unwrap();
    two.pair();
    let status = two.refresh().unwrap();
    assert!(!status.has_failure(), "{status:?}");
    // Such an `ssh` goes to the background, and its time limit with it.
    with_worker(&two, "deaf");
    assert!(two.refresh_within(SHORT).unwrap().has_failure());
    let left = two.processes();
    let is_ssh = |line: &&String| line.contains("/usr/bin/ssh ");
    assert_eq!(left.iter().find(is_ssh), None);
}

/// Nobody types a code for nothing. And if it goes wrong later, the message says
/// what to do.
#[test]
fn a_pairing_that_cannot_be_stored_is_told() {
    let two = Two::new();
    let folder = two.desk.path("private");
    chmod(&folder, 0o500);
    // Not in a terminal, so it stops before the question.
    let out = two.fleet(&two.desk, &ACCEPT);
    chmod(&folder, 0o700);
    let Failure { error, .. } = decode(&out.stdout).unwrap();
    assert_eq!(error.code, ErrorCode::Internal, "{error}");
    assert!(error.to_string().contains("cannot be stored"), "{error}");

    let offer = two.offer();
    drop(two.desk.store());
    fs::write(two.desk.root().join("paired"), "in the way").unwrap();
    let error = two.accept(&offer.code).unwrap_err();
    assert!(
        error.to_string().contains("Make a new offer there"),
        "{error}"
    );
    assert!(two.pairing().is_some());
    fs::remove_file(two.desk.root().join("paired")).unwrap();
    two.pair();
    assert!(!two.refresh().unwrap().has_failure());
}

#[test]
fn a_computer_that_stays_silent_is_left_alone_after_a_while() {
    let two = Two::new();
    two.pair();
    let good = two.refresh().unwrap();
    let within = |result: Result<Error, Error>, started: Instant| {
        let error = result.unwrap_or_else(|e| e);
        assert_eq!(error.code, ErrorCode::NotReachable, "{error}");
        assert!(error.to_string().contains("no answer within"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(8), "{error}");
        two.is_quiet();
    };
    let failure = |status: Status| {
        assert_eq!(measured_at(&status), measured_at(&good));
        status.cpu.reading.failure.unwrap().error
    };
    // The worker says nothing, then only welcome, then all but the answer.
    let offer = two.offer();
    let before = two.both();
    for count in [0, 1, 2] {
        silent_after(&two, count);
        let started = Instant::now();
        let status = two.refresh_within(SHORT).unwrap();
        within(Ok(failure(status)), started);
    }
    silent_after(&two, 0);
    let started = Instant::now();
    within(
        Err(two.accept_within(&offer.code, SHORT).unwrap_err()),
        started,
    );
    two.configure(&[]);
    let same = |all: Vec<String>| -> Vec<String> {
        let ours = |line: &String| !line.contains("fleet.toml") && !line.contains("/helper");
        all.into_iter().filter(ours).collect()
    };
    assert_eq!(same(two.both()), same(before));

    // A computer that answers, but not with SSH.
    let proxy = fs::read(two.ssh("proxy")).unwrap();
    two.script("proxy", &format!(": {}\nexec cat", two.ssh("").display()));
    let started = Instant::now();
    let status = two.refresh_within(SHORT).unwrap();
    within(Ok(failure(status)), started);
    fs::write(two.ssh("proxy"), proxy).unwrap();
    assert!(!two.refresh().unwrap().has_failure());

    // If it is only silent about what it measured itself, the measurement stays.
    let shown = || status::detailed(&two.desk.store(), Some(&id()), clock).unwrap();
    let there = shown().from_there.unwrap();
    assert_eq!(there.error, None);
    forget_when_it_was_asked(&two);
    silent_after(&two, 3);
    let started = Instant::now();
    // Measuring takes a second.
    let limit = Duration::from_secs(3);
    let measured = || status::stored(&two.desk.store(), Some(&id()), clock).unwrap();
    let before = measured_at(&measured());
    thread::scope(|scope| {
        let refresh = scope.spawn(|| two.refresh_within(limit).unwrap());
        // And nobody has to wait for the rest to see it.
        while measured_at(&measured()) == before {
            assert!(!refresh.is_finished());
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!refresh.is_finished());
        assert!(!refresh.join().unwrap().has_failure());
    });
    let now = shown().from_there.unwrap();
    assert_eq!(now.read_ms, there.read_ms);
    within(Ok(now.error.unwrap()), started);
}

/// After the proof was sent, nobody here knows what became of it.
#[test]
fn an_answer_that_never_comes_leaves_the_outcome_open() {
    let two = Two::new();
    let offer = two.offer();
    silent_after(&two, 1);
    let error = two.accept_within(&offer.code, SHORT).unwrap_err();
    assert_eq!(error.code, ErrorCode::OutcomeUnknown);
    assert_eq!(error.code.exit_code(), 6);
    assert!(error.to_string().contains("make a new offer"), "{error}");
    assert!(!two.desk.root().exists());
    // What it says to do works.
    two.configure(&[]);
    two.pair();
    assert!(!two.refresh().unwrap().has_failure());
}

/// The program itself, with the limits that users get.
#[test]
#[ignore = "takes 30 seconds"]
fn the_program_waits_half_a_minute_and_no_longer() {
    let two = Two::new();
    two.pair();
    silent_after(&two, 2);
    let select = format!("skill:{SKILL}");
    let plan = ["plan", "--target", "laptop", "--select", &select, "--json"];
    let started = Instant::now();
    let out = two.fleet(&two.desk, &plan);
    let took = started.elapsed().as_secs();
    assert_eq!(out.status.code(), Some(5));
    let Failure { error, .. } = decode(&out.stdout).unwrap();
    assert_eq!(error.code, ErrorCode::NotReachable);
    assert!(error.to_string().contains("within 30 s"), "{error}");
    assert!((29..35).contains(&took), "{took}");
}

#[test]
fn a_measurement_that_never_comes_takes_less_than_five_seconds() {
    let two = Two::new();
    two.pair();
    // Silent from the start, and after everything but the measurement.
    for count in [0, 2] {
        silent_after(&two, count);
        let started = Instant::now();
        let out = two.fleet(&two.desk, &REFRESH);
        let took = started.elapsed();
        assert_eq!(out.status.code(), Some(1));
        let status: Status = decode(&out.stdout).unwrap();
        let error = status.cpu.reading.failure.unwrap().error;
        assert!(error.to_string().contains("within 4.5 s"), "{error}");
        assert!((4500..5000).contains(&took.as_millis()), "{took:?}");
    }
}

/// Every program, with its variables where the system shows them. Other people's
/// secrets can be in it, so no test prints it.
fn processes() -> String {
    String::from_utf8_lossy(&run("/bin/ps", &["axeww"])).into_owned()
}

#[test]
fn a_code_is_in_no_command_line_and_a_stop_leaves_nothing_behind() {
    let two = Two::new();
    let offer = two.offer();
    silent_after(&two, 1);
    let helper = format!("--skip {}", two.ssh("").display());
    let config = two.ssh("config").display().to_string();
    for signal in ["INT", "TERM", "KILL"] {
        let before = two.both();
        let mut command = two.desk.command(&ACCEPT);
        command.process_group(0);
        let mut terminal = Terminal::start(command);
        assert!(terminal.wait());
        terminal.answer(&format!("{}\n", offer.code.shown()));
        // Until the helper on the target runs, which is after the code was used.
        let deadline = Instant::now() + Duration::from_secs(10);
        let seen = loop {
            let all = processes();
            // Other tests run at the same time and have a helper too.
            if all.contains(&helper) {
                break all;
            }
            assert!(Instant::now() < deadline, "the helper did not start");
        };
        assert!(seen.contains(&config), "ssh is not in the list");
        for form in [offer.code.shown(), offer.code.shown().replace('-', "")] {
            assert!(!seen.contains(&form), "the code is in the list");
        }
        assert!(terminal.child.try_wait().unwrap().is_none());
        // Ctrl-C goes to every program of the terminal, and the others to one.
        let to = match signal {
            "INT" => format!("-{}", terminal.child.id()),
            _ => terminal.child.id().to_string(),
        };
        run("/bin/kill", &[&format!("-{signal}"), "--", &to]);
        let done = terminal.end();
        assert!(done.signal.is_some(), "{done:?}");
        two.print(done.text());
        two.is_quiet();
        assert_eq!(two.both(), before);
    }
}

/// The settings of the terminal, as text.
fn settings(terminal: &Terminal) -> String {
    let now = rustix::termios::tcgetattr(&terminal.keyboard).unwrap();
    format!("{:?}", now)
}

#[test]
fn typing_a_code_shows_nothing_and_the_terminal_comes_back() {
    let two = Two::new();
    let code = Code::from_random([7; 16]).shown();
    two.hide(code.clone());
    let half = &code[..11];
    for (keys, exit, signal, says) in [
        ("\u{3}".to_owned(), None, Some(2), ""),
        (format!("{half}\u{3}"), None, Some(2), ""),
        (format!("{half}\u{1c}"), None, Some(2), ""),
        (format!("{half}\u{4}"), Some(4), None, "nothing was typed"),
        ("\n".into(), Some(4), None, "nothing was typed"),
        (format!("{half}\n"), Some(3), None, "20 letters and digits"),
        (
            format!("{code}{code}\n"),
            Some(3),
            None,
            "20 letters and digits",
        ),
        // The line was cleared, so only the second one counts, and is right.
        (
            format!("{half}\u{15}{code}\n"),
            Some(4),
            None,
            "nobody offers",
        ),
        (
            format!("\u{1b}[A{code}\n"),
            Some(3),
            None,
            "20 letters and digits",
        ),
    ] {
        let mut command = two.desk.command(&ACCEPT[..3]);
        // It ends with this test program otherwise.
        command.process_group(0);
        let terminal = Terminal::start(command);
        // Another program can hold the terminal open, so its settings stay.
        let before = format!("{:?}", terminal.before);
        assert!(terminal.wait());
        let quiet = settings(&terminal);
        assert_ne!(quiet, before);
        assert!(
            !quiet.contains("ECHO |") && !quiet.contains("ISIG"),
            "{quiet}"
        );
        terminal.answer(&keys);
        let keyboard = terminal.keyboard.try_clone().unwrap();
        let done = terminal.end();
        let after = rustix::termios::tcgetattr(&keyboard);
        if let Ok(after) = after {
            assert_eq!(format!("{after:?}"), before, "{keys:?}");
        }
        assert_eq!(
            (done.exit, done.signal),
            (exit, signal),
            "{keys:?} {done:?}"
        );
        let text = done.text();
        assert!(text.contains(says), "{text}");
        assert!(!contains(text.as_bytes(), half), "{text}");
        assert!(!two.desk.root().exists() && !two.laptop.root().exists());
        two.print(text);
    }
}

#[test]
fn status_of_a_target_needs_a_configuration_that_knows_it() {
    let two = Two::new();
    let desk = &two.desk;
    let error = |args: &[&str]| {
        let out = two.fleet(desk, &[args, &["--json"]].concat());
        decode::<Failure>(&out.stdout).unwrap().error.code
    };
    assert_eq!(
        error(&["status", "--target", "tablet"]),
        ErrorCode::InvalidValue
    );
    let config = desk.path("fleet.toml");
    let config = config.to_str().unwrap();
    assert_eq!(error(&["status", "--config", config]), ErrorCode::Usage);
    assert_eq!(
        error(&["status", "--target", "x", "--target", "y"]),
        ErrorCode::Usage
    );
    assert_eq!(error(&["status", "--target", "../x"]), ErrorCode::Usage);
    for args in [&["pair"][..], &["pair", "x"], &["pair", "accept"]] {
        assert_eq!(error(args), ErrorCode::Usage);
    }
    let twice = [
        "pair",
        "offer",
        "--target",
        "x",
        "--owner",
        "y",
        "--product",
        "a=/b",
        "--product",
        "a=/c",
    ];
    assert_eq!(error(&twice), ErrorCode::Usage);
    assert_eq!(error(&["pair", "revoke", "laptop"]), ErrorCode::Usage);
    // Nothing can be asked of a computer that is not paired.
    let plan = [
        "plan",
        "--target",
        "laptop",
        "--select",
        "skill:example/other",
    ];
    assert_eq!(error(&plan), ErrorCode::NotPaired);
    assert!(!desk.root().exists());

    // A target that is this computer: the same as without its name.
    let local = &two.laptop;
    let status = ["status", "--target", "desk"];
    let out = two.fleet(local, &[&status[..], &["--refresh", "--json"]].concat());
    let named: Status = decode(&out.stdout).unwrap();
    let out = two.fleet(local, &["status", "--json"]);
    let plain: Status = decode(&out.stdout).unwrap();
    assert_eq!(plain.cpu.reading, named.cpu.reading);
    assert!(!plain.is_empty());
    let accept = ["pair", "accept", "desk"];
    let out = local.error(&accept);
    assert_eq!(out, (ErrorCode::WrongTarget, Some(4)));
    // And if this computer turns out to be another one, it says so.
    fs::remove_dir_all(local.root()).unwrap();
    two.offer();
    let out = two.fleet(local, &[&status[..], &["--json"]].concat());
    assert_eq!(
        decode::<Failure>(&out.stdout).unwrap().error.code,
        ErrorCode::WrongTarget
    );

    fs::write(desk.path("fleet.toml"), "schema = 1\n").unwrap();
    let out = two.fleet(desk, &STATUS);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert!(stdout(&out).contains("fleet.toml"), "{out:?}");
}

/// What was typed or pasted before the question is not a code.
#[test]
fn what_was_typed_before_the_question_does_not_count() {
    let two = Two::new();
    let terminal = Terminal::typed_ahead(two.desk.command(&ACCEPT[..3]), "early\n");
    assert!(terminal.wait());
    // Ctrl-D: nothing was typed. With the line from before, a wrong code, and
    // then the program and its terminal can be gone already.
    let _ = (&terminal.keyboard).write_all(b"\x04");
    let done = terminal.end();
    assert_eq!(done.exit, Some(4), "{done:?}");
}

#[cfg(feature = "crash-test")]
mod crash_test {
    use super::*;

    /// A route that is used for many attempts, each with empty state folders.
    /// Works on four of them at the same time. `attempt` gets the number of the
    /// step at which to stop, and says whether it came that far.
    fn at_every_step(least: usize, attempt: impl Fn(&Two, usize) -> bool + Sync) {
        fleet::crash::NO_FLUSH.store(true, std::sync::atomic::Ordering::Relaxed);
        let stops = |first: usize| {
            let two = Two::new();
            let steps = (first..).step_by(4);
            let stopped = |step: &usize| {
                for world in [&two.desk, &two.laptop] {
                    let _ = fs::remove_dir_all(world.root());
                }
                two.serve(&[]);
                attempt(&two, *step)
            };
            steps.take_while(stopped).count()
        };
        let stops = &stops;
        let count: usize = thread::scope(|threads| {
            let all = [1, 2, 3, 4].map(|first| threads.spawn(move || stops(first)));
            all.map(|one| one.join().unwrap()).iter().sum()
        });
        assert!(count >= least, "stopped only {count} times");
    }

    fn ids(two: &Two) -> (Option<PairingId>, Option<PairingId>) {
        let offered = stored_offer(&two.laptop).map(|offer| offer.enrolment.pairing);
        (offered, two.pairing().map(|pairing| pairing.id))
    }

    /// Whatever happened before: a new offer, and then it works.
    fn recovers(two: &Two) {
        two.serve(&[]);
        two.pair();
        assert!(!two.refresh().unwrap().has_failure());
        assert_eq!(ids(two).0, None);
    }

    #[test]
    fn a_target_that_is_killed_never_takes_a_code_twice() {
        for variable in ["FLEET_CRASH_AT", "FLEET_FAIL_AT"] {
            let least = if variable == "FLEET_CRASH_AT" { 9 } else { 3 };
            at_every_step(least, |two, step| {
                let old = two.pair();
                let (offer, desk) = (two.offer(), two.desk.state());
                let new = offer.enrolment.pairing.clone();
                two.serve(&[(variable, step.to_string())]);
                let Err(error) = two.accept(&offer.code) else {
                    return false;
                };
                let expected = match variable {
                    "FLEET_CRASH_AT" => ErrorCode::OutcomeUnknown,
                    _ if error.code == ErrorCode::Internal => ErrorCode::Internal,
                    _ => ErrorCode::NotDurable,
                };
                assert_eq!(error.code, expected, "{error}");
                assert_eq!(two.desk.state(), desk);
                let old = old.enrolment.pairing;
                let now = ids(two);
                let possible = [
                    (Some(new.clone()), Some(old.clone())),
                    (None, Some(old)),
                    (None, Some(new.clone())),
                ];
                assert!(possible.contains(&now), "{now:?}");
                two.serve(&[]);
                assert_eq!(two.accept(&offer.code).is_ok(), now.0.is_some());
                recovers(two);
                true
            });
        }
    }

    /// Something is known about the target, without waiting a second for it.
    fn measured_before(two: &Two) {
        let broken = || Err(Error::new(ErrorCode::Internal, "no sensor"));
        let attempt = || Attempt {
            at_ms: clock(),
            cpu: BasisPoints::try_from(1),
            memory: broken(),
            disk: broken(),
        };
        fleet::status::refresh(&two.desk.store(), Some(&id()), attempt, clock).unwrap();
    }

    /// Somebody asks while `accept` stores a new pairing. The answer is about the
    /// old one, and is never there next to the new one.
    #[test]
    fn a_question_during_a_new_pairing_leaves_nothing_wrong() {
        at_every_step(8, |two, step| {
            two.pair();
            measured_before(two);
            let offer = two.offer();
            let mut command = two.desk.command(&ACCEPT);
            command.env("FLEET_PAUSE_AT", step.to_string());
            let terminal = Terminal::start(command);
            assert!(terminal.wait());
            terminal.answer(&format!("{}\n", offer.code.shown()));
            let paused = terminal.pauses();
            if paused {
                thread::scope(|threads| {
                    let asks = threads.spawn(|| two.refresh());
                    let started = Instant::now();
                    let most = Duration::from_millis(500);
                    while !asks.is_finished() && started.elapsed() < most {
                        thread::sleep(Duration::from_millis(2));
                    }
                    terminal.answer("\n");
                    let _ = asks.join().unwrap();
                });
            }
            let done = terminal.end();
            two.hide_stored();
            two.print(done.text());
            assert_eq!(done.exit, Some(0), "{done:?}");
            let (root, desired) = (two.desk.root(), two.desired());
            let status = remote::stored(&root, &desired, &id(), clock).unwrap();
            assert!(!status.has_failure(), "{step}: {status:?}");
            // The failures of before are of the old pairing too.
            let history = fleet::status::history(&two.desk.store(), Some(&id())).unwrap();
            let failed = serde_json::to_value(&history).unwrap()["failed"].clone();
            let failed = failed.as_array().unwrap().contains(&true.into());
            assert!(!failed, "{step}: {history:?}");
            paused
        });
    }

    #[test]
    fn a_controller_that_is_killed_has_all_of_the_pairing_or_nothing() {
        for (again, least) in [(false, 10), (true, 9)] {
            at_every_step(least, |two, step| {
                if again {
                    two.pair();
                    measured_before(two);
                }
                let offer = two.offer();
                let new = offer.enrolment.pairing.clone();
                let mut command = two.desk.command(&ACCEPT);
                command.env("FLEET_CRASH_AT", step.to_string());
                let terminal = Terminal::start(command);
                assert!(terminal.wait());
                terminal.answer(&format!("{}\n", offer.code.shown()));
                let done = terminal.end();
                two.hide_stored();
                two.print(done.text());
                assert_eq!(ids(two), (None, Some(new.clone())));
                let old = ["status", "history", "averages", "gaps"].map(|folder| {
                    let file = format!("{folder}/targets/laptop.json");
                    two.desk.root().join(file).exists()
                });
                let known = two.paired().map(|paired| paired.enrolment.pairing);
                // Never the values of another computer next to a new pairing.
                assert!(known.as_ref() != Some(&new) || old == [false; 4]);
                if done.signal != Some(9) {
                    assert_eq!((done.exit, known), (Some(0), Some(new)), "{done:?}");
                    return false;
                }
                let works = two.refresh().is_ok_and(|status| !status.has_failure());
                assert_eq!(works, known == Some(new));
                recovers(two);
                true
            });
        }
    }
}
