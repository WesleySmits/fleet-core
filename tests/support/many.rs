//! More computers than two, of which only the first two have to work.

use std::fs;
use std::net::SocketAddr;

use fleet::contract::{decode, encode};
use fleet::model::Millis;
use fleet::overview::{Computer, Overview};
use fleet::remote;
use fleet::version::platform;

use crate::route::{LIMIT, Two, test_program};
use crate::talk::offered_as;
use crate::world::World;

/// A controller `desk` with `laptop`, which works, and others that are added.
pub struct Many {
    pub two: Two,
    pub targets: String,
}

impl Many {
    pub fn new() -> Self {
        let two = Two::new();
        two.pair();
        let targets = format!(
            "[targets.desk]\nplatform = \"{}\"\ntransport = \"local\"\n\n",
            platform()
        );
        let many = Self { two, targets };
        many.configure();
        many
    }

    pub fn configure(&self) {
        let profiles = "[profiles.work]";
        let more = format!("{}{profiles}", self.targets);
        self.two.configure(&[(profiles, &more)]);
    }

    /// A target behind this host, which is paired unless a test undoes that.
    pub fn add(&mut self, name: &str, host: &str) {
        self.add_with(name, host, "fleet");
        let mut paired = self.two.paired().unwrap();
        paired.enrolment.target.id = name.parse().unwrap();
        self.write(&format!("paired/{name}.json"), &encode(&paired).unwrap());
    }

    pub fn add_with(&mut self, name: &str, host: &str, fleet: &str) {
        self.targets += &format!(
            "[targets.{name}]\nplatform = \"{}\"\ntransport = \"ssh\"\nssh = \"{host}\"\n\
             fleet = \"{}\"\nssh_config = \"{}\"\nprofiles = [\"work\"]\n\
             [targets.{name}.products.codex]\nskills = \"{}\"\n\n",
            platform(),
            self.two.ssh(fleet).display(),
            self.two.ssh("config").display(),
            self.two.laptop.path("skills").display()
        );
        self.configure();
    }

    /// The same, where `ssh` finds this address.
    pub fn add_at(&mut self, name: &str, address: SocketAddr) {
        let path = self.two.ssh("config");
        let old = fs::read_to_string(&path).unwrap();
        let (host, port) = (address.ip(), address.port());
        let own = format!("Host {name}\nHostName {host}\nPort {port}\nProxyCommand none\n\n");
        fs::write(path, own + &old).unwrap();
        self.add(name, name);
    }

    /// A complete installation behind the same `sshd`, which stops saying anything
    /// when it has to measure.
    pub fn add_halfway(&mut self, name: &str) -> World {
        let world = World::new();
        fs::remove_dir(world.path("skills")).unwrap();
        fs::create_dir(world.path("skills")).unwrap();
        let (folder, helper) = (self.two.ssh(""), format!("fleet-{name}"));
        let line = format!(
            "FLEET_HOME={} TEST_WORKER=2 exec {} --skip {}",
            world.root().display(),
            test_program(),
            folder.display()
        );
        self.two.script(&helper, &line);
        self.add_with(name, "desk", &helper);
        let skills = |world: &World| world.path("skills").to_str().unwrap().to_owned();
        let (theirs, ours) = (skills(&self.two.laptop), skills(&world));
        let at = self.targets.rfind(&theirs).unwrap();
        self.targets.replace_range(at..at + theirs.len(), &ours);
        self.configure();
        let offer = offered_as(&world, name, "alice");
        self.two.hide(offer.code.shown());
        let (root, id) = (self.two.desk.root(), name.parse().unwrap());
        remote::accept(&root, &self.two.desired(), &id, &offer.code, LIMIT).unwrap();
        world
    }

    pub fn write(&self, path: &str, bytes: &[u8]) {
        self.two.desk.store().replace(path, bytes).unwrap();
    }

    pub fn ask(&self, args: &[&str]) -> (Option<i32>, Overview) {
        let out = self.two.fleet(&self.two.desk, args);
        let overview = decode(&out.stdout).unwrap_or_else(|e| panic!("{e} {out:?}"));
        (out.status.code(), overview)
    }
}

pub fn named<'a>(overview: &'a Overview, name: &str) -> &'a Computer {
    let is_it = |c: &&Computer| c.target.as_ref().is_some_and(|id| id.as_str() == name);
    overview.computers.iter().find(is_it).unwrap()
}

pub fn measured_at(computer: &Computer) -> Option<Millis> {
    Some(computer.cpu.reading.last_good.as_ref()?.measured_at_ms)
}
