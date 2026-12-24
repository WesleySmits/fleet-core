//! How two computers get to know each other, and how each proves later that it
//! is still the same one. `docs/pairing.md` explains it for people.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::{Deserialize, Serialize};
use sha2::Sha256;

use super::id::text_type;
use super::{
    Change, DesiredTarget, Digest, Millis, OwnerId, Package, PairingId, PlanBody, ProductId,
    ResourceKind, Target, TargetId, split,
};
use crate::contract::{Message, Version};
use crate::error::{Error, ErrorCode, quoted};

/// How long the code of an offer works.
pub const OFFER_MS: Millis = 10 * 60_000;

/// How many wrong codes end an offer.
pub const MAX_TRIES: u32 = 5;

/// 32 symbols, so 5 random bits each. Without I, L, O and U, which are easily
/// taken for another one or make a word.
const SYMBOLS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LENGTH: usize = 20;

fn is_256_bits(text: &str) -> bool {
    let is_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    text.len() == 64 && text.bytes().all(is_hex)
}

fn is_code(text: &str) -> bool {
    text.len() == CODE_LENGTH && text.bytes().all(|b| SYMBOLS.contains(&b))
}

fn hex(bytes: impl IntoIterator<Item = u8>) -> String {
    bytes.into_iter().map(|b| format!("{b:02x}")).collect()
}

text_type!(
    /// A random value that is used for one conversation only.
    Nonce, is_256_bits, "a nonce of 64 lowercase hexadecimal digits"
);
text_type!(
    /// What only somebody with the key can make: an HMAC-SHA256.
    Seal, is_256_bits, "a proof of 64 lowercase hexadecimal digits"
);

impl Nonce {
    pub fn from_random(bytes: [u8; 32]) -> Self {
        Self(hex(bytes))
    }
}

/// A string that no message shows, also not when somebody prints it with `{:?}`.
macro_rules! hidden_type {
    ($(#[$doc:meta])* $name:ident, $valid:path, $expected:literal) => {
        $(#[$doc])*
        #[derive(Clone, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl TryFrom<String> for $name {
            type Error = Error;

            fn try_from(text: String) -> Result<Self, Error> {
                match $valid(&text) {
                    true => Ok(Self(text)),
                    false => {
                        let message = concat!("expected ", $expected);
                        Err(Error::new(ErrorCode::InvalidValue, message))
                    }
                }
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }

        impl AsRef<[u8]> for $name {
            fn as_ref(&self) -> &[u8] {
                self.0.as_bytes()
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(hidden)"))
            }
        }
    };
}

hidden_type!(
    /// What a person carries from one computer to the other. 100 random bits, so
    /// nobody can find it by trying, also not with a recorded conversation.
    Code, is_code, "the 20 letters and digits of a pairing code, which has no I, L, O or U"
);
hidden_type!(
    /// What two paired computers share.
    Secret, is_256_bits, "a secret of 64 lowercase hexadecimal digits"
);

impl Code {
    pub fn from_random(bytes: [u8; 16]) -> Self {
        let mut bits = u128::from_be_bytes(bytes);
        let symbols = (0..CODE_LENGTH).map(|_| {
            let symbol = SYMBOLS[(bits % 32) as usize];
            bits /= 32;
            char::from(symbol)
        });
        Self(symbols.collect())
    }

    /// For the one moment that a person has to read it.
    pub fn shown(&self) -> String {
        let parts: Vec<_> = (0..CODE_LENGTH / 5)
            .map(|n| &self.0[n * 5..][..5])
            .collect();
        parts.join("-")
    }
}

/// The code as a person types it.
impl FromStr for Code {
    type Err = Error;

    fn from_str(typed: &str) -> Result<Self, Error> {
        let symbols = typed.chars().filter(|c| !matches!(c, '-' | ' '));
        Self::try_from(symbols.collect::<String>().to_ascii_uppercase())
    }
}

/// What a proof is for. Each has a label of its own, so that a proof of one side
/// or purpose is worth nothing in the place of another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// The controller knows the code.
    Accept,
    /// The target knows the code, and this is what it agrees to.
    Enrol,
    /// Not a proof, but what both keep. It is never sent.
    Share,
    /// The target is the one that was paired.
    Welcome,
    /// The controller is the one that was paired.
    Authenticate,
}

impl Purpose {
    fn label(self) -> &'static str {
        match self {
            Self::Accept => "fleet 1 pairing: controller to target",
            Self::Enrol => "fleet 1 pairing: target to controller",
            Self::Share => "fleet 1 pairing: shared secret",
            Self::Welcome => "fleet 1 session: target to controller",
            Self::Authenticate => "fleet 1 session: controller to target",
        }
    }
}

