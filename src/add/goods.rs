//! What comes on the other computer: the skills with the files that they have now, and the
//! general instructions. A yes is for exactly these.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::config::{Location, tree};
use crate::error::Error;
use crate::model::{Desired, Digest, PackageName, ProductId, TargetId};
use crate::plan;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Goods {
    /// For each product its folder, and every skill that comes in it. Also those that
    /// another one requires.
    pub skills: BTreeMap<ProductId, (String, BTreeSet<PackageName>)>,
    /// For each product its file, and the text for that.
    pub instructions: BTreeMap<ProductId, (String, Digest)>,
    packages: BTreeMap<PackageName, Package>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct Package {
    version: String,
    requires: BTreeSet<PackageName>,
    /// Of the files in its folder, whatever the lock file says.
    tree: Digest,
}

impl Goods {
    /// Reads every file of these skills, and changes nothing.
    pub fn of(location: &Location, desired: &Desired, id: &TargetId) -> Result<Self, Error> {
        let target = plan::target(desired, id)?;
        let (mut skills, mut packages) = (BTreeMap::new(), BTreeMap::new());
        for (product, folder) in &target.products {
            let mut names = BTreeSet::new();
            for skill in desired.selected(target, [product]).keys() {
                for package in desired.closure(skill)? {
                    names.insert(package.name.clone());
                    if packages.contains_key(&package.name) {
                        continue;
                    }
                    let now = Package {
                        version: package.version.clone(),
                        requires: package.requires.clone(),
                        tree: tree(location, &package.source)?,
                    };
                    packages.insert(package.name.clone(), now);
                }
            }
            skills.insert(product.clone(), (folder.clone(), names));
        }
        let texts = target.instructions.iter().map(|(product, given)| {
            let text = Digest::of(given.text.as_bytes());
            (product.clone(), (given.file.clone(), text))
        });
        Ok(Self {
            skills,
            instructions: texts.collect(),
            packages,
        })
    }

    /// The digest of the files of each skill.
    pub fn trees(&self) -> BTreeMap<PackageName, Digest> {
        let trees = self.packages.iter();
        trees
            .map(|(name, package)| (name.clone(), package.tree.clone()))
            .collect()
    }
}
