//! `fleet worker` and the side that asks, over real pipes and in this process.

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

use std::cell::Cell;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use fleet::contract::{MAX_MESSAGE_BYTES, Version, decode, encode};
use fleet::error::{Error, ErrorCode};
use fleet::inspect::RunReport;
use fleet::measure::clock;
use fleet::model::*;
use fleet::plan::Ask;
use fleet::status::Status;
use fleet::version::platform;
use fleet::worker::{Client, Reply, Request, Welcome, serve};
use talk::*;
use terminal::answered;
use world::*;

fn inspecting(run: &RunId) -> Vec<u8> {
    request(&Request::Inspect { run: run.clone() })
}

fn numbered(number: usize) -> RunId {
    RunId::from_random((number as u128).to_be_bytes())
}

fn code_of(reply: &Reply) -> ErrorCode {
    match reply {
        Reply::Error(e) => e.code,
        other => panic!("{other:?}"),
    }
}

/// macOS kills the program at once if it tries to start another one, to write a
/// file or to use the network. Every program opens that one device when it
/// starts.
#[cfg(target_os = "macos")]
fn confined(world: &World, program: &str) -> Command {
    let kill = "(with send-signal SIGKILL)";
    let rules = format!(
        "(version 1)(allow default)(deny network* {kill})(deny file-write* {kill})\
         (allow file-write* (literal \"/dev/dtracehelper\"))\
         (deny process-fork {kill})(deny process-exec* {kill})\
         (allow process-exec (literal \"{program}\"))"
    );
    let plain = world.command(&[]);
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.args(["-p", &rules, program]).env_clear();
    command.envs(plain.get_envs().filter_map(|(n, v)| Some((n, v?))));
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command
}

/// As this controller, if there is one. The answers then begin with those to
/// `hello` and its proof.
fn talk(mut command: Command, known: Option<&Paired>, input: &[u8]) -> Output {
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let begin = known.map(|known| opened(&mut stdin, child.stdout.as_mut().unwrap(), known));
    let mut out = thread::scope(|threads| {
        // It fails if the worker ends the conversation before it has read all.
        threads.spawn(move || stdin.write_all(input));
        child.wait_with_output().unwrap()
    });
    out.stdout.splice(..0, begin.unwrap_or_default());
    out
}

/// Also checks that the worker changed nothing and, on macOS, that it did not
/// even try.
fn talk_and_compare(world: &World, known: Option<&Paired>, input: &[u8]) -> Output {
    let before = snapshot(&world.path(""));
    #[cfg(target_os = "macos")]
    let command = {
        let mut command = confined(world, env!("CARGO_BIN_EXE_fleet"));
        command.arg("worker");
        command
    };
    #[cfg(not(target_os = "macos"))]
    let command = worker(world);
    let out = talk(command, known, input);
    assert_eq!(snapshot(&world.path("")), before);
    out
}

fn quick() -> Attempt {
    let gib = 1 << 30;
    Attempt {
        at_ms: clock(),
        cpu: BasisPoints::try_from(1234),
        memory: Usage::new(gib, 4 * gib),
        disk: Err(Error::new(ErrorCode::Internal, "no disk")),
    }
}

/// The worker in this process, without waiting a second for each measurement.
fn served(input: impl Read, root: &Path) -> (Vec<u8>, Result<(), Error>) {
    let mut output = Vec::new();
    let result = serve(input, &mut output, &here(root), quick);
    (output, result)
}

/// The same for a controller that is paired and has proved it.
fn served_to(known: &Paired, input: impl Read, root: &Path) -> (Vec<u8>, Result<(), Error>) {
    let (input, output, given) = scripted(known, input);
    let result = serve(input, output, &here(root), quick);
    (given.take(), result)
}

fn connected(child: &mut Child, known: &Paired) -> Client<impl Read, impl Write> {
    let (output, input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let (client, welcome) = Client::open(output, input, known).unwrap();
    assert_eq!(welcome.program, PROGRAM);
    assert_eq!(welcome.platform, platform());
    assert!(clock() - welcome.now_ms < 10_000);
    client
}

/// The error of a client whose worker sends these bytes and then ends.
fn told(bytes: &[u8]) -> Error {
    let result = Client::connect(bytes, io::sink());
    result.err().expect("an error")
}

#[test]
fn it_measures_and_tells_about_a_run_like_the_commands_do() {
    let world = World::new();
    let run = world.planned().run;
    let done = answered(world.command(&["apply", run.as_str(), "--json"]), "yes\n");
    assert_eq!(done.exit, Some(0));
    let known = paired(&world);
    let before = snapshot(&world.path(""));

    let mut child = worker(&world).spawn().unwrap();
    let mut client = connected(&mut child, &known);
    let report = client.inspect(&run).unwrap();
    assert_eq!(report.state, Some(RunState::Committed));
    let printed = world.fleet(&["inspect", run.as_str(), "--json"]).stdout;
    assert_eq!(report, decode::<RunReport>(&printed).unwrap());

    let status = client.observe().unwrap();
    assert!(!status.has_failure(), "{status:?}");
    let good = status.cpu.reading.last_good.unwrap();
    assert!(clock() - good.measured_at_ms < 10_000);
    assert!(status.memory.reading.last_good.unwrap().value.total_bytes() >= 1 << 30);

    // An error of the worker is an answer, and does not end the conversation.
    let error = client.inspect(&numbered(1)).unwrap_err();
    assert_eq!(error.code, ErrorCode::UnknownRun);
    assert!(error.to_string().starts_with("the worker says: "));
    assert_eq!(client.inspect(&run).unwrap(), report);

    drop(client);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty(), "{out:?}");
    assert_eq!(snapshot(&world.path("")), before);
}

