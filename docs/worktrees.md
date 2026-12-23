# Old worktrees

A worktree is a checkout that `git worktree add` made. This page is about how Fleet finds out whether one is still needed. No command shows it yet.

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

**`not-merged` can be wrong, and that is the safe side.** Fleet compares each file that the work changed. If somebody changed the same lines again after a squash, or gave the file another name, the work cannot be found any more. It is `unknown` if the work changed more than 2,000 files or the names of those take more than 128 KiB, if both sides changed more than 100 files, or if such a file is larger than 4 MiB.

**The other values mean that the work was in the default branch.** There are two things to know:

- `ancestor` is about the history. If the work was merged and undone later, it is still in the history, and this is still the answer.
- `same-result` is about the files as they are at the end. The separate commits and their messages are only in the branch, which stays when a worktree is removed.

Git can also tell which single commits have one with the same changes (`git cherry`). Fleet does not use that. It ignores spaces, which mean something in some languages, and it does not notice that a change was undone in between.

### Commits that only the worktree knows

Commits on a branch stay when a worktree is removed. That is different for a worktree without a branch, and for commits that only the log of the worktree still has, for example after an interactive rebase. Fleet counts those that no branch, tag, stash or log of the branch has. The stash belongs to the whole repository, so it stays.

### It changes nothing

Git gets the same settings as for [`fleet projects`](projects.md#how-it-asks-git), so the repository cannot make it start a program or use a network. Replaced commits (`git replace`) do not count.

Git can also merge two commits without changing a file, but it then writes in the repository. So Fleet does not use that. Files that it has to compare are for a moment in Fleet's own folder, in [`scratch-<number>`](storage.md).
