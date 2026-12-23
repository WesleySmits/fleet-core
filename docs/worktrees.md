# Old worktrees

A worktree is a checkout that `git worktree add` made. `fleet worktrees` shows all of them, in every project that [`fleet projects`](projects.md) found, and says of each one whether it can go or why it has to stay.

```sh
fleet worktrees --refresh
```

```text
3 worktrees, seen 0 s ago, of the projects of 8 min ago

ID                  Size  Project           Branch                Can go
9c2b7a10d4e5   700.0 MiB  shop              pay                   merged, as other commits
              /home/example/worktrees/shop/pay
77ab01c2d3e4    12.4 MiB  notes             try                   never used
              /home/example/worktrees/notes/try

ID                  Size  Project           Branch                Stays
1d2e3f405162     1.1 GiB  shop              cart                  untracked, local files, not merged
              /home/example/worktrees/shop/cart

2 can go. Together they take 712.4 MiB.
Fleet cannot see here whether a program of another user works in one of these.
```

**Fleet only looks. It removes nothing.** Without `--refresh` you see the last result at once. With `--target ID` you see the worktrees of a paired computer, which looks itself.

**A stored result is only a view.** A minute later somebody can work in a worktree that could go before. Nothing in Fleet may act on a stored verdict: what removes a worktree has to look at that one again, directly before.

Looking takes minutes, because all names in all worktrees are read for the size. The list of projects is the one of the last `fleet projects --refresh`, and its age is in the answer. Only if there is none does Fleet look for projects first, in the folders of the configuration.

## When one can go

If none of the reasons below is there. **What Fleet could not find out always keeps a worktree.** JSON has all reasons and the facts behind them, the table at most four.

