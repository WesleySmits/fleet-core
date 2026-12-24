//! What a target knows about its controller: an offer that waits for the code,
//! and then the pairing. `docs/pairing.md` explains it for people.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::contract::{self, Message, Version, decode, encode};
use crate::error::{Error, ErrorCode};
use crate::model::{
    Agreement, Change, Code, Enrolment, Exchange, Identity, MAX_TRIES, Millis, Nonce, OFFER_MS,
    Offer, OwnerId, Pairing, PairingId, ProductId, Purpose, Seal, Target, TargetId, split,
};
use crate::plan::{claim_identity, identity, open_folder, random, read_identity, real_root};
use crate::store::Store;
use crate::version::platform;

const OFFER: &str = "offer.json";
const PAIRING: &str = "pairing.json";

/// Held while one of the two files changes, and while the controller changes
/// something. Take it before `STORE_LOCK`, and never while somebody is asked.
const LOCK: &str = "pairing";

/// The answer to `fleet pair offer`. It has no code: that is only for the person
/// at the terminal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Offered {
    pub enrolment: Enrolment,
    pub expires_at_ms: Millis,
}

impl Message for Offered {
    const SCHEMA: &'static str = "fleet.pair-offered";
    /// 1.1 added `changes` to the enrolment, 1.2 `instructions`.
    const VERSION: Version = Version { major: 1, minor: 2 };
}

/// The answer to `fleet pair revoke`: what was there and is gone now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revoked {
    pub offer: bool,
    pub pairing: bool,
    /// `None` also if the pairing was damaged.
    pub controller: Option<TargetId>,
}

impl Message for Revoked {
    const SCHEMA: &'static str = "fleet.pair-revoked";
}

/// What this computer would say about itself. Stores nothing. The folders pass
/// the rules of a plan, and come back without symbolic links. So do the instruction
/// files, whose folders have to pass the same rules.
pub fn prepare(
    root: &Path,
    target: &TargetId,
    owner: &OwnerId,
    folders: &BTreeMap<ProductId, String>,
    files: &BTreeMap<ProductId, String>,
    changes: &[Change],
) -> Result<Enrolment, Error> {
    let known = Store::open_existing(root)?.map(|store| read_identity(&store));
    let identity = identity(target, owner, known.transpose()?.flatten())?;
    let root = real_root(root)?;
    let (mut products, mut seen) = (BTreeMap::new(), Vec::new());
    for (name, folder) in folders {
        let named = |e: Error| Error::new(e.code, format!("{name}: {e}: {folder}"));
        let (folder, _) = open_folder(folder, &root).map_err(named)?;
        // By device and number, because one folder can have more than one path.
        if seen.contains(&(folder.device, folder.inode)) {
            let message = format!("{name}: another product has this folder: {}", folder.path);
            return Err(Error::new(ErrorCode::NameConflict, message));
        }
        seen.push((folder.device, folder.inode));
        products.insert(name.clone(), folder.path);
    }
    let (mut instructions, mut seen) = (BTreeMap::new(), Vec::new());
    for (name, file) in files {
        let named = |e: Error| Error::new(e.code, format!("{name}: {e}: {file}"));
        let (folder, link) = split(file).map_err(named)?;
        let (folder, _) = open_folder(folder, &root).map_err(named)?;
        let place = (folder.device, folder.inode, link);
        let file = folder.at(&place.2);
        if seen.contains(&place) {
            let message = format!("{name}: another product has this file: {file}");
            return Err(Error::new(ErrorCode::NameConflict, message));
        }
        seen.push(place);
        instructions.insert(name.clone(), file);
    }
    Ok(Enrolment {
        pairing: PairingId::from_random(random()?),
        owner: identity.owner.clone(),
        target: identity.target(),
        platform: platform().into(),
        products,
        instructions,
        changes: changes.to_vec(),
    })
}

/// Stores an offer in the place of any earlier one. The code in it is for the
/// person who asked for it.
pub fn offer(
    root: &Path,
    enrolment: Enrolment,
    clock: impl FnOnce() -> Millis,
) -> Result<Offer, Error> {
    let store = Store::open(root)?;
    let wanted = Identity {
        target: enrolment.target.id.clone(),
        owner: enrolment.owner.clone(),
        instance: enrolment.target.instance.clone(),
    };
    let target = claim_identity(&store, wanted)?.target();
    let code = Code::from_random(random()?);
    let _lock = store.lock(LOCK)?;
    let now = clock();
    let offer = Offer {
        enrolment: Enrolment {
            target,
            ..enrolment
        },
        code,
        created_at_ms: now,
        expires_at_ms: now.saturating_add(OFFER_MS),
        tries_left: MAX_TRIES,
    };
    store.replace(OFFER, &encode(&offer)?)?;
    Ok(offer)
}

/// What a controller sends to show that it knows the code.
pub(crate) struct Attempt<'a> {
    pub controller: &'a TargetId,
    pub theirs: &'a Nonce,
    pub ours: &'a Nonce,
    pub proof: &'a Seal,
}

