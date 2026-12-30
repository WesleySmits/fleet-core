//! Whether the text of a pull request lists another one as a part of it. Somebody wrote that
//! text, so this is what they say and no proof. Accept an explicit heading or a single
//! list item that starts with an integration verb and a series of pull request numbers.

/// A heading needs one of these.
const VERBS: [&str; 8] = [
    "integrates",
    "integrated",
    "includes",
    "included",
    "combines",
    "combined",
    "consolidates",
    "consolidated",
];

/// And has nothing else than these.
const OTHERS: [&str; 10] = [
    "the",
    "these",
    "following",
    "original",
    "source",
    "pull",
    "request",
    "requests",
    "pr",
    "prs",
];

/// A line with one of these can say that it was left out.
const DOUBTS: [&str; 10] = [
    "not",
    "without",
    "except",
    "excluded",
    "partly",
    "partial",
    "partially",
    "dropped",
    "skipped",
    "reverted",
];

pub fn is_listed(body: &str, repository: &str, number: u64) -> bool {
    let (mut is_in_list, mut comment) = (false, false);
    let mut fence: Option<&str> = None;
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) && trimmed.bytes().all(|b| b == marker.as_bytes()[0]) {
                fence = None;
            }
            continue;
        }
        if !comment && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            let len = trimmed
                .bytes()
                .take_while(|b| *b == trimmed.as_bytes()[0])
                .count();
            fence = Some(&trimmed[..len]);
            is_in_list = false;
            continue;
        }
        if comment || line.contains("<!--") || line.contains("-->") {
            let mut rest = line;
            while let Some((_, after)) = rest.split_once(if comment { "-->" } else { "<!--" }) {
                comment = !comment;
                rest = after;
            }
            is_in_list = false;
            continue;
        }
        if trimmed.is_empty() {
            continue;
        }
        if item(line).is_some_and(|text| inline_list(text, number)) {
            return true;
        }
        if is_in_list && let Some(item) = item(line) {
            if names(item, repository, number) {
                return true;
            }
            continue;
        }
        // What is below an item belongs to that.
        if !(is_in_list && line.starts_with([' ', '\t'])) {
            is_in_list = is_heading(line);
        }
    }
    false
}

/// Whether another line about it, or the title above that, can say that it was left out. That
/// makes a list no proof. Looks everywhere, also where [`is_listed`] does not.
pub fn is_doubted(body: &str, number: u64) -> bool {
    let mut exclusion = None;
    body.lines().any(|line| {
        let line = line.trim();
        let doubt = has_doubt(line);
        let rest = line.trim_start_matches('#');
        let depth = line.len() - rest.len();
        let heading = (1..=6).contains(&depth) && rest.starts_with([' ', '\t']);
        // A child heading or bold label cannot end a parent's exclusion.
        if heading && exclusion.is_some_and(|level| depth <= level) {
            exclusion = None;
        }
        if doubt && (heading || line.starts_with("**") || line.ends_with(':')) {
            exclusion.get_or_insert(if heading { depth } else { 7 });
        }
        (doubt || exclusion.is_some()) && mentions(line, number)
    })
}

fn has_doubt(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("n't")
        || lower.contains("n’t")
        || words(text).any(|word| DOUBTS.contains(&&*word))
}

fn mentions(line: &str, number: u64) -> bool {
    let is_whole = |rest: &str| !rest.starts_with(|c: char| c.is_ascii_digit());
    [format!("#{number}"), format!("/pull/{number}")]
        .iter()
        .any(|form| line.split(&**form).skip(1).any(is_whole))
}

fn inline_list(text: &str, number: u64) -> bool {
    let Some((verb, rest)) = text.split_once(' ') else {
        return false;
    };
    if !matches!(
        verb.to_ascii_lowercase().as_str(),
        "integrate" | "combine" | "include" | "consolidate"
    ) || has_doubt(rest)
    {
        return false;
    }
    let list = rest.split_once(" against ").map_or(rest, |(list, _)| list);
    let list = list
        .trim_end_matches('.')
        .replace(", and ", ", ")
        .replace(" and ", ", ");
    let mut found = false;
    for entry in list.split(", ") {
        let Some(id) = entry
            .strip_prefix('#')
            .and_then(|id| id.parse::<u64>().ok())
        else {
            return false;
        };
        found |= id == number;
    }
    found && list.contains(", ")
}

fn words(text: &str) -> impl Iterator<Item = String> {
    let words = text.split(|c: char| !c.is_alphanumeric());
    words.filter(|word| !word.is_empty()).map(str::to_lowercase)
}

/// Such as `## Integrated pull requests (12)`, `**Includes:**` or `Combines these PRs:`.
fn is_heading(line: &str) -> bool {
    let is_marked =
        line.starts_with('#') || line.starts_with("**") || line.trim_end().ends_with(':');
    let is_verb = |word: &String| VERBS.contains(&&**word);
    let is_other =
        |word: &String| OTHERS.contains(&&**word) || word.bytes().all(|b| b.is_ascii_digit());
    is_marked
        && words(line).any(|word| is_verb(&word))
        && words(line).all(|word| is_verb(&word) || is_other(&word))
}