#[test]
fn asking_makes_no_state_folder() {
    let world = World::new();
    let observe = request(&Request::Observe);
    let input = [hello(), inspecting(&numbered(1)), observe].concat();
    let out = talk_and_compare(&world, None, &input);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let answers = answers(&out.stdout);
    assert_eq!(answers.len(), 3);
    assert_eq!(code_of(&answers[1]), ErrorCode::NotPaired);
    assert_eq!(code_of(&answers[2]), ErrorCode::NotPaired);
    assert!(!world.root().exists());

    let out = talk_and_compare(&world, None, b"");
    assert_eq!((out.status.code(), out.stdout.len()), (Some(0), 0));
}

/// Another program can only talk to Fleet if these bytes stay the same.
#[test]
fn the_first_two_messages_have_exactly_these_bytes() {
    let text = format!(
        r#"{{"data":{{"hello":{{"program":"{PROGRAM}","protocol":{{"major":1,"minor":0}},"session":null}}}},"schema":"fleet.request","version":{{"major":1,"minor":7}}}}"#
    );
    let hello = [&b"J\0\0\0"[..], &[text.len() as u8], text.as_bytes()].concat();
    let mut sent = Vec::new();
    assert!(Client::connect(io::empty(), &mut sent).is_err());
    assert_eq!(sent, hello);

    let welcome = |now: &str, nonce: &Nonce| {
        let text = format!(
            r#"{{"data":{{"welcome":{{"nonce":"{nonce}","now_ms":{now},"paired":null,"platform":"{}","program":"{PROGRAM}","protocol":{{"major":1,"minor":0}}}}}},"schema":"fleet.reply","version":{{"major":1,"minor":11}}}}"#,
            platform()
        );
        [
            &b"J\0\0\x01"[..],
            &[(text.len() - 256) as u8],
            text.as_bytes(),
        ]
        .concat()
    };
    let (output, result) = served(&hello[..], Path::new("/nowhere"));
    assert_eq!(result, Ok(()));
    let [Reply::Welcome(answer)] = &answers(&output)[..] else {
        panic!("{output:?}")
    };
    assert_eq!(output, welcome(&answer.now_ms.to_string(), &answer.nonce));

    let nonce = Nonce::from_random([5; 32]);
    let (_, understood) = Client::connect(&welcome("1000", &nonce)[..], io::sink()).unwrap();
    let expected = Welcome {
        protocol: Version { major: 1, minor: 0 },
        program: PROGRAM.into(),
        platform: platform().into(),
        now_ms: 1000,
        nonce,
        paired: None,
    };
    assert_eq!(understood, expected);
}