/// Turns the offer into a pairing if the proof is right. Each wrong one is
/// counted before the other side hears about it.
pub(crate) fn enrol(
    root: &Path,
    attempt: &Attempt<'_>,
    clock: impl FnOnce() -> Millis,
) -> Result<(Enrolment, Seal), Error> {
    let none = || {
        let message = "nobody offers a pairing here; run 'fleet pair offer' on that computer";
        Error::new(ErrorCode::NoOffer, message)
    };
    let store = Store::open_existing(root)?.ok_or_else(none)?;
    // Whoever asks without an offer leaves no trace, not even a lock file.
    if store.read(OFFER)?.is_none() {
        return Err(none());
    }
    let _lock = store.lock(LOCK)?;
    let mut offer = load::<Offer>(&store, OFFER)?.ok_or_else(none)?;
    offer.check(clock())?;

    let exchange = |enrolment| {
        let controller = attempt.controller.clone();
        let agreed = contract::digest(&Agreement {
            controller,
            enrolment,
        })?;
        Ok::<_, Error>(Exchange {
            controller: attempt.theirs.clone(),
            target: attempt.ours.clone(),
            agreed,
        })
    };
    if !exchange(None)?.proves(&offer.code, Purpose::Accept, attempt.proof) {
        offer.tries_left -= 1;
        let left = offer.tries_left;
        match left {
            0 => store.remove(OFFER)?,
            _ => store.replace(OFFER, &encode(&offer)?)?,
        }
        let message = match left {
            0 => "the code is wrong, and this was the last try; make a new offer".into(),
            _ => format!("the code is wrong; tries that are left: {left}"),
        };
        return Err(Error::new(ErrorCode::NotPermitted, message));
    }

    let second = exchange(Some(offer.enrolment.clone()))?;
    let pairing = Pairing {
        id: offer.enrolment.pairing.clone(),
        controller: attempt.controller.clone(),
        secret: second.secret(&offer.code),
        uid: uid(),
        products: offer.enrolment.products.clone(),
        instructions: offer.enrolment.instructions.clone(),
        changes: offer.enrolment.changes.clone(),
    };
    let pairing = encode(&pairing)?;
    // In this order, so that a code can never work twice. If this process is
    // killed in between, a new offer is needed.
    store.remove(OFFER)?;
    store.replace(PAIRING, &pairing)?;
    let proof = second.seal(&offer.code, Purpose::Enrol);
    Ok((offer.enrolment, proof))
}

/// The pairing with its secret, and which target this is. `None` if there is no
/// such pairing (any more).
pub(crate) fn find(root: &Path, id: &PairingId) -> Result<Option<(Pairing, Target)>, Error> {
    let Some(store) = Store::open_existing(root)? else {
        return Ok(None);
    };
    let Some(pairing) = load::<Pairing>(&store, PAIRING)?.filter(|known| known.id == *id) else {
        return Ok(None);
    };
    if pairing.uid != uid() {
        let message = "this computer was paired for another user than the one that is logged in";
        return Err(Error::new(ErrorCode::NotPermitted, message));
    }
    let identity = read_identity(&store)?;
    Ok(identity.map(|identity| (pairing, identity.target())))
}

/// Does something for the controller of this pairing that changes this computer.
/// `None` if there is no such pairing (any more). [`revoke`] waits until it is
/// done, and nothing can start after that. So `work` must not wait for the
/// controller.
pub(crate) fn act<T>(
    root: &Path,
    id: &PairingId,
    work: impl FnOnce(&Store, &Pairing) -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    let Some(store) = Store::open_existing(root)? else {
        return Ok(None);
    };
    let _lock = store.lock(LOCK)?;
    let Some((pairing, _)) = find(root, id)? else {
        return Ok(None);
    };
    work(&store, &pairing).map(Some)
}

/// The name of the controller, for people. A damaged pairing has none.
pub fn controller(root: &Path) -> Result<Option<TargetId>, Error> {
    let store = Store::open_existing(root)?;
    let pairing = store.and_then(|store| load::<Pairing>(&store, PAIRING).ok().flatten());
    Ok(pairing.map(|pairing| pairing.controller))
}

/// Ends the pairing and takes back an offer, also when they are damaged.
pub fn revoke(root: &Path) -> Result<Revoked, Error> {
    let mut revoked = Revoked {
        offer: false,
        pairing: false,
        controller: None,
    };
    let Some(store) = Store::open_existing(root)? else {
        return Ok(revoked);
    };
    let _lock = store.lock(LOCK)?;
    let is_there = |path| !matches!(store.read(path), Ok(None));
    revoked.offer = is_there(OFFER);
    revoked.pairing = is_there(PAIRING);
    revoked.controller = controller(root)?;
    // The offer first: if this process is killed in between, nobody can turn it
    // into a new pairing. A failure with one is no reason to leave the other.
    let removed = [OFFER, PAIRING].map(|path| store.remove(path));
    removed.into_iter().collect::<Result<(), _>>()?;
    Ok(revoked)
}

fn load<T: Message>(store: &Store, path: &str) -> Result<Option<T>, Error> {
    let bytes = store.read(path)?;
    bytes.map(|bytes| decode(&bytes)).transpose().map_err(|e| {
        let message = format!(
            "cannot use the stored {}: {e}; 'fleet pair revoke' on that computer removes it",
            store.at(path)
        );
        Error::new(e.code, message)
    })
}

fn uid() -> u32 {
    rustix::process::geteuid().as_raw()
}