/// The text of an item that is not in another one. An open box says that it is not done.
fn item(line: &str) -> Option<&str> {
    let number = line.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = match number.len() < line.len() {
        true => number.strip_prefix(['.', ')'])?,
        false => line.strip_prefix(['-', '*', '+'])?,
    };
    let rest = rest.strip_prefix(' ')?.trim_start();
    let done = rest.strip_prefix("[x] ").or(rest.strip_prefix("[X] "));
    Some(done.unwrap_or(rest))
}

/// Whether it begins with this pull request, in one of the ways that GitHub knows.
fn names(item: &str, repository: &str, number: u64) -> bool {
    let item = item.strip_prefix('[').unwrap_or(item).to_lowercase();
    let repository = repository.to_lowercase();
    let forms = [
        format!("#{number}"),
        format!("{repository}#{number}"),
        format!("https://github.com/{repository}/pull/{number}"),
    ];
    let rest = forms.iter().find_map(|form| item.strip_prefix(&**form));
    rest.is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric()) && !has_doubt(rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is(body: &str) -> bool {
        is_listed(body, "Shop/web", 12)
    }

    #[test]
    fn a_list_below_a_heading_that_says_so_counts() {
        for body in [
            "## Integrated pull requests\n\n- #11 Cart\n- #12 Pay\n",
            "Text.\n\n**Includes:**\n* [x] shop/web#12\n",
            "Combines the following PRs (12):\r\n1. #9\r\n2) https://github.com/shop/web/pull/12\r\n",
            "### Consolidated PRs\n- #11\n  more about that\n- [#12](https://example.com): Pay\n",
        ] {
            assert!(is(body), "{body}");
        }
        // All of a dozen.
        let list: String = (1..=12).map(|number| format!("- #{number}\n")).collect();
        let body = format!("## Integrated PRs\n{list}");
        assert!((1..=12).all(|number| is_listed(&body, "shop/web", number)));
        assert!(!is_listed(&body, "shop/web", 13));
    }

    #[test]
    fn an_explicit_inline_list_names_only_its_members() {
        let body = "## What changed\n- Integrate #11, #12 and #13 against current main. See #14.";
        for n in 11..=13 {
            assert!(is_listed(body, "shop/web", n));
        }
        assert!(!is_listed(body, "shop/web", 14));
        assert!(!is("- Integrate #11, see #12 and #13"));
        assert!(!is("- Integrate #11 and #12 against main, partly reverted"));
    }

    #[test]
    fn a_doubt_anywhere_about_the_same_one_is_seen() {
        let list = "## Integrated pull requests\n- #11\n- #12\n";
        for more in [
            "\n#12 was reverted later.",
            "\n#12 wasn't included.",
            "\n#12 isn’t included.",
            "\n## Not included\n**#12**",
            "\n## Not included\n### Details\n- #12",
            "\n## Not in here\n\n- #12\n",
            "\nLeft out, partly:\n- https://github.com/shop/web/pull/12\n",
        ] {
            let body = format!("{list}{more}");
            assert!(is(&body) && is_doubted(&body, 12), "{body}");
        }
        for more in [
            "",
            "\n#120 was not.",
            "\n## Not in here\n- #13\n## See\n- #12",
        ] {
            assert!(!is_doubted(&format!("{list}{more}"), 12), "{more}");
        }
    }

    #[test]
    fn a_mention_says_nothing() {
        for body in [
            "Integrated #12.",
            "- #12",
            "## Related pull requests\n- #12\n",
            "## Not integrated pull requests\n- #12\n",
            "## Integrated later\n- #12\n",
            "## Integrated pull requests\n- #11, and see #12\n",
            "## Integrated pull requests\n- #11\n  - #12\n",
            "## Integrated pull requests\n- #120\n- #1\n",
            "## Integrated pull requests\n- else/web#12\n",
            "## Integrated pull requests\n- [ ] #12\n",
            "## Integrated pull requests\n- ~~#12~~\n",
            "## Integrated pull requests\n- #12 (not this one)\n",
            "## Integrated pull requests\n- #11\n\nSee also:\n- #12\n",
            "## Integrated pull requests\n- #11\n\n## Related\n- #12\n",
            "```\n## Integrated pull requests\n- #12\n```\n",
            "<!--\n## Integrated pull requests\n- #12\n-->\n",
            "```markdown\n<!-- example -->\n## Integrated pull requests\n- #12\n```",
            "<!--\n~~~\n- Integrate #12 and #13\n-->",
            "~~~~\n~~~\n```\n- Integrate #12 and #13\n~~~~",
            "> ## Integrated pull requests\n> - #12\n",
        ] {
            assert!(!is(body), "{body}");
        }
    }
}