/// What all proofs of one conversation are about.
#[derive(Clone, Debug)]
pub struct Exchange {
    /// Made by the controller for this conversation.
    pub controller: Nonce,
    /// Made by the target for this conversation.
    pub target: Nonce,
    /// Everything that both sides say they agree on.
    pub agreed: Digest,
}

impl Exchange {
    /// Every part has a fixed length or no line ending, so no two different
    /// exchanges give the same text.
    fn mac(&self, key: &impl AsRef<[u8]>, purpose: Purpose) -> Hmac<Sha256> {
        let (label, agreed) = (purpose.label(), &self.agreed);
        let text = format!("{label}\n{}\n{}\n{agreed}\n", self.controller, self.target);
        Hmac::new_from_slice(key.as_ref())
            .expect("HMAC takes a key of any length")
            .chain_update(text)
    }

    pub fn seal(&self, key: &impl AsRef<[u8]>, purpose: Purpose) -> Seal {
        Seal(hex(self.mac(key, purpose).finalize().into_bytes()))
    }

    /// Takes the same time for every wrong proof.
    pub fn proves(&self, key: &impl AsRef<[u8]>, purpose: Purpose, seal: &Seal) -> bool {
        let half = |digits: &str| u128::from_str_radix(digits, 16).map(u128::to_be_bytes);
        let (Ok(first), Ok(last)) = (half(&seal.0[..32]), half(&seal.0[32..])) else {
            return false;
        };
        let mac = self.mac(key, purpose);
        mac.verify_slice(&[first, last].concat()).is_ok()
    }

    pub fn secret(&self, code: &Code) -> Secret {
        Secret(self.seal(code, Purpose::Share).0)
    }
}

/// What the target says about itself when it is paired: who it is, and where
/// plans may make links.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Enrolment {
    pub pairing: PairingId,
    pub owner: OwnerId,
    pub target: Target,
    pub platform: String,
    /// For each product the skills folder, without symbolic links.
    pub products: BTreeMap<ProductId, String>,
    /// For each product the file for its general instructions, in a folder without symbolic
    /// links. It is left out if there are none, as in every pairing from before this existed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub instructions: BTreeMap<ProductId, String>,
    /// The kinds of [other changes](super::Operation) that the controller may plan and
    /// carry out. It is left out if there are none, as in every pairing from before this
    /// existed, so that an older program can still read those.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
}

impl Message for Enrolment {
    const SCHEMA: &'static str = "fleet.enrolment";
    /// 1.1 added `changes`, 1.2 `instructions`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl Enrolment {
    /// Refuses another computer or other folders than the configuration of the
    /// controller is about.
    pub fn check(
        &self,
        id: &TargetId,
        owner: &OwnerId,
        desired: &DesiredTarget,
    ) -> Result<(), Error> {
        let refuse = |code, message: String| Err(Error::new(code, message));
        let (theirs, ours) = (&self.target.id, id);
        if theirs != ours {
            let message = format!("the computer there is {theirs}, not {ours}");
            return refuse(ErrorCode::WrongTarget, message);
        }
        if self.owner != *owner {
            let message = format!("the computer there belongs to {}, not {owner}", self.owner);
            return refuse(ErrorCode::ForeignOwner, message);
        }
        if self.platform != desired.platform.name() {
            let (theirs, ours) = (quoted(&self.platform), desired.platform.name());
            let message = format!("the computer there is not {ours}, but {theirs}");
            return refuse(ErrorCode::WrongTarget, message);
        }
        let names = self.products.keys().chain(desired.products.keys());
        for name in names {
            let (theirs, ours) = (self.products.get(name), desired.products.get(name));
            if theirs != ours {
                let [theirs, ours] = [theirs, ours]
                    .map(|folder| folder.map_or("nothing".into(), |folder| quoted(folder)));
                let message = format!(
                    "the skills folder of {name} is {ours} in the configuration, but there it is {theirs}"
                );
                return refuse(ErrorCode::NotPermitted, message);
            }
        }
        Ok(())
    }

