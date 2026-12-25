//! What is on a computer before Fleet can answer there: one script, which only reads. All
//! that it says comes from the other side, so it is checked before anybody uses it.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::contract::decode;
use crate::error::{Error, ErrorCode};
use crate::measure::about::boot;
use crate::model::{Nonce, OwnerId, PairingId, ProductId, TargetId};
use crate::pair::{Machine, Present};
use crate::plan::random;
use crate::products::Product;
use crate::remote::LIMIT;
use crate::ssh::{self, Way};
use crate::version::ProgramVersion;

pub(super) const SCRIPT: &str = include_str!("look.sh");

/// The most characters of a text that is only there to show.
const MAX_SHOWN: usize = 100;

/// So that a person sees whether it is the right computer. The texts come from there.
/// Quote them before you show them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Facts {
    pub name: String,
    pub model: String,
    pub system: String,
    pub user: String,
    /// Without symbolic links.
    pub home: String,
}

/// Where a product is there, without symbolic links.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    pub skills: String,
    pub instructions: Option<String>,
}

/// What is at the path of Fleet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Program {
    Missing,
    /// Something that is not Fleet.
    Foreign,
    /// `None` if it does not say which version it is.
    Fleet(Option<ProgramVersion>),
}

#[derive(Clone, Debug)]
pub struct Seen {
    pub facts: Facts,
    /// `Err` with what it is instead of one that Fleet runs on.
    pub platform: Result<String, String>,
    pub products: BTreeMap<ProductId, Place>,
    /// Products that use the same folder as another one, which can only be there once.
    pub doubles: Vec<(ProductId, ProductId)>,
    /// Where Fleet is or has to come.
    pub path: String,
    pub program: Program,
    /// What Fleet there says about its version, as it says it.
    pub said: String,
    /// Something else decides what is at the path of Fleet.
    pub is_managed: bool,
    /// The folder around Fleet in which another user can write.
    pub open: Option<String>,
    /// The name and the owner that this computer has already.
    pub identity: Option<(TargetId, OwnerId)>,
    pub present: Present,
    pub controller: Option<TargetId>,
    /// Which computer it is, whatever its name.
    pub machine: Machine,
    /// The program that asks runs on it too, for the same user.
    pub is_here: bool,
    /// The shell there prints a text of its own before the answer.
    pub is_noisy: bool,
}

/// Looks for these products, and for Fleet at this path or else at the usual one.
pub fn look(way: Way<'_>, fleet: Option<&str>, products: &[Product]) -> Result<Seen, Error> {
    let marker = String::from(Nonce::from_random(random()?));
    let mut input = format!(
        "marker={marker} fleet={}\n",
        word(fleet.unwrap_or_default())
    );
    input += SCRIPT;
    // On one line, because a shell reads one line at a time. So it reads the end of this
    // before anything in it can take the rest of the input.
    input += "look";
    for product in products {
        let file = product.instructions.as_deref().unwrap_or_default();
        for text in [
            product.name.as_str(),
            &product.folder,
            &product.skills,
            file,
        ] {
            input.push(' ');
            input += &word(text);
        }
    }
    input += " </dev/null; exit\n";
    ssh::ask(way, "/bin/sh", input.as_bytes(), LIMIT, |answer| {
        read(answer, &marker, products)
    })
}

