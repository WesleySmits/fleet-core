//! The bytes of a conversation with a worker, and what a paired controller says.
//! Written out here, so that a change of the format in Fleet is noticed.

use std::cell::RefCell;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::Mutex;

use fleet::contract::{Message, Version, decode, digest, encode};
use fleet::error::Error;
use fleet::look::Here;
use fleet::measure::clock;
use fleet::model::*;
use fleet::pair;
use fleet::worker::{Client, Opening, Reply, Request, Welcome};

use crate::terminal::Done;
use crate::world::*;

pub const PROGRAM: &str = env!("CARGO_PKG_VERSION");

pub fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let length = (payload.len() as u32).to_be_bytes();
    [&[kind], &length[..], payload].concat()
}

pub fn request(request: &Request) -> Vec<u8> {
    frame(b'J', &encode(request).unwrap())
}

pub fn reply(reply: &Reply) -> Vec<u8> {
    frame(b'J', &encode(reply).unwrap())
}

/// A worker in this process, with this state folder and no home folder.
pub fn here(root: &Path) -> Here<'_> {
    Here {
        root,
        home: None,
        clock,
        places: None,
    }
}

/// Without a pairing.
pub fn hello() -> Vec<u8> {
    speaking(1, 0, PROGRAM)
}

pub fn speaking(major: u32, minor: u32, program: &str) -> Vec<u8> {
    let protocol = Version { major, minor };
    let program = program.into();
    request(&Request::Hello {
        protocol,
        program,
        session: None,
    })
}

/// Every answer in this output. Nothing else may be in it.
pub fn answers(mut output: &[u8]) -> Vec<Reply> {
    let mut all = Vec::new();
    while !output.is_empty() {
        assert_eq!(output[0], b'J', "{output:?}");
        let length = u32::from_be_bytes(output[1..5].try_into().unwrap()) as usize;
        all.push(decode(&output[5..5 + length]).unwrap());
        output = &output[5 + length..];
    }
    all
}

/// Offers what the configuration of this world is about.
pub fn offered(world: &World) -> Offer {
    offered_as(world, "desk", "alice")
}

pub fn offered_as(world: &World, target: &str, owner: &str) -> Offer {
    let folder = world.path("skills").to_str().unwrap().to_owned();
    let folders = [("codex".parse().unwrap(), folder)].into();
    let (target, owner) = (target.parse().unwrap(), owner.parse().unwrap());
    let none = Default::default();
    let enrolment = pair::prepare(
        &world.root(),
        &target,
        &owner,
        &folders,
        &none,
        &Change::ALL,
    );
    let enrolment = enrolment.unwrap();
    pair::offer(&world.root(), enrolment, clock).unwrap()
}

/// Lets a controller with the name `lab` accept this offer.
pub fn accepted(world: &World, code: &Code) -> Result<Paired, Error> {
    let mut command = world.command(&["worker"]);
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let (output, input) = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    let (mut client, welcome) = Client::connect(output, input).unwrap();
    let paired = client.pair(&welcome, &"lab".parse().unwrap(), code);
    drop(client);
    assert_eq!(child.wait().unwrap().code(), Some(0));
    paired
}

pub fn paired(world: &World) -> Paired {
    accepted(world, &offered(world).code).unwrap()
}

/// What one controller says and proves in one conversation.
pub struct Voice<'a> {
    pub paired: &'a Paired,
    pub nonce: Nonce,
}

impl<'a> Voice<'a> {
    pub fn new(paired: &'a Paired, nonce: u8) -> Self {
        Self {
            paired,
            nonce: Nonce::from_random([nonce; 32]),
        }
    }

    pub fn hello(&self) -> Vec<u8> {
        request(&Request::Hello {
            protocol: Version { major: 1, minor: 0 },
            program: PROGRAM.into(),
            session: Some(Opening {
                pairing: self.paired.enrolment.pairing.clone(),
                nonce: self.nonce.clone(),
            }),
        })
    }

    pub fn exchange(&self, welcome: &Welcome) -> Exchange {
        let session = Session {
            pairing: self.paired.enrolment.pairing.clone(),
            target: self.paired.enrolment.target.clone(),
            platform: welcome.platform.clone(),
            now_ms: welcome.now_ms,
        };
        Exchange {
            controller: self.nonce.clone(),
            target: welcome.nonce.clone(),
            agreed: digest(&session).unwrap(),
        }
    }

    pub fn authenticate(&self, welcome: &Welcome) -> Vec<u8> {
        let exchange = self.exchange(welcome);
        let proof = exchange.seal(&self.paired.secret, Purpose::Authenticate);
        request(&Request::Authenticate { proof })
    }
}

/// Says hello, proves who it is once the worker has welcomed it, and then says
/// the rest. Everything in one thread, so it needs a worker in this process.
pub struct Scripted<'a, R> {
    voice: Voice<'a>,
    given: Rc<RefCell<Vec<u8>>>,
    now: io::Cursor<Vec<u8>>,
    is_greeted: bool,
    rest: R,
}