    /// Refuses another instruction file than was agreed on. This is no part of
    /// [`check`](Self::check), so that skills still arrive if only this differs.
    pub fn check_instructions(&self, product: &ProductId, file: &str) -> Result<(), Error> {
        let agreed = self.instructions.get(product);
        if agreed.is_some_and(|agreed| agreed == file) {
            return Ok(());
        }
        let agreed = agreed.map_or("no file".into(), |agreed| quoted(agreed));
        let id = &self.target.id;
        let message = format!(
            "the pairing with {id} allows {agreed} for the instructions of {product}, not {}; to \
             allow it, run 'fleet add {id}' here, or 'fleet pair offer' there with \
             '--instructions {product}=FILE' and everything that it had before, and 'fleet pair \
             accept {id}' here",
            quoted(file)
        );
        Err(Error::new(ErrorCode::NotPermitted, message))
    }
}

/// What the proofs of a pairing are about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agreement {
    /// How the controller calls itself. Only shown to people.
    pub controller: TargetId,
    /// `None` in the proof of the controller, which does not know it yet.
    pub enrolment: Option<Enrolment>,
}

impl Message for Agreement {
    const SCHEMA: &'static str = "fleet.pair-agreement";
}

/// What the proofs of a session are about: everything that `hello` and `welcome`
/// said that matters later.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Session {
    pub pairing: PairingId,
    pub target: Target,
    pub platform: String,
    pub now_ms: Millis,
}

impl Message for Session {
    const SCHEMA: &'static str = "fleet.session";
}

/// Waits on the target until somebody comes with the code.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offer {
    pub enrolment: Enrolment,
    pub code: Code,
    pub created_at_ms: Millis,
    pub expires_at_ms: Millis,
    /// Each wrong code takes one away.
    pub tries_left: u32,
}

impl Message for Offer {
    const SCHEMA: &'static str = "fleet.pair-offer";
    /// 1.1 added `changes` to the enrolment, 1.2 `instructions`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl Offer {
    /// An error if nobody can accept it any more. An offer from the future is
    /// one: the clock was set back, and it would otherwise last until the clock
    /// has caught up.
    pub fn check(&self, now: Millis) -> Result<(), Error> {
        let lasts = self.expires_at_ms.checked_sub(self.created_at_ms);
        let why = if self.tries_left == 0 {
            "had too many wrong codes"
        } else if self.created_at_ms > now {
            "was made later than it is now, so the clock was set back"
        } else if now >= self.expires_at_ms || lasts.is_none_or(|ms| ms > OFFER_MS) {
            "has expired"
        } else {
            return Ok(());
        };
        let message = format!("the offer to pair {why}; make a new one");
        Err(Error::new(ErrorCode::NoOffer, message))
    }
}

/// What the target keeps about its controller.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pairing {
    pub id: PairingId,
    pub controller: TargetId,
    pub secret: Secret,
    /// The user that this is for.
    pub uid: u32,
    pub products: BTreeMap<ProductId, String>,
    /// As in the [enrolment](Enrolment::instructions).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub instructions: BTreeMap<ProductId, String>,
    /// As in the [enrolment](Enrolment::changes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Change>,
}

impl Message for Pairing {
    const SCHEMA: &'static str = "fleet.pairing";
    /// 1.1 added `changes`, 1.2 `instructions`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

impl Pairing {
    /// Refuses a plan for another place than the controller was let in for. One
    /// that was made on the target itself can be about any. A folder with an instruction
    /// file is not one for skills, and the reverse.
    pub fn check(&self, plan: &PlanBody) -> Result<(), Error> {
        let folder = &plan.folder;
        let skills = self.products.get(&plan.product);
        let file = self.instructions.get(&plan.product);
        let changed = plan.changes.iter().map(|change| &change.name);
        let mut names = changed.chain(plan.relies_on.iter().map(|link| &link.name));
        let is_allowed = !plan.changes.is_empty()
            && names.all(|name| match name.is_instructions() {
                true => file == Some(&folder.at(name)),
                false => skills == Some(&folder.path),
            });
        if is_allowed {
            return Ok(());
        }
        let message = format!(
            "the pairing does not let the controller change {} for {} in {}",
            plan.skill,
            plan.product,
            quoted(&folder.path)
        );
        Err(Error::new(ErrorCode::NotPermitted, message))
    }