#[test]
fn the_other_messages_have_these_names() {
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    let observe = text(encode(&Request::Observe).unwrap());
    assert!(observe.starts_with(r#"{"data":"observe","schema":"#));
    let run = numbered(7);
    let inspect = text(encode(&Request::Inspect { run: run.clone() }).unwrap());
    assert!(inspect.starts_with(&format!(r#"{{"data":{{"inspect":{{"run":"{run}"}}}}"#)));
    let digest = Digest::of(b"x");
    let (ask, desired) = (ask(), wanted());
    let (id, grant) = (run.clone(), Box::new(grant()));
    for (message, start) in [
        (
            Request::Propose { ask, desired },
            r#"{"propose":{"ask":{"product":null,"skill":"example/other","target":"desk"},"desired":{"config":""#
                .to_owned(),
        ),
        (
            Request::ProposeRollback { run: id.clone() },
            format!(r#"{{"propose-rollback":{{"run":"{run}"}}}}"#),
        ),
        (
            Request::Missing { run: id.clone() },
            format!(r#"{{"missing":{{"run":"{run}"}}}}"#),
        ),
        (
            Request::Objects {
                run: id.clone(),
                list: vec![digest.clone()],
            },
            format!(r#"{{"objects":{{"list":["{digest}"],"run":"{run}"}}}}"#),
        ),
        (
            Request::Apply {
                run: id.clone(),
                grant,
            },
            r#"{"apply":{"grant":{"actions":["apply"],"#.to_owned(),
        ),
        (
            Request::ProposeOperation {
                wish: Box::new(Wish::StopContainers {
                    containers: vec!["web".into()],
                }),
            },
            r#"{"propose-operation":{"wish":{"stop-containers":{"containers":["web"]}}}}"#.to_owned(),
        ),
        (
            Request::Operate {
                approval: Approval {
                    run: id.clone(),
                    operation: digest.clone(),
                    is_confirmed: false,
                    given_at_ms: 7,
                },
            },
            format!(
                r#"{{"operate":{{"approval":{{"given_at_ms":7,"is_confirmed":false,"operation":"{digest}","run":"{run}"}}}}}}"#
            ),
        ),
        (
            Request::InspectOperation { run: id.clone() },
            format!(r#"{{"inspect-operation":{{"run":"{run}"}}}}"#),
        ),
        (
            Request::SettleOperation { run: id.clone() },
            format!(r#"{{"settle-operation":{{"run":"{run}"}}}}"#),
        ),
        (
            Request::Reconcile { run: id },
            format!(r#"{{"reconcile":{{"run":"{run}"}}}}"#),
        ),
    ] {
        let message = text(encode(&message).unwrap());
        assert!(message.starts_with(&format!(r#"{{"data":{start}"#)), "{message}");
    }
    let stored = text(encode(&Reply::Stored).unwrap());
    assert!(stored.starts_with(r#"{"data":"stored","schema":"#));
    let missing = text(encode(&Reply::Missing(vec![digest.clone()])).unwrap());
    assert!(missing.starts_with(&format!(r#"{{"data":{{"missing":["{digest}"]}}"#)));

    let world = World::new();
    let run = world.planned().run;
    let known = paired(&world);
    let change = request(&Request::Reconcile { run: run.clone() });
    let input = [inspecting(&run), request(&Request::Observe), change].concat();
    let (output, _) = served_to(&known, &input[..], &world.root());
    let output = String::from_utf8_lossy(&output).into_owned();
    assert!(output.contains(r#"{"data":{"run-report":{"#), "{output}");
    assert!(output.contains(r#"{"data":{"status":{"#), "{output}");
    assert!(output.contains(r#"{"data":"authenticated","schema":"#));
    assert!(output.contains(r#"{"data":{"ended":{"applied":"now","report":{"#));
    assert!(output.contains(r#""paired":{"proof":""#), "{output}");
}

fn ask() -> Ask {
    Ask {
        target: "desk".parse().unwrap(),
        product: None,
        skill: "example/other".parse().unwrap(),
        take_over: false,
        same: false,
        remove: false,
    }
}

fn wanted() -> Box<Wanted> {
    Box::new(Wanted {
        owner: "alice".parse().unwrap(),
        config: Digest::of(b"config"),
        lock: Digest::of(b"lock"),
        packages: Vec::new(),
    })
}

fn grant() -> Grant {
    let person = Actor::person(&"alice".parse().unwrap()).unwrap();
    Grant {
        run: numbered(7),
        plan: Digest::of(b"plan"),
        owner: "alice".parse().unwrap(),
        target: identity().target(),
        actions: [Action::Apply].into(),
        granted_to: person.clone(),
        granted_by: person,
        granted_at_ms: 1,
        expires_at_ms: 2,
    }
}

/// Each of these arrives whole, so the conversation goes on after it.
#[test]
fn a_request_that_is_not_on_the_list_is_refused_and_changes_nothing() {
    let world = World::new();
    world.install("other");
    let run = world.planned().run;
    let inspect = String::from_utf8(encode(&Request::Inspect { run: run.clone() }).unwrap());
    let inspect = inspect.unwrap();
    let with = |data: &str| {
        format!(r#"{{"data":{data},"schema":"fleet.request","version":{{"major":1,"minor":7}}}}"#)
            .into_bytes()
    };
    let changed = |from: &str, to: &str| {
        let text = inspect.replacen(from, to, 1);
        assert_ne!(text, inspect);
        text.into_bytes()
    };
    let nested = format!("{}1{}", r#"{"a":"#.repeat(100_000), "}".repeat(100_000));
    let mark = world.path("mark");
    let shell = format!("touch {}", mark.display());
    use ErrorCode::*;
    let cases: Vec<(Vec<u8>, ErrorCode)> = vec![
        (shell.clone().into(), InvalidMessage),
        (format!("$({shell})").into(), InvalidMessage),
        (b"".into(), InvalidMessage),
        (b"\xff\xfe\x80".into(), InvalidMessage),
        (b"\0\0\0\0".into(), InvalidMessage),
        (with("\"\u{1}\""), InvalidMessage),
        (
            [&b"{\"data\":\"\xc3\x28"[..], b"\"}"].concat(),
            InvalidMessage,
        ),
        (with(r#""shutdown""#), InvalidMessage),
        (with(r#"["observe"]"#), InvalidMessage),
        (with(r#"{"observe":null}"#), InvalidMessage),
        (
            with(&format!(r#"{{"run":{{"command":"{shell}"}}}}"#)),
            InvalidMessage,
        ),
        (
            with(&format!(r#"{{"exec":["/bin/sh","-c","{shell}"]}}"#)),
            InvalidMessage,
        ),
        (with(&nested), InvalidMessage),
        (with(&format!("[{}0]", "0,".repeat(60_000))), InvalidMessage),
        (
            changed(r#"{"run":"#, r#"{"path":"/etc","run":"#),
            InvalidMessage,
        ),
        (
            changed(r#"{"inspect":"#, r#"{"observe":null,"inspect":"#),
            InvalidMessage,
        ),
        (
            changed(r#","schema""#, r#","shell":"x","schema""#),
            InvalidMessage,
        ),
        (changed(run.as_str(), "../../private"), InvalidMessage),
        // The commands take the start of an ID. A program has to know all of it.
        (changed(run.as_str(), &run.as_str()[..8]), InvalidMessage),
        (
            changed(r#"{"run":"#, &format!(r#"{{"run":"{run}","run":"#)),
            DuplicateKey,
        ),
        (
            changed(r#"{"data":"#, r#"{"data":"observe","data":"#),
            DuplicateKey,
        ),
        (changed("fleet.request", "fleet.grant"), UnexpectedSchema),
        (changed("fleet.request", "fleet.reply"), UnexpectedSchema),
        (
            changed(r#"{"major":1"#, r#"{"major":2"#),
            UnsupportedVersion,
        ),
        (hello()[5..].to_vec(), InvalidMessage),
    ];
    let known = paired(&world);
    let mut input = Vec::new();
    for (payload, _) in &cases {
        input.extend(frame(b'J', payload));
        input.extend(inspecting(&run));
    }
    let out = talk_and_compare(&world, Some(&known), &input);
    assert_eq!(out.status.code(), Some(0), "{:?}", out.stderr);
    assert!(out.stderr.is_empty());
    assert!(!mark.exists());
    let answers = answers(&out.stdout);
    assert_eq!(answers.len(), 2 + 2 * cases.len());
    for ((payload, code), pair) in cases.iter().zip(answers[2..].chunks(2)) {
        let shown = String::from_utf8_lossy(&payload[..payload.len().min(200)]);
        assert_eq!(code_of(&pair[0]), *code, "{shown}");
        let Reply::RunReport(report) = &pair[1] else {
            panic!("after {shown}: {:?}", pair[1])
        };
        assert_eq!(report.run, run);
    }
}

/// After one of these nobody can tell where the next message begins.
#[test]
fn a_broken_stream_gets_one_error_and_ends() {
    let world = World::new();
    let run = world.planned().run;
    let after = inspecting(&run);
    let head = |length: u32| [b"J", &length.to_be_bytes()[..]].concat();
    let one_more = MAX_MESSAGE_BYTES as u32 + 1;
    use ErrorCode::*;
    for (broken, code) in [
        (b"touch mark; exit\n".to_vec(), InvalidMessage),
        // Only the request `objects` is followed by bytes.
        (frame(b'B', b"contents"), InvalidMessage),
        (frame(b'j', &after[5..]), InvalidMessage),
        (vec![0; 64], InvalidMessage),
        (vec![0xff; 64], InvalidMessage),
        (head(one_more), MessageTooLarge),
        (head(u32::MAX), MessageTooLarge),
        (b"J".to_vec(), InvalidMessage),
        (b"J\0\0".to_vec(), InvalidMessage),
        (after[..5].to_vec(), InvalidMessage),
        (after[..after.len() - 1].to_vec(), InvalidMessage),
    ] {
        let cut_off = after.starts_with(&broken) || broken.len() < 5;
        let more = if cut_off { &[][..] } else { &after };
        for greeting in [hello(), Vec::new()] {
            let input = [&greeting[..], &broken, more].concat();
            let out = talk_and_compare(&world, None, &input);
            assert_eq!(out.status.code(), Some(3), "{broken:?}");
            let answers = answers(&out.stdout);
            assert_eq!(answers.len(), 1 + usize::from(!greeting.is_empty()));
            let Some(Reply::Error(e)) = answers.last() else {
                panic!("{answers:?}")
            };
            assert_eq!(e.code, code, "{broken:?}");
            assert_eq!(stderr(&out), format!("fleet: {e}\n"));
        }
    }
}

/// The other side may wait for the answer before it sends anything more.
#[test]
fn a_message_is_refused_as_soon_as_that_is_certain() {
    let world = World::new();
    for start in [&b"S"[..], b"J\xff\xff\xff\xff"] {
        let mut child = worker(&world).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(start).unwrap();
        // The input stays open, so a worker that wants more would wait forever.
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{start:?}");
        assert_eq!(answers(&out.stdout).len(), 1);
    }
}

#[test]
fn nothing_is_answered_before_hello_and_hello_only_once() {
    let world = World::new();
    let run = world.planned().run;
    let (observe, inspect) = (request(&Request::Observe), inspecting(&run));
    let input = [observe, inspect.clone(), hello(), hello()].concat();
    let (output, result) = served(&input[..], &world.root());
    assert_eq!(result, Ok(()));
    let before = answers(&output);
    for refused in [0, 1, 3] {
        assert_eq!(code_of(&before[refused]), ErrorCode::InvalidMessage);
    }
    assert!(matches!(before[2], Reply::Welcome(_)));
    assert_eq!(before.len(), 4);

    // A second hello does not end a conversation that was proved.
    let known = paired(&world);
    let input = [inspect.clone(), hello(), inspect].concat();
    let (output, result) = served_to(&known, &input[..], &world.root());
    assert_eq!(result, Ok(()));
    let after = answers(&output);
    assert!(matches!(after[2], Reply::RunReport(_)));
    assert_eq!(code_of(&after[3]), ErrorCode::InvalidMessage);
    assert!(matches!(after[4], Reply::RunReport(_)));
    assert_eq!(after.len(), 5);
}

#[test]
fn another_major_protocol_ends_the_conversation_on_both_sides() {
    let world = World::new();
    for major in [0, 2] {
        let hello = speaking(major, 5, "9.9\u{1b}[2J\nfleet: done");
        let input = [hello, inspecting(&numbered(1))].concat();
        let out = talk_and_compare(&world, None, &input);
        assert_eq!(out.status.code(), Some(3));
        let answers = answers(&out.stdout);
        assert_eq!(answers.len(), 1);
        assert_eq!(code_of(&answers[0]), ErrorCode::UnsupportedVersion);
        let text = stderr(&out);
        assert!(text.contains("protocol 1.0"), "{text}");
        let theirs = format!("the side that asks speaks protocol {major}.5 and is version \"9.9");
        assert!(text.contains(&theirs), "{text}");
        // What the other side wrote cannot steer the terminal.
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(!text.contains('\u{1b}'), "{text}");

        let error = told(&out.stdout);
        assert_eq!(error.code, ErrorCode::UnsupportedVersion);
        assert!(error.to_string().contains(&format!("protocol {major}.5")));
        let error = told(&reply(&welcome(major, 0)));
        assert_eq!(error.code, ErrorCode::UnsupportedVersion);
    }
    // A newer minor version only adds.
    assert!(Client::connect(&reply(&welcome(1, 7))[..], io::sink()).is_ok());
    let (output, _) = served(&speaking(1, 7, "1.9")[..], &world.root());
    assert!(matches!(answers(&output)[..], [Reply::Welcome(_)]));
}

fn welcome(major: u32, minor: u32) -> Reply {
    Reply::Welcome(Welcome {
        protocol: Version { major, minor },
        program: "1.0.0".into(),
        platform: "linux-x86_64".into(),
        now_ms: 5,
        nonce: Nonce::from_random([6; 32]),
        paired: None,
    })
}

/// Gives at most `size` bytes at a time, and is interrupted in between.
struct Slow<'a> {
    rest: &'a [u8],
    size: usize,
    interrupted: bool,
}

impl<'a> Slow<'a> {
    fn new(rest: &'a [u8], size: usize) -> Self {
        Self {
            rest,
            size,
            interrupted: false,
        }
    }
}

impl Read for Slow<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.interrupted = !self.interrupted;
        if self.interrupted {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let size = self.size.min(buffer.len());
        self.rest.read(&mut buffer[..size])
    }
}

#[test]
fn the_size_of_the_pieces_makes_no_difference() {
    let world = World::new();
    let run = world.planned().run;
    let refused = frame(b'J', b"nonsense");
    let known = paired(&world);
    let input = [inspecting(&run), refused, inspecting(&run)].concat();
    let whole = answers(&served_to(&known, &input[..], &world.root()).0);
    assert_eq!(whole.len(), 5);
    for size in [1, 2, 3, 5, 7] {
        let (output, result) = served_to(&known, Slow::new(&input, size), &world.root());
        assert_eq!(result, Ok(()));
        assert_eq!(answers(&output)[1..], whole[1..]);
        // And on the other side.
        let output = [reply(&welcome(1, 0)), output].concat();
        let connected = Client::connect(Slow::new(&output, size), io::sink());
        assert_eq!(connected.unwrap().1.program, "1.0.0");
    }
    // The same through a real pipe.
    let mut child = worker(&world).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    opened(&mut stdin, child.stdout.as_mut().unwrap(), &known);
    for byte in &input {
        stdin.write_all(&[*byte]).unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    assert_eq!(answers(&out.stdout), whole[2..]);
}

#[test]
fn a_client_that_reads_late_gets_every_answer_in_order() {
    let world = World::new();
    let known = paired(&world);
    let count = 3000;
    let mut input = Vec::new();
    (0..count).for_each(|number| input.extend(inspecting(&numbered(number))));
    let mut child = worker(&world).spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    opened(&mut stdin, child.stdout.as_mut().unwrap(), &known);
    let sending = thread::spawn(move || stdin.write_all(&input).unwrap());
    // Far more answers than a pipe can hold, so the worker has to wait.
    thread::sleep(Duration::from_millis(300));
    assert!(child.try_wait().unwrap().is_none());
    let out = child.wait_with_output().unwrap();
    sending.join().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let answers = answers(&out.stdout);
    assert_eq!(answers.len(), count);
    for (number, answer) in answers.iter().enumerate() {
        let Reply::Error(e) = answer else {
            panic!("{answer:?}")
        };
        assert!(e.to_string().contains(numbered(number).as_str()), "{e}");
    }
}

#[test]
fn a_client_that_has_gone_is_no_error() {
    let world = World::new();
    let mut child = worker(&world).spawn().unwrap();
    drop(child.stdout.take());
    let mut stdin = child.stdin.take().unwrap();
    // The input stays open: the worker ends because nobody listens. That can take
    // more than one answer, because a process that another test starts at this very
    // moment can hold the other end for a while.
    let end = (0..300).find_map(|_| {
        let _ = stdin.write_all(&hello());
        thread::sleep(Duration::from_millis(100));
        child.try_wait().unwrap()
    });
    let _ = child.kill();
    assert_eq!(end.expect("the worker goes on").code(), Some(0));
    let mut text = String::new();
    child.stderr.unwrap().read_to_string(&mut text).unwrap();
    assert_eq!(text, "");
}

#[test]
fn output_that_fails_in_another_way_is_an_error() {
    struct Full;
    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let result = serve(&hello()[..], Full, &here(Path::new("/nowhere")), quick);
    assert_eq!(result.unwrap_err().code, ErrorCode::Internal);
    let error = Client::connect(io::empty(), Full).err().unwrap();
    assert_eq!(error.code, ErrorCode::Internal);
}

#[test]
fn a_client_believes_no_worker_that_breaks_the_rules() {
    use ErrorCode::*;
    let good = reply(&welcome(1, 0));
    let banner = b"Welcome to desk!\nLast login: today\n";
    for (bytes, code, hint) in [
        (b"".to_vec(), InvalidMessage, "without an answer"),
        ([banner, &good[..]].concat(), InvalidMessage, "login script"),
        (b"Just a moment".to_vec(), MessageTooLarge, "login script"),
        (frame(b'B', b"x"), InvalidMessage, "with B"),
        (b"J\xff\xff\xff\xff".to_vec(), MessageTooLarge, "4294967295"),
        (b"J\0\x10\0\x01".to_vec(), MessageTooLarge, "1048577"),
        (b"J\0".to_vec(), InvalidMessage, "in the middle"),
        (good[..20].to_vec(), InvalidMessage, "in the middle"),
        (hello(), UnexpectedSchema, "fleet.reply"),
        (
            reply(&Reply::Status(Box::new(status()))),
            InvalidMessage,
            "something else",
        ),
    ] {
        let error = told(&bytes);
        assert_eq!(error.code, code, "{bytes:?}: {error}");
        assert!(error.to_string().contains(hint), "{error}");
    }

    let after = |bytes: &[u8]| {
        let input = [&good[..], bytes].concat();
        let (client, _) = Client::connect(io::Cursor::new(input), io::sink()).unwrap();
        client
    };
    assert_eq!(after(b"").observe().unwrap_err().code, InvalidMessage);

    // A newer worker did answer, so nothing is in the way.
    let newer = String::from_utf8(encode(&welcome(1, 1)).unwrap()).unwrap();
    let newer = newer
        .replace("\"now_ms\"", "\"more\":1,\"now_ms\"")
        .replace(
            "fleet.reply\",\"version\":{\"major\":1,\"minor\":11}",
            "fleet.reply\",\"version\":{\"major\":1,\"minor\":12}",
        );
    let error = told(&frame(b'J', newer.as_bytes()));
    assert_eq!(error.code, UnsupportedVersion, "{error}");
    assert!(!error.to_string().contains("login"), "{error}");
    let error = after(&reply(&welcome(1, 0))).observe().unwrap_err();
    assert!(error.to_string().contains("something else"), "{error}");
    let error = after(&reply(&Reply::Status(Box::new(status()))));
    assert!({ error }.inspect(&numbered(1)).is_err());

    // The right kind of answer about another run.
    let world = World::new();
    let run = world.planned().run;
    let known = paired(&world);
    let (output, _) = served_to(&known, &inspecting(&run)[..], &world.root());
    let report = reply(&answers(&output)[2]);
    assert_eq!(after(&report).inspect(&run).unwrap().run, run);
    let error = after(&report).inspect(&numbered(1)).unwrap_err();
    assert!(error.to_string().contains("something else"), "{error}");
}

/// An answer that comes too late must not be taken for the answer to a later
/// request.
#[test]
fn a_client_does_not_go_on_after_an_answer_that_is_missing_or_wrong() {
    struct Late<R>(R, usize);
    impl<R: Read> Read for Late<R> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.1 += 1;
            match self.1 {
                // `welcome` takes three reads.
                4 => Err(io::ErrorKind::TimedOut.into()),
                _ => self.0.read(buffer),
            }
        }
    }
    let good = reply(&welcome(1, 0));
    let measured = reply(&Reply::Status(Box::new(status())));
    let refusal = reply(&Reply::Error(Error::new(ErrorCode::Busy, "later")));

    let late = io::Cursor::new([&good[..], &measured].concat());
    let (mut client, _) = Client::connect(Late(late, 0), io::sink()).unwrap();
    assert_eq!(client.observe().unwrap_err().code, ErrorCode::Internal);
    assert!(
        client
            .observe()
            .unwrap_err()
            .to_string()
            .contains("is over")
    );

    for wrong in [&frame(b'J', b"x")[..], b"J\xff\xff\xff\xff", &good] {
        let input = io::Cursor::new([&good[..], wrong, &measured].concat());
        let (mut client, _) = Client::connect(input, io::sink()).unwrap();
        assert!(
            !client
                .observe()
                .unwrap_err()
                .to_string()
                .contains("is over")
        );
        assert!(
            client
                .observe()
                .unwrap_err()
                .to_string()
                .contains("is over")
        );
    }

    // A refusal is an answer.
    let input = io::Cursor::new([good, refusal, measured].concat());
    let (mut client, _) = Client::connect(input, io::sink()).unwrap();
    assert_eq!(client.observe().unwrap_err().code, ErrorCode::Busy);
    assert!(client.observe().is_ok());
}

#[test]
fn a_failure_to_read_is_not_the_end_of_the_input() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    let (output, result) = served(hello().as_slice().chain(Broken), Path::new("/nowhere"));
    assert_eq!(result.unwrap_err().code, ErrorCode::Internal);
    assert_eq!(answers(&output).len(), 2);
}

fn status() -> Status {
    fleet::status::measured(quick, clock)
}

/// Always the same numbers (splitmix64).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, end: usize) -> usize {
        (self.next() % end.max(1) as u64) as usize
    }

    fn bytes(&mut self, most: usize) -> Vec<u8> {
        (0..self.below(most)).map(|_| self.next() as u8).collect()
    }
}

/// Mostly right messages with some damage, and sometimes only noise.
fn damaged(random: &mut Random, parts: &[Vec<u8>]) -> Vec<u8> {
    let mut stream = parts[0].clone();
    match random.below(8) {
        0 => return random.bytes(64),
        1 => stream = frame(b'J', &random.bytes(64)),
        _ => {}
    }
    for _ in 0..random.below(4) {
        stream.extend(&parts[random.below(parts.len())]);
    }
    for _ in 0..random.below(4) {
        let at = random.below(stream.len());
        let end = (at + random.below(12)).min(stream.len());
        match random.below(5) {
            0 => stream[at] = random.next() as u8,
            1 => stream[at] ^= 1 << random.below(8),
            2 => drop(stream.drain(at..end)),
            3 => stream.truncate(at),
            _ => {
                let more = random.bytes(8);
                stream.splice(at..at, more);
            }
        }
        if stream.is_empty() {
            break;
        }
    }
    stream
}

/// Does this for so many rounds, in four parts at the same time. The numbers it
/// gives are added up.
fn many(rounds: usize, work: impl Fn(&mut Random) -> [usize; 2] + Sync) -> [usize; 2] {
    let part = |seed| {
        let mut random = Random(seed);
        let counts = (0..rounds / 4).map(|_| work(&mut random));
        counts.fold([0, 0], |sum, more| [sum[0] + more[0], sum[1] + more[1]])
    };
    let part = &part;
    let parts = thread::scope(|threads| {
        let parts = [1, 2, 3, 4].map(|seed| threads.spawn(move || part(seed)));
        parts.map(|part| part.join().unwrap())
    });
    [0, 1].map(|i| parts.iter().map(|part| part[i]).sum())
}

/// A little more than one message, for what is made of it.
const MOST: usize = MAX_MESSAGE_BYTES + 128 * 1024;

/// Every conversation ends without a panic, and with an answer that can be read.
#[test]
fn random_input_does_a_worker_no_harm() {
    let seal: Seal = "0".repeat(64).parse().unwrap();
    let ask = [
        hello(),
        inspecting(&numbered(1)),
        request(&Request::Observe),
        request(&Request::Pair {
            controller: "lab".parse().unwrap(),
            nonce: Nonce::from_random([1; 32]),
            proof: seal.clone(),
        }),
        request(&Request::Authenticate { proof: seal }),
        request(&Request::Propose {
            ask: ask(),
            desired: wanted(),
        }),
        request(&Request::Objects {
            run: numbered(7),
            list: vec![Digest::of(b"x")],
        }),
        frame(b'B', b"x"),
        request(&Request::Apply {
            run: numbered(7),
            grant: Box::new(grant()),
        }),
    ];
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().join("fleet");
    let is_all = std::env::var_os("FLEET_TEST_ALL").is_some();
    let rounds = if is_all { 100_000 } else { 10_000 };
    let [good, ended] = many(rounds, |random| {
        let stream = damaged(random, &ask);
        let input = Slow::new(&stream, 1 + random.below(64));
        let ((output, result), most) = counted::most_held(|| served(input, &root));
        assert!(most < MOST, "{most}: {stream:?}");
        let answers = answers(&output);
        let good = answers.iter().any(|a| !matches!(a, Reply::Error(_)));
        if let Err(e) = &result {
            assert_eq!(e.code.exit_code(), 3, "{e}");
            assert_eq!(answers.last(), Some(&Reply::Error(e.clone())));
        }
        [good.into(), result.is_err().into()]
    });
    // Otherwise the damage is too heavy or too light to prove anything.
    assert!(good > rounds / 5 && ended > rounds / 5, "{good} {ended}");
    assert!(!root.exists());
}

#[test]
fn random_answers_do_a_client_no_harm() {
    let world = World::new();
    let run = world.planned().run;
    let known = paired(&world);
    let ask = [inspecting(&run), request(&Request::Observe)].concat();
    let (output, _) = served_to(&known, &ask[..], &world.root());
    let mut given: Vec<_> = answers(&output).iter().map(reply).collect();
    // This client did not ask for a proof.
    given.remove(1);
    let is_all = std::env::var_os("FLEET_TEST_ALL").is_some();
    let rounds = if is_all { 40_000 } else { 6_000 };
    let [welcomed, told] = many(rounds, |random| {
        let stream = damaged(random, &given);
        let input = Slow::new(&stream, 1 + random.below(64));
        let (counts, most) = counted::most_held(|| {
            let Ok((mut client, _)) = Client::connect(input, io::sink()) else {
                return [0, 0];
            };
            let report = client.inspect(&run);
            [1, (report.is_ok() || client.observe().is_ok()).into()]
        });
        assert!(most < MOST, "{most}: {stream:?}");
        counts
    });
    assert!(
        welcomed > rounds / 4 && told > rounds / 20,
        "{welcomed} {told}"
    );
    assert!(welcomed < rounds * 7 / 8, "{welcomed}");
}

#[test]
fn nothing_is_set_aside_for_a_message_that_is_too_large() {
    let read = Cell::new(0);
    struct Counted<'a>(&'a [u8], &'a Cell<usize>);
    impl Read for Counted<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let count = self.0.read(buffer)?;
            self.1.set(self.1.get() + count);
            Ok(count)
        }
    }
    for length in [MAX_MESSAGE_BYTES as u32 + 1, 1 << 31, u32::MAX] {
        read.set(0);
        let stream = [b"J", &length.to_be_bytes()[..], &[b' '; 5000]].concat();
        let input = Counted(&stream, &read);
        let ((_, result), most) = counted::most_held(|| served(input, Path::new("/nowhere")));
        assert_eq!(result.unwrap_err().code, ErrorCode::MessageTooLarge);
        assert!(most < 64 * 1024, "{most} bytes for a length of {length}");
        assert_eq!(read.get(), 5);
    }
    // The largest one that is allowed is read, and refused for what is in it.
    let spaces = frame(b'J', &vec![b' '; MAX_MESSAGE_BYTES]);
    let (output, result) = served(&spaces[..], Path::new("/nowhere"));
    assert_eq!(result, Ok(()));
    assert_eq!(code_of(&answers(&output)[0]), ErrorCode::InvalidMessage);
}

#[test]
fn it_takes_no_arguments_and_errors_leave_standard_output_alone() {
    let world = World::new();
    for args in [
        &["worker", "desk"][..],
        &["worker", "--json"],
        &["--json", "worker"],
        &["worker", "--", "--json"],
        &["worker", "--port", "22"],
    ] {
        let out = world.fleet(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(stderr(&out).starts_with("fleet: "), "{args:?}");
    }
    assert!(!world.root().exists());
}

/// The rules that the tests above rely on do stop a program.
#[cfg(target_os = "macos")]
#[test]
fn the_confinement_works() {
    let world = World::new();
    let mark = world.path("mark");
    let write = format!("echo > {}", mark.display());
    for (script, works) in [
        ("exit 0", true),
        (&write, false),
        ("exit 0 & wait", false),
        ("exec /bin/ls", false),
    ] {
        let mut command = confined(&world, "/bin/dash");
        let out = command.args(["-c", script]).output().unwrap();
        assert_eq!(out.status.success(), works, "{script}: {out:?}");
        assert!(works || out.status.code().is_none(), "{script}: {out:?}");
    }
    assert!(!fs::exists(mark).unwrap());
}

/// The same proof for Linux, from the system calls.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs strace"]
fn it_starts_nothing_opens_no_connection_and_writes_no_file() {
    let world = World::new();
    let run = world.planned().run;
    let known = paired(&world);
    let folder = tempfile::tempdir().unwrap();
    let log = folder.path().join("log");
    let plain = world.command(&[]);
    let mut command = Command::new("/usr/bin/strace");
    command
        .args(["-f", "-e"])
        .arg("trace=%process,%network,%file,clone3,ftruncate,fallocate")
        .arg("-o")
        .arg(&log)
        .args([env!("CARGO_BIN_EXE_fleet"), "worker"])
        .env_clear()
        .envs(plain.get_envs().filter_map(|(n, v)| Some((n, v?))))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let shell = frame(b'J', b"touch mark");
    let observe = request(&Request::Observe);
    let input = [inspecting(&run), observe, shell, b"exit\n".into()].concat();
    let out = talk(command, Some(&known), &input);
    assert_eq!(out.status.code(), Some(3), "{out:?}");
    assert_eq!(answers(&out.stdout).len(), 6);
    let log = fs::read_to_string(&log).unwrap();
    assert_eq!(log.matches("execve(").count(), 1, "{log}");
    assert!(log.contains("openat("), "{log}");
    for call in [
        "clone",
        "fork(",
        "socket",
        "connect(",
        "bind(",
        "listen(",
        "mkdir",
        "rename",
        "unlink",
        "symlink",
        "link(",
        "linkat(",
        "chmod",
        "chown",
        "truncate",
        "fallocate",
        "utime",
        "O_WRONLY",
        "O_RDWR",
        "O_CREAT",
        "O_TRUNC",
    ] {
        // Reading where a link leads to is fine.
        let used = log.replace("readlink", "").contains(call);
        assert!(!used, "{call} in {log}");
    }
}