/// One word for a shell, whatever is in it.
pub(super) fn word(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn wrong(what: &str) -> Error {
    let message = format!(
        "the computer there did not say how it is: {what}. The key can be limited to one \
         command there, or something in the startup files of the shell stops it"
    );
    Error::new(ErrorCode::InvalidMessage, message)
}

fn read(answer: &[u8], marker: &str, products: &[Product]) -> Result<Seen, Error> {
    // A login script can print a text first. The marker is new each time.
    let start = format!("\n{marker}\n");
    let mut parts = answer.windows(start.len());
    let at = parts.position(|part| part == start.as_bytes());
    let at = at.ok_or_else(|| wrong("the answer is something else"))?;
    let mut fields = Vec::new();
    for field in answer[at + start.len()..].split_inclusive(|b| *b == 0) {
        let field = field
            .strip_suffix(b"\0")
            .and_then(|f| std::str::from_utf8(f).ok());
        let field = field.and_then(|field| field.split_once('='));
        fields.push(field.ok_or_else(|| wrong("a part of the answer cannot be read"))?);
    }
    if fields.pop() != Some(("end", "yes")) {
        return Err(wrong("the answer is not complete"));
    }
    let given = |name| {
        let mut all = fields.iter().filter(move |(key, _)| *key == name);
        all.next()
            .map(|(_, value)| *value)
            .filter(|value| !value.is_empty())
    };
    let shown = |name| {
        let text = given(name).unwrap_or("unknown");
        text.chars().take(MAX_SHOWN).collect::<String>()
    };
    let path = |what: &str, value: Option<&str>| {
        let found = value.map(crate::config::absolute_path);
        found
            .and_then(Result::ok)
            .ok_or_else(|| wrong(&format!("{what} is not a usable path")))
    };
    let home = path("the home folder", given("home"))?;
    let facts = Facts {
        name: shown("name"),
        model: shown("model"),
        system: shown("system"),
        user: shown("user"),
        home,
    };
    let platform = given("platform")
        .map(str::to_owned)
        .ok_or_else(|| shown("kind"));
    let present = match fields.iter().find(|(key, _)| *key == "paired") {
        None => Present::Nothing,
        Some((_, id)) => id
            .parse::<PairingId>()
            .map_or(Present::Damaged, Present::Pairing),
    };
    // Without it nobody can tell later whether the same computer answers.
    let start = given("boot").filter(|id| id.len() <= MAX_SHOWN);
    let start = start.ok_or_else(|| wrong("it does not say since when it runs"))?;
    let machine = Machine {
        installation: given("installation").and_then(|id| id.parse().ok()),
        boot: start.to_owned(),
    };
    let is_here = boot().is_ok_and(|here| here == start)
        && given("node") == rustix::system::uname().nodename().to_str().ok()
        && std::env::home_dir()
            .and_then(|home| home.canonicalize().ok())
            .as_deref()
            == Some(Path::new(&facts.home));
    let identity = given("target").zip(given("owner"));
    let identity = identity.and_then(|(id, owner)| Some((id.parse().ok()?, owner.parse().ok()?)));
    let (found, doubles) = places(&fields, products, path)?;
    Ok(Seen {
        platform,
        products: found,
        doubles,
        path: path("the place of Fleet", given("path"))?,
        program: match (
            given("foreign"),
            fields.iter().find(|(key, _)| *key == "fleet"),
        ) {
            (Some(_), _) => Program::Foreign,
            (None, Some((_, version))) => Program::Fleet(decode(version.as_bytes()).ok()),
            (None, None) => Program::Missing,
        },
        said: given("fleet").unwrap_or_default().to_owned(),
        is_managed: given("managed").is_some(),
        open: given("open").map(str::to_owned),
        identity,
        present,
        controller: given("controller").and_then(|name| name.parse().ok()),
        machine,
        is_here,
        is_noisy: at > 0,
        facts,
    })
}

type Places = (BTreeMap<ProductId, Place>, Vec<(ProductId, ProductId)>);

/// The products that were asked for and are there. Of two with the same skills folder only
/// the first one stays, and so it is with instruction files.
fn places(
    fields: &[(&str, &str)],
    products: &[Product],
    path: impl Fn(&str, Option<&str>) -> Result<String, Error>,
) -> Result<Places, Error> {
    let (mut found, mut doubles) = (BTreeMap::<ProductId, Place>::new(), Vec::new());
    let mut rest = fields
        .iter()
        .skip_while(|(key, _)| *key != "product")
        .peekable();
    while let Some((_, name)) = rest.next() {
        let known = products
            .iter()
            .find(|product| product.name.as_str() == *name);
        let name = known
            .ok_or_else(|| wrong("it names an unknown product"))?
            .name
            .clone();
        let mut next = |wanted| {
            rest.next_if(|(key, _)| *key == wanted)
                .map(|(_, value)| *value)
        };
        let skills = path("a skills folder", next("skills"))?;
        let file = next("file");
        let file = file
            .map(|file| path("an instruction file", Some(file)))
            .transpose()?;
        // An ordinary Mac disk ignores case.
        let same = |other: &&Place| other.skills.eq_ignore_ascii_case(&skills);
        if let Some((other, _)) = found.iter().find(|(_, place)| same(place)) {
            doubles.push((name, other.clone()));
            continue;
        }
        let is_taken = |file: &String| {
            let mut files = found
                .values()
                .filter_map(|place| place.instructions.as_ref());
            files.any(|other| other.eq_ignore_ascii_case(file))
        };
        let instructions = file.filter(|file| !is_taken(file));
        found.insert(
            name,
            Place {
                skills,
                instructions,
            },
        );
    }
    Ok((found, doubles))
}
