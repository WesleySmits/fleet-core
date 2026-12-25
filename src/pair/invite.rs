//! An offer for a controller that is logged in here already, over the `ssh` of the
//! user. This is a command of its own and no request of the worker: a key that may only
//! start the worker can then never give itself rights.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{PAIRING, offer_if, prepare};
use crate::contract::{Message, Version, decode};
use crate::error::{Error, ErrorCode};
use crate::measure::about::boot;
use crate::model::{
    Change, Code, Enrolment, InstanceId, Millis, OwnerId, Pairing, PairingId, ProductId, TargetId,
};
use crate::plan::read_identity;
use crate::store::{Store, dir};

/// What is known about the pairing of a target with whichever controller.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Present {
    Nothing,
    Damaged,
    Pairing(PairingId),
}

/// What tells one computer from another that answers to the same name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    /// That of Fleet there, if it had one. A computer with a copy of the disk has the same.
    pub installation: Option<InstanceId>,
    /// Another one each time that the computer starts.
    pub boot: String,
}

impl Machine {
    /// Fleet can have got its ID since somebody looked.
    fn is_here(&self, root: &Path) -> Result<bool, Error> {
        let known = Store::open_existing(root)?.map(|store| read_identity(&store));
        let identity = known.transpose()?.flatten();
        let is_same = |id: &InstanceId| identity.is_some_and(|here| here.instance == *id);
        Ok(self.boot == boot()? && self.installation.as_ref().is_none_or(is_same))
    }
}

/// What a controller asks for, after somebody said yes to it over there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    /// The computer that somebody said yes to. No other one makes an offer.
    pub machine: Machine,
    pub target: TargetId,
    pub owner: OwnerId,
    /// The skills folders. One that does not exist is made.
    pub products: BTreeMap<ProductId, String>,
    pub instructions: BTreeMap<ProductId, String>,
    pub changes: Vec<Change>,
    /// What was here when somebody said yes. With anything else there is no offer.
    pub replaces: Present,
}

impl Message for Invitation {
    const SCHEMA: &'static str = "fleet.pair-invitation";
}

/// The offer, with its code. Only for the program that asked, which must not show it.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invited {
    pub enrolment: Enrolment,
    pub code: Code,
}

impl Message for Invited {
    const SCHEMA: &'static str = "fleet.pair-invited";
    /// That of the [`Enrolment`] in it.
    const VERSION: Version = Enrolment::VERSION;
}

/// Stores the offer that this asks for. A pairing that is here keeps working until
/// somebody uses the code.
pub fn invite(
    root: &Path,
    wanted: &Invitation,
    clock: impl FnOnce() -> Millis,
) -> Result<Invited, Error> {
    let is_expected = |store: Option<&Store>| {
        let now = present(store)?;
        // Whoever asks can see that there is a pairing and not that it is damaged. Such a
        // one lets nobody in, so an offer takes nothing away.
        let is_worse = now == Present::Damaged && wanted.replaces != Present::Nothing;
        if now == wanted.replaces || is_worse {
            return Ok(());
        }
        let message = "the pairing of this computer changed in the meantime, so nothing was \
                       offered; look again";
        Err(Error::new(ErrorCode::Busy, message))
    };
    // Both before anything is made here.
    if !wanted.machine.is_here(root)? {
        let message = "this is another computer than the one that somebody said yes to, or it \
                       started again since then, so nothing was changed here";
        return Err(Error::new(ErrorCode::WrongTarget, message));
    }
    is_expected(Store::open_existing(root)?.as_ref())?;
    for (name, folder) in &wanted.products {
        let refuse = |code, reason| Err(Error::new(code, format!("{name}: {reason}: {folder}")));
        if !folder.starts_with('/') {
            return refuse(
                ErrorCode::UnsafePath,
                "expected an absolute path".to_owned(),
            );
        }
        if let Err(e) = dir::make_path(Path::new(folder)) {
            return refuse(
                ErrorCode::Internal,
                format!("this folder cannot be made: {e}"),
            );
        }
    }
    let Invitation {
        target,
        owner,
        products,
        instructions,
        changes,
        ..
    } = wanted;
    let enrolment = prepare(root, target, owner, products, instructions, changes)?;
    let offer = offer_if(root, enrolment, clock, |store| is_expected(Some(store)))?;
    Ok(Invited {
        enrolment: offer.enrolment,
        code: offer.code,
    })
}

fn present(store: Option<&Store>) -> Result<Present, Error> {
    let Some(store) = store else {
        return Ok(Present::Nothing);
    };
    // A failure to read is not damage.
    let bytes = store.read(PAIRING)?;
    let pairing = bytes.map(|bytes| decode::<Pairing>(&bytes));
    Ok(match pairing {
        None => Present::Nothing,
        Some(Ok(pairing)) => Present::Pairing(pairing.id),
        Some(Err(_)) => Present::Damaged,
    })
}
