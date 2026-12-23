use std::fmt::Write as _;

use fleet::error::{Error, quoted};
use fleet::explain::{Explanation, InProduct, Now, explain};

use super::{Reply, ask};

/// `fleet explain`. Reads only, and makes nothing.
pub fn run(args: lexopt::Parser) -> Result<Reply, Error> {
    let expected = "fleet explain TARGET skill:NAME";
    ask::run(args, true, expected, |root, _, desired, ask| {
        let explanation = explain(root, desired, ask)?;
        Reply::new(&explanation, text(&explanation))
    })
}

fn text(e: &Explanation) -> String {
    let (skill, target) = (&e.skill, &e.target);
    // The answer is about the products below only, and another one can differ.
    let only = match e.products.as_slice() {
        [found] => format!(" for {}", found.product),
        _ => String::new(),
    };
    let mut text = match e.is_wanted() {
        true => format!("{skill} is wanted on {target}{only}:\n"),
        false => format!(
            "{skill} is not wanted on {target}{only}: no profile asks for it and no other skill requires it\n"
        ),
    };
    for profile in &e.profiles {
        let _ = writeln!(text, "  asked for by the profile {}", quoted(profile));
    }
    for other in &e.required_by {
        let _ = writeln!(text, "  required by {other}");
    }
    let pinned = e.pinned.as_ref().map(ask::package);
    let _ = writeln!(text, "Pinned: {}", pinned.as_deref().unwrap_or("nothing"));
    if let Some(why) = &e.unsettled {
        let _ = writeln!(text, "No plan can be made now: {}: {why}", why.code);
    }
    if e.products.is_empty() {
        let _ = writeln!(text, "{target} has no products to install it for");
    }
    for product in &e.products {
        text += &in_product(e, product);
    }
    text
}

fn in_product(e: &Explanation, found: &InProduct) -> String {
    let mut text = format!("{}: {}\n", found.product, quoted(&found.path));
    if e.is_wanted() && !found.wanted {
        text += "  not wanted for this product\n";
    }
    let record = found.record.as_ref();
    let is_pinned = record.zip(e.pinned.as_ref());
    let is_pinned = is_pinned.is_some_and(|(record, pinned)| record.package.tree == pinned.tree);
    text += &match &found.now {
        Now::Absent if record.is_some() => "  the link was removed after Fleet made it\n".into(),
        Now::Absent => "  nothing is there, and Fleet has no record of it\n".into(),
        Now::Managed if is_pinned => "  exactly the pinned files are there\n".into(),
        Now::Managed => "  other files than the pinned ones are there\n".into(),
        Now::Refused(why) => format!("  left alone: {}: {why}\n", why.code),
    };
    if let Some(record) = record {
        let _ = writeln!(
            text,
            "  last made by Fleet: {}\n  managed for {} by run {}",
            ask::package(&record.package),
            record.owner,
            record.run
        );
    }
    if let Some(why) = &found.blocked {
        let _ = writeln!(text, "  a plan would be refused: {}: {why}", why.code);
    }
    text
}