    /// The folder for each product, if these packages were to be placed. The controller
    /// has no say in it.
    pub fn folders(
        &self,
        product: Option<&ProductId>,
        packages: &[Package],
    ) -> Result<BTreeMap<ProductId, String>, Error> {
        let is_text = |package: &&Package| package.kind == ResourceKind::Instructions;
        let Some(package) = packages.iter().find(is_text) else {
            return Ok(self.products.clone());
        };
        let agreed = product.and_then(|id| self.instructions.get_key_value(id));
        if let Some((product, file)) = agreed {
            let (folder, name) = split(file)?;
            if name == package.link() {
                return Ok([(product.clone(), folder.to_owned())].into());
            }
        }
        let message = "the pairing does not let the controller place these instructions";
        Err(Error::new(ErrorCode::NotPermitted, message))
    }

    /// The owner saw each kind when this pairing was offered. One for skills is no
    /// permission for anything else, and neither is one from before a kind existed.
    pub fn allows(&self, change: Change) -> Result<(), Error> {
        if self.changes.contains(&change) {
            return Ok(());
        }
        let message = "this pairing does not allow such a change; run 'fleet add' again for that \
                       computer, or 'fleet pair offer' on it with --allow-changes, and accept it \
                       here";
        Err(Error::new(ErrorCode::NotPermitted, message))
    }
}

/// What the controller keeps about a target.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Paired {
    pub enrolment: Enrolment,
    pub secret: Secret,
}

impl Message for Paired {
    const SCHEMA: &'static str = "fleet.paired";
    /// 1.1 added `changes` to the enrolment, 1.2 `instructions`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract;
    use crate::model::{Platform, Route};

    fn mac(key: &[u8], text: &[u8]) -> String {
        let mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        hex(mac.chain_update(text).finalize().into_bytes())
    }

