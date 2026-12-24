//! Why a skill is or is not on this computer. Only reads.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::contract::Message;
use crate::error::Error;
use crate::model::{
    Desired, OwnerRecord, Package, PackageName, ProductId, Selection, TakeOver, TargetId,
};
use crate::plan::{Ask, here, observe, products, read_identity, settled, target};
use crate::store::Store;

/// The answer to `fleet explain`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Explanation {
    pub target: TargetId,
    pub skill: PackageName,
    /// The profiles that ask for it for one of `products`.
    pub profiles: Vec<String>,
    /// Skills that need it for one of `products`.
    pub required_by: Vec<PackageName>,
    /// What the lock file asks for.
    pub pinned: Option<Package>,
    /// Why no plan can be made at all, because of an earlier run.
    pub unsettled: Option<Error>,
    pub products: Vec<InProduct>,
}

impl Message for Explanation {
    const SCHEMA: &'static str = "fleet.explanation";
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InProduct {
    pub product: ProductId,
    /// A profile asks for it here, or another skill needs it here.
    pub wanted: bool,
    /// Where the link is or would be.
    pub path: String,
    pub now: Now,
    /// What Fleet last did there, also if that is not there any more.
    pub record: Option<OwnerRecord>,
    /// Why a plan would be refused, although the pinned release is there.
    pub blocked: Option<Error>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Now {
    /// Nothing has this name.
    Absent,
    /// A link of Fleet to the version in `record`, whose files are intact.
    Managed,
    /// Fleet leaves it alone, or cannot look at it.
    Refused(Error),
}

impl Explanation {
    pub fn is_wanted(&self) -> bool {
        !self.profiles.is_empty() || !self.required_by.is_empty()
    }
}

/// Makes nothing, not even the state folder.
pub fn explain(root: &Path, desired: &Desired, ask: Ask) -> Result<Explanation, Error> {
    let target = target(desired, &ask.target)?;
    let name = ask.skill.link();
    let package = desired.packages.get(&ask.skill);
    let store = Store::open_existing(root)?;
    let known = store.as_ref().map(read_identity).transpose()?.flatten();
    let identity = here(target, &ask.target, &desired.owner, known);

    let mut found = Vec::new();
    let products = products(target, &ask)?;
    let wanted = |selected: &Selection| {
        let profiles = selected.get(&ask.skill).into_iter().flatten();
        let profiles: Vec<_> = profiles.cloned().collect();
        (profiles, desired.required_by(selected, &ask.skill))
    };
    for &(product, folder) in &products {
        let here = wanted(&desired.selected(target, [product]));
        let mut path = format!("{folder}/{name}");
        let (mut record, mut blocked) = (None, None);
        let now = match &identity {
            Err(e) => Now::Refused(e.clone()),
            Ok(identity) => {
                let names = [(name.clone(), package)];
                let observed = observe(store.as_ref(), root, folder, &names, TakeOver::Nothing)?;
                if let (Ok(folder), Some(link)) = (&observed.folder, observed.links.get(&name)) {
                    path = folder.at(&name);
                    let recorded = link.recorded.as_ref().ok().and_then(Option::as_ref);
                    record = recorded.map(|recorded| recorded.record.clone());
                    blocked = link.blocked.clone();
                }
                match observed.managed(&name, identity) {
                    Ok(None) => Now::Absent,
                    Ok(Some(_)) => Now::Managed,
                    Err(e) => Now::Refused(e),
                }
            }
        };
        found.push(InProduct {
            product: product.clone(),
            wanted: !here.0.is_empty() || !here.1.is_empty(),
            path,
            now,
            record,
            blocked,
        });
    }
    let shown = products.iter().map(|(product, _)| *product);
    let (profiles, required_by) = wanted(&desired.selected(target, shown));
    Ok(Explanation {
        profiles,
        required_by,
        pinned: package.cloned(),
        unsettled: store.as_ref().and_then(|store| settled(store).err()),
        products: found,
        target: ask.target,
        skill: ask.skill,
    })
}
