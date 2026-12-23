//! `ps`. It may see the processes of all users, which Fleet itself may not.

use std::time::Duration;

use super::Process;
use crate::error::{Error, ErrorCode};
use crate::model::{Millis, Problems};
use crate::tool::Tool;

/// `ucomm` is the name that the system keeps. `comm` and `args` come from the process
/// itself, and can hold what it was started with.
const FIELDS: &str = "pid=,ppid=,uid=,rss=,%cpu=,etime=,user=,ucomm=";

pub fn processes(at: Millis, problems: &mut Problems) -> Result<Vec<Process>, Error> {
    let tool = Tool::new("/bin/ps").args(["-A", "-ww", "-o", FIELDS]);
    let output = tool.limit(Duration::from_secs(8)).run()?.success()?;
    let mut processes = parse(&String::from_utf8_lossy(&output), at, problems)?;
    let own = std::process::id();
    processes.retain(|process| process.parent != own || process.name != "ps");
    Ok(processes)
}

/// Anybody can start a program with a line break in its name. That may not hide all
/// others.
fn parse(text: &str, at: Millis, problems: &mut Problems) -> Result<Vec<Process>, Error> {
    let mut processes = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match process(line, at) {
            Some(process) => processes.push(process),
            None => problems.add(strange("ps gave a line that Fleet does not understand")),
        }
    }
    // Itself, at least.
    match processes.is_empty() {
        true => Err(strange("ps gave an answer that Fleet does not understand")),
        false => Ok(processes),
    }
}

fn strange(message: &str) -> Error {
    Error::new(ErrorCode::Internal, message)
}

fn process(line: &str, at: Millis) -> Option<Process> {
    let mut rest = line;
    let mut next = || {
        let (word, more) = rest.trim_start().split_once(char::is_whitespace)?;
        rest = more;
        Some(word)
    };
    let (pid, parent, uid) = (next()?, next()?, next()?);
    let (memory, cpu, age, user) = (next()?, next()?, next()?, next()?);
    let age = seconds(age)?.checked_mul(1000)?;
    Some(Process {
        pid: pid.parse().ok()?,
        parent: parent.parse().ok()?,
        uid: user_id(uid)?,
        // Without a name it gives the number.
        user: Some(user.to_owned()).filter(|user| user != uid),
        // The name can hold spaces.
        name: rest.trim().to_owned(),
        cpu_permille: Some(permille(cpu)?),
        memory_bytes: memory.parse::<u64>().ok()?.checked_mul(1024)?,
        started_at_ms: at.checked_sub(age),
    })
}

/// `ps` writes the highest ones as negative numbers: `nobody` is -2.
fn user_id(text: &str) -> Option<u32> {
    let id = text.parse::<i64>().ok()?;
    let id = if id < 0 { id + (1 << 32) } else { id };
    id.try_into().ok()
}

/// A percentage with one digit behind the point.
fn permille(text: &str) -> Option<u32> {
    let (whole, tenths) = text.split_once('.')?;
    let is_digit = tenths.len() == 1;
    let tenths = tenths.parse::<u32>().ok().filter(|_| is_digit)?;
    whole
        .parse::<u32>()
        .ok()?
        .checked_mul(10)?
        .checked_add(tenths)
}

/// `[[days-]hours:]minutes:seconds`.
fn seconds(text: &str) -> Option<u64> {
    let (days, time) = match text.split_once('-') {
        Some((days, time)) => (days.parse().ok()?, time),
        None => (0_u64, text),
    };
    let mut total = days;
    let mut parts: Vec<u64> = Vec::new();
    for part in time.split(':') {
        parts.push(part.parse().ok()?);
    }
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    parts.resize(3, 0);
    if time.split(':').count() == 2 {
        parts.rotate_right(1);
    }
    for (part, size) in parts.into_iter().zip([24, 60, 60]) {
        total = total.checked_mul(size)?.checked_add(part)?;
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_reads_one_process_from_each_line() {
        let text = "    1     0     0  14096   0.3 68-22:16:11 root             launchd\n\
                    98805     1   501 262144 101.5       05:07 alice            Example Helper\n";
        let at = 10_000_000_000;
        let mut problems = Problems::default();
        let processes = parse(text, at, &mut problems).unwrap();
        assert_eq!(problems, Problems::default());
        assert_eq!(
            processes,
            [
                Process {
                    pid: 1,
                    parent: 0,
                    uid: 0,
                    user: Some("root".into()),
                    name: "launchd".into(),
                    cpu_permille: Some(3),
                    memory_bytes: 14096 * 1024,
                    started_at_ms: Some(at - 5_955_371_000),
                },
                Process {
                    pid: 98805,
                    parent: 1,
                    uid: 501,
                    user: Some("alice".into()),
                    name: "Example Helper".into(),
                    cpu_permille: Some(1015),
                    memory_bytes: 256 << 20,
                    started_at_ms: Some(at - 307_000),
                },
            ]
        );
    }

    #[test]
    fn the_number_of_nobody_is_not_negative() {
        assert_eq!(user_id("-2"), Some(4_294_967_294));
        assert_eq!(user_id("501"), Some(501));
        assert_eq!(user_id("4294967296"), None);
        assert_eq!(user_id("-4294967297"), None);
    }

    #[test]
    fn an_age_can_have_days_and_hours() {
        for (text, expected) in [
            ("00:00", Some(0)),
            ("05:07", Some(307)),
            ("01:00:01", Some(3601)),
            ("2-00:00:03", Some(172_803)),
            ("7", None),
            ("1:2:3:4", None),
            ("x:01", None),
        ] {
            assert_eq!(seconds(text), expected, "{text}");
        }
    }

    #[test]
    fn an_answer_in_another_form_is_no_empty_list() {
        for text in ["", "PID COMMAND\n", "1 0 0 14096 0,3 00:01 root launchd\n"] {
            let error = parse(text, 0, &mut Problems::default()).unwrap_err();
            assert_eq!(error.code, ErrorCode::Internal);
        }
    }

    #[test]
    fn a_name_with_a_line_break_hides_no_other_process() {
        let text = "1 0 0 14096 0.3 00:01 root launchd\n\
                    2 1 501 14096 0.3 00:01 alice two\nlines\n\
                    3 1 502 14096 0.3 00:01 502 example\n";
        let mut problems = Problems::default();
        let processes = parse(text, 5000, &mut problems).unwrap();
        let short: Vec<_> = processes
            .iter()
            .map(|p| (&*p.name, p.user.as_deref()))
            .collect();
        let expected = [
            ("launchd", Some("root")),
            ("two", Some("alice")),
            ("example", None),
        ];
        assert_eq!(short, expected);
        assert_ne!(problems, Problems::default());
    }
}
