use std::fmt::Write as _;

use fleet::error::{Error, printable};
use fleet::look::{Question, Seen};
use fleet::model::Wish;
use fleet::services::{Container, Origin, Service, ServiceState, Services, Units};
use lexopt::{Arg, Parser, ValueExt as _};

use super::look::{Place, ask, fit, state};
use super::operate::{How, carry_out};
use super::{Reply, usage};

/// `fleet services` and `fleet services stop`.
pub fn run(mut args: Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut is_all) = (Place::default(), false);
    let mut is_first = true;
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Value(action) if is_first && action == "stop" => return stop(args, json),
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Long("all") => is_all = true,
            other => return Err(usage(other.unexpected())),
        }
        is_first = false;
    }
    ask(place, &Question::Services, json, |seen, title| {
        let Seen::Services(services) = seen else {
            return Err(fleet::look::mixed_up());
        };
        let mut reply = Reply::new(&services, title.to_owned() + &text(&services, is_all))?;
        let has_failed = [
            services.system.has_failed(),
            services.user.has_failed(),
            services.docker.has_failed(),
        ];
        reply.exit = u8::from(has_failed.contains(&true));
        Ok(reply)
    })
}

fn stop(mut args: Parser, json: bool) -> Result<Reply, Error> {
    let (mut place, mut how, mut containers) = (Place::default(), How::default(), Vec::new());
    while let Some(arg) = args.next().map_err(usage)? {
        match arg {
            Arg::Long("target") => place.target(&mut args)?,
            Arg::Long("config") => place.config(&mut args)?,
            Arg::Long("dry-run") => how.dry_run()?,
            Arg::Long("yes") => how.yes(&mut args)?,
            Arg::Value(name) => containers.push(name.string().map_err(usage)?),
            other => return Err(usage(other.unexpected())),
        }
    }
    if containers.is_empty() {
        return Err(usage("expected 'fleet services stop NAME...'"));
    }
    let wish = Wish::StopContainers { containers };
    carry_out(place, &wish, &how, json)
}

/// What somebody put there and that runs or went wrong. The rest is only counted,
/// because a computer has hundreds that nobody looks for.
fn text(services: &Services, is_all: bool) -> String {
    let mut text = String::new();
    if let Some(docker) = services.docker.data() {
        let rows = docker.containers.iter();
        let rows = rows.filter(|c| is_all || c.is_running).map(container);
        let rest = |hidden| format!("{hidden} more do not run");
        table(
            &mut text,
            "Docker",
            rows.collect(),
            (docker.containers.len(), docker.containers_left_out),
            rest,
        );
    }
    for (title, source) in [
        ("Services of this user", &services.user),
        ("Services of the computer", &services.system),
    ] {
        let Some(units) = source.data() else { continue };
        let is_shown =
            |s: &&Service| is_all || s.origin == Origin::Other && s.state != ServiceState::Idle;
        let rows = units.services.iter().filter(is_shown).map(service);
        let rest = |hidden| hidden_units(units, hidden);
        let all = (units.services.len(), units.services_left_out);
        table(&mut text, title, rows.collect(), all, rest);
    }
    let states = [
        state("Docker", &services.docker),
        state("Services of this user", &services.user),
        state("Services of the computer", &services.system),
    ];
    let states = states.concat();
    if !text.is_empty() && !states.is_empty() {
        text.push('\n');
    }
    text + &states
}

fn hidden_units(units: &Units, hidden: usize) -> String {
    let count = |origin| {
        let all = units.services.iter();
        let running = |s: &&Service| s.origin == origin && s.state == ServiceState::Running;
        all.filter(running).count()
    };
    let (system, apps) = (count(Origin::System), count(Origin::App));
    let apps = match apps {
        0 => String::new(),
        1 => ", 1 app that is open".into(),
        apps => format!(", {apps} apps that are open"),
    };
    let rest = hidden.saturating_sub(system + count(Origin::App));
    format!("{system} of the system run{apps}, and {rest} others do not run")
}

fn table(
    text: &mut String,
    title: &str,
    rows: Vec<[String; 3]>,
    (all, left_out): (usize, u32),
    rest: impl Fn(usize) -> String,
) {
    if !text.is_empty() {
        text.push('\n');
    }
    let _ = writeln!(text, "{} {:<14}  Details", fit(title, 40), "State");
    let hidden = all - rows.len();
    if rows.is_empty() && hidden == 0 && left_out == 0 {
        text.push_str("(nothing)\n");
    }
    for [name, state, details] in rows {
        let line = format!("{} {:<14}  {details}", fit(&name, 40), state);
        let _ = writeln!(text, "{}", line.trim_end());
    }
    if hidden > 0 {
        let _ = writeln!(text, "Not shown: {}. --all shows them.", rest(hidden));
    }
}

fn container(container: &Container) -> [String; 3] {
    let ports = container.ports.iter().map(|port| match port.is_local {
        true => format!("127.0.0.1:{}", port.port),
        false => format!(":{}", port.port),
    });
    let mut details = vec![printable(&container.image)];
    details.extend(ports);
    [
        printable(&container.name),
        printable(&container.status),
        details.join("  "),
    ]
}

fn service(service: &Service) -> [String; 3] {
    let (state, details) = match (service.state, service.pid, service.last_exit) {
        (ServiceState::Running, Some(pid), _) => ("running", format!("process {pid}")),
        (ServiceState::Running, None, _) => ("running", String::new()),
        (ServiceState::Failed, _, Some(code)) => ("failed", format!("ended with {code}")),
        (ServiceState::Failed, ..) => ("failed", String::new()),
        (ServiceState::Idle, ..) => ("idle", String::new()),
    };
    [printable(&service.name), state.into(), details]
}
