//! Asks GitHub about work that Git here does not find in the default branch. Only if a user
//! asks for it by name: nothing else in Fleet talks to GitHub about a worktree.
//!
//! `gh` does the asking, with the login that it keeps itself. Fleet never sees that. What a
//! search finds is only where to look. What counts is what GitHub says about the commits.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::listed::is_listed;
use super::look::LIMIT;
use crate::crash;
use crate::error::{Error, ErrorCode, quoted};
use crate::git::Git;
use crate::look::{Progress, each};
use crate::model::remote_name;
use crate::model::worktree::{Integration, Proof, PullRequest, Revision, is_commit, is_repository};
use crate::tool::{self, Tool};

const PROGRAMS: [&str; 3] = ["/opt/homebrew/bin/gh", "/usr/local/bin/gh", "/usr/bin/gh"];

/// How many closed pull requests with the same commit are looked at.
const MAX_SOURCES: usize = 5;

/// The fields of a [`Pull`].
const PULL: &str = "fragment pull on PullRequest{number state headRefOid isCrossRepository \
    baseRefName mergeCommit{oid} repository{nameWithOwner}}";

/// The pull requests of the branch, and those that have the commit.
const FIRST: &str = "query($owner:String!,$name:String!,$ref:String!,$branch:String!,\
    $has:Boolean!,$search:String!){\
    repository(owner:$owner,name:$name){nameWithOwner defaultBranchRef{name target{oid}} \
    ref(qualifiedName:$ref)@include(if:$has){target{oid}} \
    pullRequests(headRefName:$branch,first:100)@include(if:$has){pageInfo{hasNextPage} \
    nodes{...pull}}} \
    search(type:ISSUE,first:20,query:$search){nodes{...pull}}}";

/// The commits of one pull request, and the others that name it.
const SOURCE: &str = "query($owner:String!,$name:String!,$number:Int!){\
    repository(owner:$owner,name:$name){pullRequest(number:$number){...pull \
    commits(last:100){nodes{commit{oid}}} \
    timelineItems(last:50,itemTypes:[CROSS_REFERENCED_EVENT]){nodes{\
    ...on CrossReferencedEvent{source{...on PullRequest{...pull body}}}}}}}}";

/// What GitHub answers. It can add more, and then says something that nobody asked for.
#[derive(Deserialize)]
struct Answer<T> {
    data: T,
}

#[derive(Deserialize)]
struct First {
    repository: Option<Repository>,
    search: Nodes<Pull>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name_with_owner: String,
    default_branch_ref: Option<Reference>,
    r#ref: Option<Target>,
    pull_requests: Option<Pulls>,
}

#[derive(Deserialize)]
struct Reference {
    name: String,
    target: Commit,
}

#[derive(Deserialize)]
struct Target {
    target: Commit,
}