| Reason | Meaning |
|---|---|
| `main-checkout` | It is what the repository was made with, and no worktree. The list leaves these out |
| `folder-missing` | Git knows it, but the folder is gone. There is nothing left to win. `git worktree prune` makes Git forget it |
| `locked` | Somebody used `git worktree lock` |
| `task-active` | A task of T3 Code in it is at work or waits for you |
| `in-use` | A program has it as its current folder, or has a file in it open |
| `recently-active` | Something happened in the last [24 hours](#when-something-last-happened) |
| `conflicted`, `uncommitted`, `staged`, `untracked` | Changes that are in no commit. If only the mode of a file changed, that counts too, also if the repository says that it does not |
| `operation-in-progress` | Git stopped in the middle of something, such as a rebase or a bisect |
| `local-files` | Files that Git ignores and that [nothing can make again](#files-that-git-ignores), such as `.env`, or one with a password or key in a folder that a program can make again |
| `hidden-changes` | Git does not say whether some files changed: it was told not to look at them (`skip-worktree` or `assume-unchanged`), or a [filter](#files-with-a-filter) changes them before it keeps them. Those of a part that is not checked out do not count |
| `only-here` | [Commits that only the worktree knows](#commits-that-only-the-worktree-knows) |
| `not-merged`, `merge-unknown` | See [Is the work merged?](#is-the-work-merged) |
| `submodules` | It has submodules, or had them. They can hold work of their own |
| `nested-repository` | There is another repository or checkout in it, of Git, Mercurial, Jujutsu or Subversion |
| `other-disk` | Another disk begins in it |
| `activity-unknown` | It is not known whether something happens in it, for example because the tasks could not be read, or because one of your own programs does not show what it uses |
| `incomplete` | Something else could not be read. `problems` says what |

Git finds a changed file by its size and its times, and compares whole seconds. So it misses a change that keeps the size, puts the exact time back, and is made in the same second in which Git looked at the file before.

A worktree that is on a disk that is away is `incomplete`, and not `folder-missing`. So is a folder that is no longer what Git means, for example because another repository is there now. A copy that was made without Git is not in the list.

Git says nothing about a worktree of which its own notes in `.git/worktrees` are damaged. If Fleet finds more notes than Git tells about, or cannot read them, the list has a problem, and all worktrees of that repository are `incomplete`.

## When something last happened

This is the newest of:

- the times of all files and folders in it, also of those that Git ignores
- what Git keeps for this worktree, such as its index and its log
- the last commit
- the last activity of a T3 Code task in it

The time of a file is when its contents or its settings changed. So a file that was unpacked or copied with an old time is still new. For a file that has more names (a hard link) only the time of its contents counts. Some package managers share files between projects like that, and one more project would make all others look new.

24 hours is long enough for work that somebody leaves in the evening and goes on with the next day. A time in the future keeps a worktree too, because then one of the clocks was wrong.

### Programs

On a Mac Fleet asks `ps` and `lsof`, and on Linux it reads `/proc`. It keeps only how many programs work in each worktree: not their names, and not what they were started with.

**Your own programs.** If one of them does not show what it uses, it can be in any worktree. Then all of them stay, as `activity-unknown`. On Linux this is so for each program that guards its memory, such as `ssh-agent`. A program counts as yours if it has your rights, whoever started it.

**The programs of other users.** A Mac tells only root what these have open, and Linux too. This does not keep a worktree, because then none could ever go. So Fleet says it each time: in a line under the list, in the problems of `processes`, and as `has_other_users: false` in the facts of each worktree. If a program of another user changes something, that file has a new time. If it only reads, or waits, nothing shows it.

On Linux Fleet does not see a file that a program only has loaded in its memory, such as a library, and not open or as its own program.

Tasks and programs are looked at once, at the beginning. Something that starts after that and changes a file gives it a new time. Fleet can have passed that file already, so this is no promise: what removes a worktree has to compare everything again.

## Files with a filter

A repository or a person can name a program that changes a file before Git keeps it (`filter` in `.gitattributes`), for example to leave out a password or the results in a notebook. What is in the folder is then more than what Git has, and Git does not say so. So each file with a filter keeps the worktree. The one of Git LFS does not, because that keeps the whole file in the repository.

Fleet only knows the filters of this moment, and there are two ways to miss one:

- A filter that somebody took away after a file was added. Git still remembers the size and time of that file, and says that nothing changed.
- On a paired computer, one in a file that `XDG_CONFIG_HOME` or `GIT_CONFIG_GLOBAL` leads to. Fleet follows these, but over SSH they are often not set.

So `removable` is no promise for such a file. What removes a worktree has to compare what is really in each file with what Git has.

Git can also change line endings, and what is between `$Id:` and `$`. That does not keep a worktree.

## Files that Git ignores

Git does not say anything about these when you remove a worktree. An `.env` with passwords can be the only one there is. So each ignored file keeps the worktree, except what a program can make again:

| What | If |
|---|---|
| `node_modules`, `dist`, `build`, `coverage`, `.next`, `.nuxt`, `.output`, `.svelte-kit`, `.astro`, `.turbo`, `.parcel-cache`, `storybook-static` | `package.json` is next to it |
| `target` | `Cargo.toml` or `pom.xml` is next to it |
| `.build`, `Pods`, `vendor` | `Package.swift`, `Podfile` or `composer.json` is next to it |
| `.dart_tool`, `build` | `pubspec.yaml` is next to it |
| `venv`, `.venv` | `pyvenv.cfg` is in it |
| `__pycache__`, `.pytest_cache`, `.mypy_cache`, `.ruff_cache` | Always |
| Any folder | It has a valid [`CACHEDIR.TAG`](https://bford.info/cachedir/) |
| `.DS_Store`, `.eslintcache`, `.stylelintcache`, `*.pyc`, `*.pyo`, `*.tsbuildinfo` | Always |
| A link | Always. What it leads to stays |

This only counts if Git ignores it. A `dist` that is not ignored is `untracked`.

**Passwords and keys count in these folders too.** A file with the name `.env`, `.env.*`, `*.pem` or `*.key` keeps the worktree, for example `dist/.env`. There are two exceptions: all below a `node_modules`, and the public certificates that come with some packages (`certifi/cacert.pem` and `ca-bundle/res/cacert.pem`). Fleet looks only at the name. If you keep another file of your own in an ignored `dist`, this list is wrong for you.

You see how many files there are and the names of the first five, and never what is in them.

## Size

This is what [`fleet disk`](disk.md) says about the folder, with [the same limits](disk.md). What becomes free can be less: a clone or a hard link takes no space of its own, and two worktrees can both count the same one. `shared_bytes` is the part that can belong to a clone. What Git keeps for all worktrees together is not in it.

## JSON

`--json` gives [`fleet.worktrees`](../tests/client/worktrees.json). `worktrees`, `tasks` and `processes` are [sources](readers.md), and `null` if nobody looked yet. In `worktrees.data`:

| Field | Meaning |
|---|---|
| `projects_read_at_ms` | When somebody looked for the projects |
| `removable`, `removable_size` | How many can go, and their sizes added up |
| `worktrees[].verdict` | `state` is `removable`, or `protected` with all `reasons` |
| `worktrees[].facts` | What the verdict comes from. `null` means that nobody knows. `is_list_whole` is `false` if Git did not tell all worktrees of the repository |
| `worktrees[].size` | `null` if it was not measured |
| `worktrees[].problems` | What could not be read |
| `left_out` | How many did not fit. They do count in `removable` |

The exit code is 1 if one of the three sources failed completely.

## Is the work merged?

Fleet looks whether the work is in the default branch of the remote. It asks only the Git on this computer, about what was fetched last. It uses no network and does not ask GitHub, so after a merge you first have to `git fetch`.

The default branch is what `refs/remotes/origin/HEAD` points to, which `git clone` makes. That has to be a branch of `origin` itself. Fleet does not guess a name like `main`. If it is not there, the answer is `unknown`, and `git remote set-head origin --auto` makes it.

| `state` | Meaning |
|---|---|
| `ancestor` | The commit itself is in the default branch |
| `same-result` | Merging would change nothing, as after a squash or a rebase |
| `not-merged` | None of these |
| `unknown` | Git could not say it, and `problem` has the reason |

| Other field | Meaning |
|---|---|
| `into` | The full name of the default branch that this is about, or `null` |
| `own_commits` | How many commits are not in it. After a rebase or squash this is not 0 |
| `is_unused` | `true` if nobody made a commit here since the worktree was made. Then `ancestor` does not mean that something was finished. `null` if the log of Git does not tell |

### How sure this is

**`not-merged` can be wrong, and that is the safe side.** Fleet compares each file that the work changed. If somebody changed the same lines again after a squash, or gave the file another name, the work cannot be found any more. It is `unknown` if the work changed more than 2,000 files or the names of those take more than 128 KiB, if both sides changed more than 100 files, if such a file is larger than 4 MiB, or if both sides were merged into each other so that the history has more than one place where they part.

**The other values mean that the work was in the default branch.** There are two things to know:

- `ancestor` is about the history. If the work was merged and undone later, it is still in the history, and this is still the answer.
- `same-result` is about the files as they are at the end. The separate commits and their messages are only in the branch, which stays when a worktree is removed.

Git can also tell which single commits have one with the same changes (`git cherry`). Fleet does not use that. It ignores spaces, which mean something in some languages, and it does not notice that a change was undone in between.

### Commits that only the worktree knows

Commits on a branch stay when a worktree is removed. That is different for a worktree without a branch, and for commits that only the log of the worktree still has, for example after an interactive rebase. Fleet counts those that no branch, tag, stash or log of the branch has. The stash belongs to the whole repository, so it stays.

### It changes nothing

Fleet writes nothing in a project. Git gets the same settings as for [`fleet projects`](projects.md#how-it-asks-git), so the repository cannot make it start a program or use a network. Replaced commits (`git replace`) do not count.

Git can also merge two commits without changing a file, but it then writes in the repository. So Fleet does not use that. Files that it has to compare are for a moment in Fleet's own folder, in [`scratch-<number>`](storage.md).
