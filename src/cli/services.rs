use std::fmt::Write as _;

use fleet::error::{Error, printable};
use fleet::look::{Question, Seen};
use fleet::model::Wish;
use fleet::services::{
    Container, Origin, Service, ServiceState, Services, Timer, TimerState, TimerUnits, Units,
};
use lexopt::{Arg, Parser, ValueExt as _};

use super::look::{Place, ask, fit, since, state, until};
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
        let services = services.judged();
        let mut reply = Reply::new(&services, title.to_owned() + &text(&services, is_all))?;
        let timers = services.timers.as_ref();
        let has_failed = [
            services.system.has_failed(),
            services.user.has_failed(),
            services.docker.has_failed(),
            timers.is_some_and(|timers| timers.system.has_failed() || timers.user.has_failed()),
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
            Arg::Long("review") => how.review(json)?,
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
    let mut states = vec![
        state("Docker", &services.docker),
        state("Services of this user", &services.user),
        state("Services of the computer", &services.system),
    ];
    let timers = services.timers.iter();
    for (title, source) in timers.flat_map(|timers| {
        [
            ("Timers of this user", &timers.user),
            ("Timers of the computer", &timers.system),
        ]
    }) {
        states.push(state(title, source));
        let Some(units) = source.data() else { continue };
        let is_shown = |t: &&Timer| {
            is_all || t.origin == Origin::Other && (is_on(t) || t.state == TimerState::Failed)
        };
        let rows = units.timers.iter().filter(is_shown);
        let rows = rows.map(|one| timer(one, services.now_ms));
        let rest = |hidden| hidden_timers(units, hidden);
        let all = (units.timers.len(), units.timers_left_out);
        table(&mut text, title, rows.collect(), all, rest);
    }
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

/// It goes off again, as far as anybody knows.
fn is_on(timer: &Timer) -> bool {
    matches!(timer.state, TimerState::Running | TimerState::Waiting)
}

fn hidden_timers(units: &TimerUnits, hidden: usize) -> String {
    let on = |t: &&Timer| t.origin == Origin::System && is_on(t);
    let system = units.timers.iter().filter(on).count();
    let rest = hidden.saturating_sub(system);
    format!("{system} of the system are on, and {rest} others do not go off again")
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

fn timer(timer: &Timer, now_ms: u64) -> [String; 3] {
    let state = match timer.state {
        TimerState::Running => "running",
        TimerState::Waiting => "waiting",
        TimerState::Failed => "failed",
        TimerState::Elapsed => "elapsed",
        TimerState::Idle => "idle",
    };
    let mut details = Vec::new();
    details.extend(timer.next_ms.map(|at| until(now_ms, at)));
    details.extend(
        timer
            .last_ms
            .map(|at| format!("last {}", since(now_ms, at))),
    );
    // Mostly the service with the same name.
    let starts = timer.starts.as_deref();
    let starts = starts.filter(|starts| starts.strip_suffix(".service") != Some(&timer.name));
    details.extend(starts.map(|starts| format!("starts {}", printable(starts))));
    [printable(&timer.name), state.into(), details.join("  ")]
}

#[cfg(test)]
mod tests {
    use fleet::contract::decode;

    use super::*;

    fn promised() -> Services {
        decode(include_bytes!("../../tests/client/services.json")).unwrap()
    }

    #[test]
    fn timers_are_shown_like_services() {
        let short = text(&promised(), false);
        let (_, timers) = short.split_once("\nTimers of the computer").unwrap();
        let lines: Vec<Vec<_>> = timers
            .lines()
            .skip(1)
            .map(|line| line.split_whitespace().collect())
            .collect();
        let lines: Vec<_> = lines.iter().map(|words| words.join(" ")).collect();
        assert_eq!(
            lines[..5],
            [
                "index running last 5 min ago starts example-index.service",
                "backup waiting in 3 h last 21 h ago",
                "broken failed last 2 days ago",
                "Not shown: 1 of the system are on, and 1 others do not go off again. \
                 --all shows them.",
                "",
            ],
            "{short}"
        );
        assert!(short.contains("\nTimers of this user: not on this computer\n"));
        let all = text(&promised(), true);
        assert!(all.contains("systemd-tmpfiles-clean") && all.contains("elapsed"));
        assert!(!all.contains("Not shown"), "{all}");
    }

    #[test]
    fn a_computer_that_says_nothing_about_timers_gets_no_word_about_them() {
        let services = Services {
            timers: None,
            ..promised()
        };
        for is_all in [false, true] {
            let text = text(&services, is_all);
            assert!(!text.to_lowercase().contains("timer"), "{text}");
        }
    }

    #[test]
    fn a_moment_that_has_come_is_now() {
        let mut one = promised().timers.unwrap().system.data().unwrap().timers[1].clone();
        one.name = "back\u{1b}up".into();
        (one.next_ms, one.last_ms, one.starts) = (Some(5), None, None);
        let [name, _, details] = timer(&one, 6);
        assert_eq!(details, "now");
        assert!(!name.contains('\u{1b}'));
    }
}