/// The two streams for that worker, and everything that it answers.
pub fn scripted<R: Read>(
    paired: &Paired,
    rest: R,
) -> (Scripted<'_, R>, Shared, Rc<RefCell<Vec<u8>>>) {
    let given = Rc::new(RefCell::new(Vec::new()));
    let voice = Voice::new(paired, 1);
    let input = Scripted {
        now: io::Cursor::new(voice.hello()),
        voice,
        given: given.clone(),
        is_greeted: false,
        rest,
    };
    (input, Shared(given.clone()), given)
}

pub struct Shared(Rc<RefCell<Vec<u8>>>);

impl Write for Shared {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<R: Read> Read for Scripted<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.now.read(buffer)?;
        if count > 0 {
            return Ok(count);
        }
        if !self.is_greeted {
            self.is_greeted = true;
            let Reply::Welcome(welcome) = &answers(&self.given.borrow())[0] else {
                panic!("no welcome")
            };
            self.now = io::Cursor::new(self.voice.authenticate(welcome));
            return self.now.read(buffer);
        }
        self.rest.read(buffer)
    }
}

/// One frame from a worker in another process.
pub fn next(output: &mut impl Read) -> Vec<u8> {
    let mut head = [0; 5];
    output.read_exact(&mut head).unwrap();
    let mut payload = vec![0; u32::from_be_bytes(head[1..].try_into().unwrap()) as usize];
    output.read_exact(&mut payload).unwrap();
    [&head[..], &payload].concat()
}

/// Says hello as this controller and proves it. Gives the bytes of both answers.
pub fn opened(input: &mut impl Write, output: &mut impl Read, paired: &Paired) -> Vec<u8> {
    let voice = Voice::new(paired, 1);
    input.write_all(&voice.hello()).unwrap();
    let mut given = next(output);
    let Reply::Welcome(welcome) = &answers(&given)[0] else {
        panic!("{given:?}")
    };
    input.write_all(&voice.authenticate(welcome)).unwrap();
    given.extend(next(output));
    assert_eq!(answers(&given)[1], Reply::Authenticated);
    given
}

#[allow(dead_code)]
pub fn worker(world: &World) -> Command {
    let mut command = world.command(&["worker"]);
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    command
}

/// What a program printed, and every code and secret there ever was. The first
/// may hold none of the second.
#[derive(Default)]
pub struct Hidden {
    printed: Mutex<Vec<String>>,
    hidden: Mutex<Vec<String>>,
}

impl Hidden {
    pub fn print(&self, text: String) {
        self.printed.lock().unwrap().push(text);
    }

    /// Nothing may print this from now on.
    pub fn hide(&self, text: String) {
        let mut hidden = self.hidden.lock().unwrap();
        hidden.push(text.replace('-', ""));
        hidden.push(text);
    }

    /// The secret in this file, if there is one at this moment.
    pub fn hide_stored(&self, file: PathBuf) {
        let text = fs::read_to_string(file).unwrap_or_default();
        if let Some((_, rest)) = text.split_once("\"secret\":\"") {
            self.hide(rest[..64].into());
        }
    }

    /// A screen, except for the one place where a code has to be seen.
    pub fn print_screen(&self, done: &Done) {
        let lines = done.screen.lines();
        let screen: Vec<_> = lines.filter(|line| !line.starts_with("Code: ")).collect();
        self.print(screen.join("\n"));
        self.print(String::from_utf8(done.stdout.clone()).unwrap());
    }

    pub fn check(&self) {
        let hidden = self.hidden.lock().unwrap();
        for text in self.printed.lock().unwrap().iter() {
            for hidden in hidden.iter() {
                assert!(!text.contains(hidden), "{hidden} in {text}");
            }
        }
    }
}

pub fn codes(done: &Done) -> Vec<&str> {
    let lines = done.screen.lines();
    lines.filter_map(|l| l.strip_prefix("Code: ")).collect()
}

pub fn offer_args(target: &World) -> Vec<String> {
    let folder = target.path("skills");
    let product = format!("codex={}", folder.display());
    let args = ["pair", "offer", "--target", "laptop", "--owner", "alice"];
    let mut args = args.map(String::from).to_vec();
    args.extend(["--product".into(), product, "--allow-changes".into()]);
    args
}

pub fn stored_offer(target: &World) -> Option<Offer> {
    let bytes = fs::read(target.root().join("offer.json")).ok()?;
    Some(decode(&bytes).unwrap())
}

/// Changes one of Fleet's own documents, like somebody with an editor.
pub fn edit<T: Message>(path: &Path, change: impl FnOnce(&mut T)) {
    let mut value: T = decode(&fs::read(path).unwrap()).unwrap();
    change(&mut value);
    fs::write(path, encode(&value).unwrap()).unwrap();
}

pub fn stored_pairing(target: &World) -> Option<Pairing> {
    let bytes = fs::read(target.root().join("pairing.json")).ok()?;
    Some(decode(&bytes).unwrap())
}