    #[test]
    fn hmac_matches_rfc_4231() {
        let cases: [(&[u8], &[u8], &str); 5] = [
            (
                &[0x0b; 20],
                b"Hi There",
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            (
                b"Jefe",
                b"what do ya want for nothing?",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            (
                &[0xaa; 20],
                &[0xdd; 50],
                "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
            ),
            (
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First",
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            ),
            (
                &[0xaa; 131],
                b"This is a test using a larger than block-size key and a larger than \
                  block-size data. The key needs to be hashed before being used by the HMAC \
                  algorithm.",
                "9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2",
            ),
        ];
        for (key, text, expected) in cases {
            assert_eq!(mac(key, text), expected);
        }
    }

    fn code() -> Code {
        "ABCDE-FGHJK-MNPQR-STVWX".parse().unwrap()
    }

    fn enrolment() -> Enrolment {
        Enrolment {
            pairing: PairingId::from_random([1; 16]),
            owner: "alice".parse().unwrap(),
            target: Target {
                id: "laptop".parse().unwrap(),
                instance: crate::model::InstanceId::from_random([2; 16]),
            },
            platform: "macos-arm64".into(),
            products: [(
                "codex".parse().unwrap(),
                "/Users/example/.codex/skills".into(),
            )]
            .into(),
            instructions: BTreeMap::new(),
            changes: Vec::new(),
        }
    }

    fn exchange(enrolment: Option<Enrolment>) -> Exchange {
        let agreement = Agreement {
            controller: "desk".parse().unwrap(),
            enrolment,
        };
        Exchange {
            controller: Nonce::from_random([3; 32]),
            target: Nonce::from_random([4; 32]),
            agreed: contract::digest(&agreement).unwrap(),
        }
    }

    /// Computed with the HMAC of another program from the description in
    /// `docs/pairing.md`.
    #[test]
    fn a_whole_conversation_has_these_proofs() {
        let first = exchange(None);
        let second = exchange(Some(enrolment()));
        let session = Session {
            pairing: enrolment().pairing,
            target: enrolment().target,
            platform: "macos-arm64".into(),
            now_ms: 1_767_225_600_000,
        };
        let third = Exchange {
            agreed: contract::digest(&session).unwrap(),
            ..second.clone()
        };
        let secret = second.secret(&code());
        for (seal, expected) in [
            (
                first.seal(&code(), Purpose::Accept).0,
                "5c22349ee48900feecacd444a619b8926b318e833f96184ac113e0cdda8195f6",
            ),
            (
                second.seal(&code(), Purpose::Enrol).0,
                "3245f6c5a14597a139878ae52670aba5e2eea170667d18eac4eedf70ef462115",
            ),
            (
                secret.0.clone(),
                "b2a365e408fd3bc08533740573e6e4078ea487c7e63ebe86fc365c2f6e409c0d",
            ),
            (
                third.seal(&secret, Purpose::Welcome).0,
                "7e2ecb5acbc847d8258f1548d976ac993f4bcb752b6d57585f0e447c98bf8bf2",
            ),
            (
                third.seal(&secret, Purpose::Authenticate).0,
                "8ef6022ec0e1e9ae0d2617963af63e4f4c313397b7226d81ace2672a63d915dd",
            ),
        ] {
            assert_eq!(seal, expected);
        }
    }

    #[test]
    fn another_nonce_agreement_key_or_purpose_gives_another_proof() {
        use Purpose::*;
        let known = exchange(Some(enrolment()));
        let seal = known.seal(&code(), Enrol);
        assert!(known.proves(&code(), Enrol, &seal));
        for purpose in [Accept, Share, Welcome, Authenticate] {
            assert!(!known.proves(&code(), purpose, &seal), "{purpose:?}");
        }
        let other = Code::from_random([5; 16]);
        assert!(!known.proves(&other, Enrol, &seal));
        let nonce = Nonce::from_random([9; 32]);
        for changed in [
            exchange(None),
            Exchange {
                controller: nonce.clone(),
                ..known.clone()
            },
            Exchange {
                target: nonce,
                ..known.clone()
            },
            // The same two, but each made by the other side.
            Exchange {
                controller: known.target.clone(),
                target: known.controller.clone(),
                agreed: known.agreed.clone(),
            },
        ] {
            assert!(!changed.proves(&code(), Enrol, &seal), "{changed:?}");
        }
        for at in [0, 31, 32, 63] {
            let mut digits = seal.0.clone().into_bytes();
            digits[at] = if digits[at] == b'0' { b'1' } else { b'0' };
            let wrong = String::from_utf8(digits).unwrap().parse().unwrap();
            assert!(!known.proves(&code(), Enrol, &wrong), "{at}");
        }
    }

    #[test]
    fn a_code_has_100_bits_and_only_symbols_that_are_easy_to_read() {
        assert_eq!(Code::from_random([0; 16]).0, "0".repeat(20));
        assert_eq!(Code::from_random([0xff; 16]).0, "Z".repeat(20));
        // The lowest 100 bits all make a difference, and the others none.
        let codes = (0..128).map(|bit| Code::from_random((1_u128 << bit).to_be_bytes()).0);
        let different: std::collections::BTreeSet<_> = codes.collect();
        assert_eq!(different.len(), 101);

        assert_eq!(code().shown(), "ABCDE-FGHJK-MNPQR-STVWX");
        let typed: Code = " abcde fghjk--mnpqrstvwx ".parse().unwrap();
        assert_eq!(typed.0, code().0);
        for wrong in [
            "",
            "ABCDE",
            "ABCDE-FGHJK-MNPQR-STVW",
            "ABCDE-FGHJK-MNPQR-STVWXY",
        ] {
            assert!(wrong.parse::<Code>().is_err(), "{wrong}");
        }
        for unlike in ["I", "L", "O", "U", "é", "\n"] {
            let error = format!("{unlike}BCDE-FGHJK-MNPQR-STVWX").parse::<Code>();
            assert!(!error.unwrap_err().to_string().contains("BCDE"));
        }
    }

    #[test]
    fn nothing_prints_a_code_or_a_secret() {
        let secret = exchange(None).secret(&code());
        let offer = Offer {
            enrolment: enrolment(),
            code: code(),
            created_at_ms: 0,
            expires_at_ms: 0,
            tries_left: 1,
        };
        let paired = Paired {
            enrolment: enrolment(),
            secret: secret.clone(),
        };
        let text = format!("{offer:?} {paired:?}");
        assert!(text.contains("Code(hidden)") && text.contains("Secret(hidden)"));
        assert!(!text.contains(&code().0) && !text.contains(&secret.0));
        // Not as part of the reason why a file cannot be read either.
        let wrong = format!("\"{}x\"", secret.0);
        let error = serde_json::from_str::<Secret>(&wrong).unwrap_err();
        assert!(!error.to_string().contains(&secret.0));
    }

    #[test]
    fn an_offer_lasts_ten_minutes_on_a_clock_that_goes_forward() {
        let offer = |created: Millis, expires: Millis, tries_left| Offer {
            enrolment: enrolment(),
            code: code(),
            created_at_ms: created,
            expires_at_ms: expires,
            tries_left,
        };
        let works = |offer: Offer, now| offer.check(now).is_ok();
        let good = offer(1000, 1000 + OFFER_MS, 5);
        for (now, expected) in [
            (0, false),
            (999, false),
            (1000, true),
            (999 + OFFER_MS, true),
            (1000 + OFFER_MS, false),
            (Millis::MAX, false),
        ] {
            assert_eq!(works(good.clone(), now), expected, "{now}");
        }
        assert!(!works(offer(1000, 1000 + OFFER_MS, 0), 1000));
        assert!(!works(offer(1000, 1001 + OFFER_MS, 5), 1000));
        assert!(!works(offer(1000, 999, 5), 1000));
    }

    /// Every pairing that exists was made without them.
    #[test]
    fn a_pairing_without_instructions_is_what_it_was_before_they_existed() {
        let text = String::from_utf8(contract::encode(&enrolment()).unwrap()).unwrap();
        assert!(!text.contains("instructions"), "{text}");
        let old = text.replace("\"minor\":2", "\"minor\":0");
        assert_ne!(old, text);
        let read: Enrolment = contract::decode(old.as_bytes()).unwrap();
        assert_eq!(read, enrolment());
        assert_eq!(contract::digest(&read), contract::digest(&enrolment()));
        // One that has them is about something else, so a proof of it is too.
        let mut more = enrolment();
        let file = "/Users/example/.codex/AGENTS.md".to_owned();
        more.instructions.insert("codex".parse().unwrap(), file);
        assert_ne!(contract::digest(&more), contract::digest(&read));
    }

    #[test]
    fn an_enrolment_has_to_be_exactly_what_is_configured() {
        let desired = DesiredTarget {
            platform: Platform::MacosArm64,
            route: Some(Route {
                host: "desk.example".into(),
                fleet: "/opt/fleet".into(),
                ssh_config: None,
            }),
            products: enrolment().products,
            instructions: BTreeMap::new(),
            skills: BTreeMap::new(),
            extra: BTreeMap::new(),
            projects: Vec::new(),
        };
        let check = |change: &dyn Fn(&mut Enrolment)| {
            let mut enrolment = enrolment();
            change(&mut enrolment);
            let (id, owner) = ("laptop".parse().unwrap(), "alice".parse().unwrap());
            enrolment
                .check(&id, &owner, &desired)
                .map_err(|e| (e.code, e.to_string()))
        };
        assert_eq!(check(&|_| {}), Ok(()));
        let code = |result: Result<(), (ErrorCode, String)>, name: &str| {
            let (code, message) = result.unwrap_err();
            assert!(message.contains(name), "{message}");
            code
        };
        let result = check(&|e| e.target.id = "lap".parse().unwrap());
        assert_eq!(code(result, "lap,"), ErrorCode::WrongTarget);
        let result = check(&|e| e.owner = "bob".parse().unwrap());
        assert_eq!(code(result, "bob"), ErrorCode::ForeignOwner);
        let result = check(&|e| e.platform = "linux-x86_64".into());
        assert_eq!(code(result, "linux-x86_64"), ErrorCode::WrongTarget);
        let result = check(&|e| e.products.clear());
        assert_eq!(code(result, "nothing"), ErrorCode::NotPermitted);
        let result = check(&|e| {
            e.products.insert("claude".parse().unwrap(), "/x".into());
        });
        assert_eq!(code(result, "claude"), ErrorCode::NotPermitted);
        let result = check(&|e| {
            e.products.insert("codex".parse().unwrap(), "/x".into());
        });
        assert_eq!(code(result, "\"/x\""), ErrorCode::NotPermitted);
    }
}