#[derive(Clone, Deserialize)]
struct Commit {
    oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pulls {
    page_info: PageInfo,
    nodes: Vec<Pull>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    number: u64,
    state: State,
    head_ref_oid: String,
    is_cross_repository: bool,
    base_ref_name: String,
    merge_commit: Option<Commit>,
    repository: Name,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Name {
    name_with_owner: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum State {
    Open,
    Closed,
    Merged,
}

#[derive(Deserialize)]
struct Second {
    repository: Option<Holder>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Holder {
    pull_request: Option<Source>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    #[serde(flatten)]
    pull: Pull,
    commits: Nodes<Within>,
    timeline_items: Nodes<Mention>,
}

#[derive(Deserialize)]
struct Within {
    commit: Commit,
}

#[derive(Deserialize)]
struct Mention {
    source: Mentioner,
}

/// An issue has none of these fields.
#[derive(Deserialize)]
#[serde(untagged)]
enum Mentioner {
    Pull(Box<Written>),
    Other {},
}

#[derive(Deserialize)]
struct Written {
    #[serde(flatten)]
    pull: Pull,
    body: String,
}

/// Where the history of two commits parts.
#[derive(Deserialize)]
struct Compared {
    base: String,
}

/// `not-permitted` for what is known and not enough.
fn no<T>(message: impl Into<String>) -> Result<T, Error> {
    Err(Error::new(ErrorCode::NotPermitted, message.into()))
}

/// The commit of a worktree, and its branch if it has one.
#[derive(Clone, Copy)]
pub struct Work<'a> {
    pub folder: &'a Path,
    pub branch: Option<&'a str>,
    pub head: &'a str,
}

/// What is known of one that Git here does not call merged.
#[derive(Default)]
pub struct Known {
    pub pull_request: Option<PullRequest>,
    pub integration: Option<Integration>,
}

/// `None` for what is not so.
fn known<T>(found: Result<T, Error>) -> Result<Option<T>, Error> {
    match found {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.code == ErrorCode::NotPermitted => Ok(None),
        Err(e) => Err(e),
    }
}

/// All that GitHub says about it. That something is not so is no error.
pub fn all(git: &Git, work: Work<'_>, stop: &AtomicBool) -> Result<Known, Error> {
    let Some(hub) = known(Hub::ask(git, work, stop))? else {
        return Ok(Known::default());
    };
    if let Some(merged) = known(hub.merged())? {
        return Ok(Known {
            pull_request: Some(merged),
            integration: None,
        });
    }
    Ok(Known {
        pull_request: known(hub.closed())?,
        integration: hub.integration()?,
    })
}

/// This one proof, as it is now. An error if there is none. `tell` hears that it goes on.
pub fn prove(
    proof: Proof,
    work: Work<'_>,
    tell: &mut dyn FnMut(Progress) -> Result<(), Error>,
) -> Result<PullRequest, Error> {
    let stop = Arc::new(AtomicBool::new(false));
    let git = Git::find(stop.clone())?;
    let ask = |proof: &Proof| {
        let hub = Hub::ask(&git, work, &stop)?;
        match proof {
            Proof::Merged => hub.merged(),
            Proof::Closed => hub.closed(),
        }
    };
    each(&stop, &[proof], ask, |_| tell(Progress::default()))?.remove(0)
}

/// The repository on GitHub, and what it said first about this work.
struct Hub<'a> {
    stop: &'a AtomicBool,
    program: PathBuf,
    work: Work<'a>,
    owner: String,
    name: String,
    known: Repository,
    /// Those with the commit, and those of the branch.
    pulls: Vec<Pull>,
}

impl<'a> Hub<'a> {
    fn ask(git: &Git, work: Work<'a>, stop: &'a AtomicBool) -> Result<Self, Error> {
        let settings = git.within(LIMIT).settings(work.folder)?;
        let Some((owner, name)) = settings.remote().and_then(repository) else {
            return no("its remote is no repository on github.com");
        };
        let programs: [PathBuf; 3] = PROGRAMS.map(crash::stand_in);
        let program = tool::first(&programs)?.to_owned();
        let branch = work.branch.unwrap_or_default();
        let texts = [
            ("owner", &*owner),
            ("name", &*name),
            ("ref", &format!("refs/heads/{branch}")),
            ("branch", branch),
            (
                "search",
                &format!("repo:{owner}/{name} is:pr {}", work.head),
            ),
        ];
        let has = format!("has={}", work.branch.is_some());
        let first = query(stop, &program, FIRST, &texts, &has)?;
        Self::new(program, work, (owner, name), first, stop)
    }

    fn new(
        program: PathBuf,
        work: Work<'a>,
        (owner, name): (String, String),
        first: First,
        stop: &'a AtomicBool,
    ) -> Result<Self, Error> {
        let Some(known) = first.repository else {
            return no("GitHub shows no such repository to who is logged in to 'gh'");
        };
        if !known
            .name_with_owner
            .eq_ignore_ascii_case(&format!("{owner}/{name}"))
        {
            let now = quoted(&known.name_with_owner);
            return no(format!("its repository is {now} on GitHub now"));
        }
        let of_branch = known.pull_requests.iter().flat_map(|all| &all.nodes);
        let mut pulls: Vec<_> = of_branch.cloned().chain(first.search.nodes).collect();
        pulls.retain(|pull| pull.repository.name_with_owner == known.name_with_owner);
        // The newest first.
        pulls.sort_by_key(|pull| std::cmp::Reverse(pull.number));
        pulls.dedup_by_key(|pull| pull.number);
        Ok(Self {
            program,
            work,
            owner,
            name,
            known,
            stop,
            pulls,
        })
    }

    /// The merge commit, if this one was merged into the default branch and that still has
    /// it. A search or a name proves nothing of that.
    fn landed(&self, pull: &Pull) -> Result<Landed, Error> {
        let Some(default) = &self.known.default_branch_ref else {
            return no("GitHub does not say what the default branch is");
        };
        let number = pull.number;
        if pull.state != State::Merged || pull.base_ref_name != default.name {
            let into = quoted(&default.name);
            return no(format!("pull request #{number} was not merged into {into}"));
        }
        let commit = pull.merge_commit.as_ref().map(|commit| &commit.oid);
        let Some(commit) = commit.filter(|oid| is_commit(oid) && is_commit(&default.target.oid))
        else {
            return no(format!("GitHub names no merge commit of #{number}"));
        };
        let path = format!(
            "repos/{}/{}/compare/{commit}...{}?per_page=1",
            self.owner, self.name, default.target.oid
        );
        let jq = ["--jq", "{base:.merge_base_commit.sha}"];
        let compared: Compared = run(self.stop, &self.program, &[&[&*path][..], &jq].concat())?;
        if compared.base != *commit {
            let message = format!("the default branch does not have the merge commit of #{number}");
            return no(message);
        }
        Ok(Landed {
            into: default.name.clone(),
            commit: commit.clone(),
        })
    }

    /// The newest that was merged with exactly this commit as its last one.
    fn merged(&self) -> Result<PullRequest, Error> {
        let mut why = no("no pull request with exactly this commit was merged on GitHub");
        for pull in &self.pulls {
            if pull.state != State::Merged || pull.head_ref_oid != self.work.head {
                continue;
            }
            match self.landed(pull) {
                Ok(Landed { into, commit }) => {
                    return Ok(PullRequest::Merged {
                        repository: self.known.name_with_owner.clone(),
                        number: pull.number,
                        into,
                        commit,
                    });
                }
                Err(e) if e.code == ErrorCode::NotPermitted => why = Err(e),
                Err(e) => return Err(e),
            }
        }
        why
    }

    /// The newest pull request of this branch that was closed at this commit. An error if
    /// there is none, if another one of the branch is open or merged at it, or if the branch
    /// on GitHub is not at the commit now.
    fn closed(&self) -> Result<PullRequest, Error> {
        let Some(all) = &self.known.pull_requests else {
            return no("it has no branch, so nobody can tell which pull request is about it");
        };
        let there = self.known.r#ref.as_ref();
        if there.is_none_or(|there| there.target.oid != self.work.head) {
            return no("the branch with the same name on GitHub is gone, or is at another commit");
        }
        if all.page_info.has_next_page {
            return no("there are too many pull requests of this branch to know them all");
        }
        // One of a fork is about a branch with the same name in another repository.
        let own = || all.nodes.iter().filter(|one| !one.is_cross_repository);
        if let Some(open) = own().find(|one| one.state == State::Open) {
            return no(format!("its pull request #{} is open", open.number));
        }
        let is_here = |one: &&Pull| one.head_ref_oid == self.work.head;
        let mut here = self.pulls.iter().filter(is_here);
        if let Some(merged) = here.find(|one| one.state == State::Merged) {
            return no(format!(
                "pull request #{} with it was merged",
                merged.number
            ));
        }
        match own().filter(is_here).map(|one| one.number).max() {
            Some(number) => Ok(PullRequest::Closed {
                repository: self.known.name_with_owner.clone(),
                number,
            }),
            None => no("no pull request of this branch was closed at this commit"),
        }
    }

    /// A merged pull request that lists the one of this work. One that has exactly this
    /// commit at its end goes before one that went on after it.
    fn integration(&self) -> Result<Option<Integration>, Error> {
        let mut closed: Vec<_> = self.pulls.iter().collect();
        closed.retain(|pull| pull.state == State::Closed);
        closed.sort_by_key(|pull| pull.head_ref_oid != self.work.head);
        for pull in closed.into_iter().take(MAX_SOURCES) {
            let texts = [("owner", &*self.owner), ("name", &*self.name)];
            let number = format!("number={}", pull.number);
            let second: Second = query(self.stop, &self.program, SOURCE, &texts, &number)?;
            let source = second.repository.and_then(|holder| holder.pull_request);
            if let Some(source) = source
                && let Some(found) = self.integrated(&source)?
            {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn integrated(&self, source: &Source) -> Result<Option<Integration>, Error> {
        let repository = &self.known.name_with_owner;
        let head = self.work.head;
        let has = |within: &Within| within.commit.oid == head;
        let revision = match source.pull.head_ref_oid == head {
            true => Revision::Exact,
            false if source.commits.nodes.iter().any(has) => Revision::Earlier,
            false => return Ok(None),
        };
        if source.pull.state != State::Closed {
            return Ok(None);
        }
        for mention in source.timeline_items.nodes.iter().rev() {
            let Mentioner::Pull(by) = &mention.source else {
                continue;
            };
            let is_right = by.pull.repository.name_with_owner == *repository
                && by.pull.number != source.pull.number
                && is_listed(&by.body, repository, source.pull.number);
            if !is_right {
                continue;
            }
            match self.landed(&by.pull) {
                Ok(Landed { into, commit }) => {
                    return Ok(Some(Integration {
                        repository: repository.clone(),
                        source: source.pull.number,
                        revision,
                        aggregate: by.pull.number,
                        into,
                        commit,
                    }));
                }
                Err(e) if e.code == ErrorCode::NotPermitted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }
}

struct Landed {
    into: String,
    commit: String,
}

/// `typed` is a number or a yes or no. All other fields are texts, in which `gh` changes
/// nothing.
fn query<T: DeserializeOwned>(
    stop: &AtomicBool,
    program: &Path,
    query: &str,
    texts: &[(&str, &str)],
    typed: &str,
) -> Result<T, Error> {
    let query = format!("{query} {PULL}");
    let texts = [&[("query", &*query)], texts].concat();
    let fields = texts.iter().map(|(name, value)| format!("{name}={value}"));
    let fields: Vec<_> = fields.collect();
    let fields = fields.iter().flat_map(|field| ["-f", field]);
    let args: Vec<_> = ["graphql", "-F", typed].into_iter().chain(fields).collect();
    run(stop, program, &args).map(|answer: Answer<T>| answer.data)
}

fn run<T: DeserializeOwned>(stop: &AtomicBool, program: &Path, args: &[&str]) -> Result<T, Error> {
    let told = Tool::new(program)
        .args(["api", "--hostname", "github.com"])
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .limit(Duration::from_secs(20))
        .run_until_stopped(stop)?;
    let answer = told.success().map_err(|e| {
        let message = format!("GitHub gave no answer: {e}");
        Error::new(e.code, message)
    })?;
    read(&answer)
}

fn read<T: DeserializeOwned>(answer: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(answer).map_err(|_| {
        let message = "GitHub gave an answer that Fleet does not understand";
        Error::new(ErrorCode::InvalidMessage, message)
    })
}

/// The owner and the name in the address of a remote. The rest of it can hold a password.
fn repository(url: &str) -> Option<(String, String)> {
    let name = remote_name(url)?;
    let (host, path) = name.split_once('/')?;
    let (owner, name) = path.split_once('/')?;
    let is_right =
        host.eq_ignore_ascii_case("github.com") && is_repository(&format!("{owner}/{name}"));
    is_right.then(|| (owner.into(), name.into()))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn only_a_repository_on_github_is_asked_about() {
        for url in [
            "https://github.com/shop/web.git",
            concat!("https://user:secret", "@GitHub.com/shop/web"),
            "git@github.com:shop/web.git",
            "ssh://git@github.com/shop/web",
        ] {
            let expected = Some(("shop".into(), "web".into()));
            assert_eq!(repository(url), expected, "{url}");
        }
        for url in [
            "https://gitlab.com/shop/web",
            "https://github.com.evil.example/shop/web",
            "https://github.com/shop",
            "https://github.com/shop/web/more",
            "https://github.com/shop/we b",
            "https://github.com/../web",
            "/srv/github.com/shop/web",
        ] {
            assert_eq!(repository(url), None, "{url}");
        }
    }

    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const MERGE: &str = "cccccccccccccccccccccccccccccccccccccccc";
    const TIP: &str = "dddddddddddddddddddddddddddddddddddddddd";

    fn pull(number: u64, state: &str, head: &str) -> Value {
        let merge = (state == "MERGED").then(|| json!({"oid": MERGE}));
        json!({"number": number, "state": state, "headRefOid": head, "isCrossRepository": false,
            "baseRefName": "main", "mergeCommit": merge,
            "repository": {"nameWithOwner": "Shop/web"}})
    }

    /// What the first question gives with these of the branch and these from the search.
    fn first(of_branch: &[Value], found: &[Value]) -> Value {
        json!({"data": {"repository": {"nameWithOwner": "Shop/web",
            "defaultBranchRef": {"name": "main", "target": {"oid": TIP}},
            "ref": {"target": {"oid": HEAD}},
            "pullRequests": {"pageInfo": {"hasNextPage": false}, "nodes": of_branch}},
            "search": {"nodes": found}}})
    }

    /// A `gh` that gives these answers to the comparison and to the question about a source.
    struct Fake(tempfile::TempDir);

    impl Fake {
        fn new(base: &str, source: &Value) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let put = |name: &str, text: String| fs::write(folder.path().join(name), text).unwrap();
            put("compare", json!({"base": base}).to_string());
            put("source", source.to_string());
            let script = "#!/bin/sh\ncd \"${0%/*}\"\ncase \"$*\" in\n*/compare/*) cat compare ;;\n\
                          *number=*) cat source ;;\n*) exit 9 ;;\nesac\n";
            put("gh", script.into());
            let gh = folder.path().join("gh");
            fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
            Self(folder)
        }

        fn hub(&self, first: &Value) -> Result<Hub<'static>, Error> {
            let answer: Answer<First> = read(first.to_string().as_bytes())?;
            let work = Work {
                folder: Path::new("/"),
                branch: Some("side"),
                head: HEAD,
            };
            let name = ("shop".into(), "web".into());
            static STOP: AtomicBool = AtomicBool::new(false);
            Hub::new(self.0.path().join("gh"), work, name, answer.data, &STOP)
        }
    }

    fn changed(mut value: Value, at: &str, new: Value) -> Value {
        *value.pointer_mut(at).expect(at) = new;
        value
    }

    #[test]
    fn only_a_closed_one_at_the_commit_that_the_branch_still_has_counts() {
        let fake = Fake::new(MERGE, &json!({}));
        let closed = |first: &Value| match fake.hub(first)?.closed()? {
            PullRequest::Closed { number, .. } => Ok::<_, Error>(number),
            other => panic!("{other:?}"),
        };
        let with = |more: Value| closed(&first(&[pull(7, "CLOSED", HEAD), more], &[]));
        let good = first(&[pull(7, "CLOSED", HEAD)], &[]);
        assert_eq!(closed(&good), Ok(7));
        assert_eq!(with(pull(9, "CLOSED", HEAD)), Ok(9));
        // These are about something else.
        let fork = changed(pull(9, "OPEN", HEAD), "/isCrossRepository", json!(true));
        assert_eq!(with(fork), Ok(7));
        assert_eq!(with(pull(9, "MERGED", OTHER)), Ok(7));
        let there = "/data/repository/ref";
        let next = "/data/repository/pullRequests/pageInfo/hasNextPage";
        for wrong in [
            with(pull(9, "OPEN", OTHER)),
            with(pull(9, "MERGED", HEAD)),
            closed(&first(&[pull(7, "CLOSED", OTHER)], &[])),
            closed(&first(&[], &[pull(7, "CLOSED", HEAD)])),
            // Another branch was merged with the same commit.
            closed(&first(
                &[pull(7, "CLOSED", HEAD)],
                &[pull(9, "MERGED", HEAD)],
            )),
            closed(&changed(good.clone(), there, json!(null))),
            closed(&changed(
                good.clone(),
                there,
                json!({"target": {"oid": OTHER}}),
            )),
            closed(&changed(good.clone(), next, json!(true))),
            closed(&changed(
                good.clone(),
                "/data/repository/nameWithOwner",
                json!("shop/other"),
            )),
            closed(&changed(good.clone(), "/data/repository", json!(null))),
        ] {
            assert_eq!(wrong.unwrap_err().code, ErrorCode::NotPermitted);
        }
        let odd = closed(&first(&[pull(7, "DRAFT", HEAD)], &[]));
        assert_eq!(odd.unwrap_err().code, ErrorCode::InvalidMessage);
    }

    #[test]
    fn a_squash_merge_counts_only_with_its_commit_in_the_default_branch() {
        let merged = |base: &str, first: &Value| {
            let fake = Fake::new(base, &json!({}));
            fake.hub(first)?.merged()
        };
        // The branch is mostly gone by then, or has another name here. The commit finds it.
        let good = first(&[], &[pull(7, "MERGED", HEAD)]);
        let expected = PullRequest::Merged {
            repository: "Shop/web".into(),
            number: 7,
            into: "main".into(),
            commit: MERGE.into(),
        };
        assert_eq!(merged(MERGE, &good), Ok(expected));
        let with = |at: &str, new: Value| {
            let one = changed(pull(7, "MERGED", HEAD), at, new);
            merged(MERGE, &first(&[], &[one]))
        };
        let default = "/data/repository/defaultBranchRef";
        for wrong in [
            // Somebody went on after it, or it was merged at another commit.
            with("/headRefOid", json!(OTHER)),
            with("/state", json!("CLOSED")),
            with("/state", json!("OPEN")),
            with("/baseRefName", json!("next")),
            with("/repository/nameWithOwner", json!("else/web")),
            with("/mergeCommit", json!(null)),
            with("/mergeCommit/oid", json!("../../else")),
            // The default branch was put back since, or is another one.
            merged(OTHER, &good),
            merged(MERGE, &changed(good.clone(), default, json!(null))),
            merged(
                MERGE,
                &changed(good.clone(), &format!("{default}/name"), json!("next")),
            ),
        ] {
            assert_eq!(wrong.unwrap_err().code, ErrorCode::NotPermitted);
        }
    }

    /// A closed pull request 12 with two commits, and one that lists it.
    fn source(head: &str, body: &str) -> Value {
        let mut found = pull(12, "CLOSED", head);
        found["commits"] = json!({"nodes": [{"commit": {"oid": HEAD}}, {"commit": {"oid": head}}]});
        let mut by = pull(30, "MERGED", TIP);
        by["body"] = json!(body);
        found["timelineItems"] = json!({"nodes": [{"source": by}, {"source": {}}]});
        json!({"data": {"repository": {"pullRequest": found}}})
    }

    const LIST: &str =
        "All of it at once.\n\n## Integrated pull requests\n\n- #11 Cart\n- #12 Pay\n";

    #[test]
    fn a_merged_one_that_lists_it_is_told_with_the_revision() {
        let ask = |base: &str, source: &Value| {
            let fake = Fake::new(base, source);
            let hub = fake.hub(&first(&[], &[pull(12, "CLOSED", OTHER)]));
            hub.unwrap().integration().unwrap()
        };
        for (head, revision) in [(HEAD, Revision::Exact), (OTHER, Revision::Earlier)] {
            let expected = Integration {
                repository: "Shop/web".into(),
                source: 12,
                revision,
                aggregate: 30,
                into: "main".into(),
                commit: MERGE.into(),
            };
            assert_eq!(ask(MERGE, &source(head, LIST)), Some(expected));
        }
        let good = source(OTHER, LIST);
        let of = "/data/repository/pullRequest";
        let by = format!("{of}/timelineItems/nodes/0/source");
        for (at, new) in [
            // The commit here is not one of the source any more.
            (format!("{of}/commits/nodes/0/commit/oid"), json!(OTHER)),
            (format!("{of}/state"), json!("OPEN")),
            (format!("{by}/state"), json!("OPEN")),
            (format!("{by}/state"), json!("CLOSED")),
            (format!("{by}/baseRefName"), json!("next")),
            (format!("{by}/repository/nameWithOwner"), json!("else/web")),
            (format!("{by}/mergeCommit"), json!(null)),
            (format!("{by}/body"), json!("Fixes what #12 broke.")),
        ] {
            assert_eq!(ask(MERGE, &changed(good.clone(), &at, new)), None, "{at}");
        }
        assert_eq!(ask(OTHER, &good), None);
    }
}
