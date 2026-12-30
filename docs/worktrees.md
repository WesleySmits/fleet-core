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

**This only looks. [`fleet worktrees remove`](#remove-one) removes the ones that you name.** What a worktree has that is in no commit, [`fleet worktrees save`](#move-them-to-a-backup) can move to a backup, and `restore` puts it back. Without `--refresh` you see the last result at once. With `--target ID` you see the worktrees of a paired computer, which looks itself.

**A stored result is only a view.** A minute later somebody can work in a worktree that could go before. So Fleet never acts on a stored verdict. What changes or removes a worktree looks at that one again, directly before.

If Fleet removed one after the last look, it is in a part `Gone`, and one that Fleet changed, or can have changed, is in a part `Look again`. The sizes and numbers stay those of the last look: [how that works](operations.md#lists-from-before-an-operation).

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
| `closed-pull-request` | Not merged either, but [somebody closed its pull request](#work-of-a-closed-pull-request), and GitHub still has the commit. Only if you asked for that |
| `integrated-pull-request` | Not merged itself, but [a bigger pull request that was merged](#work-in-a-bigger-pull-request) says that it has this work. Only if you asked for that |
| `submodules` | It has submodules, or had them. They can hold work of their own |
| `nested-repository` | There is another repository or checkout in it, of Git, Mercurial, Jujutsu or Subversion |
| `other-disk` | Another disk begins in it |
| `activity-unknown` | It is not known whether something happens in it, for example because the tasks could not be read, or because one of your own programs does not show what it uses |
| `incomplete` | Something else could not be read. `problems` says what |

Git finds a changed file by its size and its times, and compares whole seconds. So it misses a change that keeps the size, puts the exact time back, and is made in the same second in which Git looked at the file before.

A worktree that is on a disk that is away is `incomplete`, and not `folder-missing`. So is a folder that is no longer what Git means, for example because another repository is there now. A copy that was made without Git is not in the list.

Git says nothing about a worktree of which its own notes in `.git/worktrees` are damaged. If Fleet finds more notes than Git tells about, or cannot read them, the list has a problem, and all worktrees of that repository are `incomplete`. The problem says what you can do.

## Remove one

```sh
fleet worktrees remove 9c2b7a10d4e5 --dry-run
fleet worktrees remove 9c2b7a10d4e5 77ab01c2d3e4
fleet worktrees remove 9c2b7a10d4e5 --target laptop
```

**This cannot be undone.** The folder goes with everything in it, also what Git ignores. A commit does not have everything of a file either: the tags and other extra attributes that macOS keeps with it go too. So does what Git keeps for this worktree alone: its log, its own settings (`config.worktree`), its own references, and a commit message that is not finished. **The branch stays**, with all its commits and its own log. So do stashes, the other worktrees and the main checkout.

You see each one with its whole path, project, branch, commit and size, and then you have to type `yes`. No option leaves that out. An agent can only [pass on your yes](operations.md#pass-on-a-yes) to exactly this list. `--dry-run` shows the same and removes nothing. The plan with its question and code in one document comes from [`--review --json`](operations.md#in-one-document). You name each one: there is no option for all of them. Something that has to stay is refused with all its reasons, before any question, and then nothing is removed at all.

It is an [operation](operations.md) with one step for each worktree, at most 200. A [paired computer](pairing.md#what-the-target-allows) looks and removes itself, and only if its owner allowed that. **Only on a disk with APFS on a Mac, and only on one with ext4 on Linux.** Fleet refuses every other kind, for the plan too, and [the limits on Linux](disk.md#on-linux) for a folder with two paths and after a crash are the same as there.

### What GitHub knows about it

Git here cannot always tell what happened to work. Fleet can ask GitHub, only if you say so each time:

```sh
fleet worktrees --refresh --pull-requests
```

It asks about each worktree that Git here does not call merged. Fleet asks with `gh`, the program of GitHub, and the login that `gh` has there. It never sees or copies that login. GitHub hears the name of the repository, the branch and the commit. It has to be a repository on github.com. Without `gh`, or without a login, the worktree stays as it is, and the list has a problem. With `--target` the other computer asks, so it needs its own `gh`. A Mac can keep that login where a connection over SSH cannot read it.

What a list says is no permission. The options below ask GitHub again for the plan, and once more after your yes. If it gives another answer then, or none, the step is `blocked` and nothing is gone. Without these options nothing here uses the network. So the next `--refresh` without `--pull-requests` says `not-merged` again.

GitHub finds a pull request by its commit with its search, which can be behind for a moment or miss one. Then the worktree stays.

### Can go with confirmation

After a refresh with `--pull-requests`, the table groups worktrees whose only reasons to stay are a closed pull request, inclusion in a bigger one, or both. The row shows which option to try with `--dry-run`. If both apply, Fleet suggests `--closed-pull-request`. Any other reason keeps the worktree under `Stays`.

These candidates still have the JSON verdict `protected` and do not count towards the `Can go` total. The plan checks stronger evidence than the list and can still refuse a candidate. Every removal requires confirmation.

### Work that was merged as one commit

After a squash merge the default branch does not have your commits. Mostly [Git here still sees](#is-the-work-merged) that merging would change nothing. If somebody changed the same lines since, it does not. GitHub knows which pull request it was:

```sh
fleet worktrees remove 1d2e3f405162 --merged-pull-request --dry-run
fleet worktrees remove 1d2e3f405162 --merged-pull-request
```

It counts as merged, and the list shows it under `Can go`, only if all of this is so:

- the last commit of a pull request in this repository is **exactly** the commit of the worktree. One more commit on either side, and it stays
- GitHub merged it into the default branch, and that is the same one that Git here knows as `refs/remotes/origin/HEAD`
- the default branch on GitHub has the merge commit **now**
- there is no other reason to keep it. Changes, local files, programs, tasks and the 24 hours count as always

A worktree that Git here already calls merged is refused with this option, because it needs none.

### Work in a bigger pull request

Sometimes somebody closes a few pull requests and puts their work in a new one. If that one was merged and lists the closed one, the worktree gets the reason `integrated-pull-request`, and the list says which two they are:

```text
Pull request #12 has this commit, and newer ones after it, and was closed without a merge. #30 lists it, and was merged into 'main'. Fleet did not compare the work.
```

**Fleet never calls this merged, and it does not count as one that can go.** The list in a pull request is what its author says. The author can have left something out or changed it. The first part tells whether the closed one ends with exactly the commit of the worktree, or went on after it.

Fleet also recognizes an explicit list in one bullet such as `- Integrate #11, #12 and #13 against current main`. Only the numbers in the list count. For a multiline list, use a heading such as `## Integrated pull requests`, `**Includes:**` or `Combines the following PRs:`. Each line has to begin with the pull request:

```markdown
## Integrated pull requests

- #11 Cart
- #12 Pay
```

The verbs are integrate, include, combine and consolidate, as in `integrated` or `integrates`. A sentence, a table, a link somewhere else or the name of a branch says nothing. A line with a word such as `not` or `partly` does not count, and neither does an open box. The merged one has to be in the same repository, and in its default branch as [above](#work-that-was-merged-as-one-commit). Fleet looks at 5 closed ones with the commit, at the last 100 commits of each, and at the last 50 places that name it. What somebody removed from a pull request with a forced push is not found.

If that is enough for you, name the worktrees yourself:

```sh
fleet worktrees remove 1d2e3f405162 --integrated-pull-request --dry-run
fleet worktrees remove 1d2e3f405162 --integrated-pull-request
```

This is stricter than the list above, and asks for all of this:

- **exactly one** closed pull request that was not merged has the commit of the worktree, as its last one or an earlier one. Your branch can have any name, also one that GitHub never saw, or none. No open pull request has the commit, and no other merged one
- **exactly one** merged pull request in the same repository lists that one, as above. Nothing else in its text about that number has a word such as `not` or `reverted`
- it was merged into the default branch, that is the same one that Git here knows as `refs/remotes/origin/HEAD`, and the default branch on GitHub has the merge commit **now**
- GitHub still has the commit **now**: `refs/pull/NUMBER/head` of the closed one is there, is at its last commit, and has the commit of the worktree in its history. GitHub keeps that reference also after somebody deletes the branch. You can get it back with `git fetch origin refs/pull/NUMBER/head`
- there is no other reason to keep it. Changes, local files, programs, tasks and the 24 hours count as always

If there is more than Fleet looks at, such as more than 5 pull requests, 50 places or more that name the closed one, or 100 commits or more without this one, it does not guess and the worktree stays.

Fleet finds the pull requests with the search of GitHub. If that misses another open one with the same commit, Fleet does not know of it. The commit is still on GitHub then.

The question says `THIS COMMIT IS NOT MERGED ITSELF`, both numbers, the merge commit, and where GitHub has the commit. All of that belongs to your yes. If one of them is different after it, also if the new answer would be enough by itself, the step is `blocked`. Your own branch stays.

### Work of a closed pull request

Sometimes work is not merged and never will be: somebody closed its pull request.

```sh
fleet worktrees remove 1d2e3f405162 --closed-pull-request --dry-run
fleet worktrees remove 1d2e3f405162 --closed-pull-request
```

**This work is not merged, and Fleet never says that it is.** With `--closed-pull-request` you choose to remove it all the same. That is for exactly the worktrees that you name, and only if all of this is so:

- the worktree has a branch
- the branch with the same name on GitHub is at exactly the commit of the worktree **now**. So all commits are still there
- a pull request of that branch, in the same repository, was closed at that commit and not merged
- no other pull request of that branch is open, and none was merged at that commit
- there is no other reason to keep it. Changes, local files, programs, tasks and the 24 hours count as always

A worktree of which the work is merged, or that has to stay for another reason, is refused with this option, so use two commands. If [a bigger one](#work-in-a-bigger-pull-request) lists this one, that changes nothing here: what counts is that GitHub still has the commit. You see `THIS WORK IS NOT MERGED` and the number of the pull request in the question. Your own branch stays too. After that, somebody can still delete the branch on GitHub.

### What Fleet does after your yes

1. It looks at the worktree completely, as in [the rules below](#when-one-can-go). It has to be one that can go, still.
2. It lets Git read every file that Git follows, and compares that with the commit. Usually Git only looks whether the size and the times of a file changed, and then it does not know everything: a [filter](https://git-scm.com/docs/gitattributes#_filter) can have left something out before. Line endings do not count. For a file of Git LFS, Fleet compares the size and the SHA-256 with what the commit says about it. It does not look whether Git LFS still has that file.
3. It reads the names and times of everything in the folder, and in what Git keeps for this worktree alone. All of it has to be as it was in the plan: the folder itself, the branch, the commit, what Git keeps for it, and each file and folder. A change that came during the first two steps shows here too.
4. It deletes the files, and compares each one again directly before. The file `.git` goes last, so until then Git and Fleet still know the worktree.
5. If the folder is gone, Fleet deletes what Git keeps for this one worktree, in `.git/worktrees`. That is only if its branch is still at the same commit, Git did nothing in it since step 3, and nothing that the rest of the repository needs is in it. Fleet compares each file again here too. With that, Git has forgotten the worktree.

Fleet does not use `git worktree remove` for this. That command deletes the folder that is at the path at that moment, also if somebody just put another one there.

If one of the first three is not right, the step is `blocked`, says why, and nothing in the worktree has changed. Fleet starts no hook and no filter of the repository, also not one from its settings.

### If it stops halfway

Something new or changed during the deletion stays, and Fleet stops there. The step is `failed`, never `done`. The same goes for a crash, Ctrl-C or a loss of power, and `fleet reconcile RUN` tells it afterwards. What is already gone is in the commit or can be made again. Fleet says what you can do:

| What is left | What to do |
|---|---|
| A part of the worktree | `git checkout-index -a -q` in it brings back every file of the commit that is gone. It leaves files alone that are there, so also what somebody just changed. `git restore .` would write over those. Packages and builds you make again. If you still want to remove it, wait until it is quiet for a day, and give the command again |
| A folder without `.git` | It is no worktree any more. That file goes last, so mostly this is something new that came in. Keep what you need, delete the folder, and let Git forget it as in the next row |
| No folder, and Git still knows it | If you miss nothing, `git worktree prune` in the project makes Git forget it. Look first with `git worktree prune -n`: Git forgets **every** worktree of the project of which the folder is not there, also one on a disk that is not connected now. Somebody can have made a commit in it at the last moment without a branch. Git has that as long as it knows the worktree. If it is locked, both do nothing and say nothing, so use `git worktree unlock` with its path first |
| Something else at the same path | Somebody put a folder or a file there after the worktree was gone. Fleet leaves it alone. If it is the worktree from a backup, Git can have forgotten it, and then Git does not work in it. Your files are there |

`git worktree prune` never deletes a folder outside `.git`. Do not use `git worktree remove` here if something is at the path.

If Fleet is stopped while it deletes what Git keeps, Git still lists the worktree as `prunable`, and the others stay as they are. Only at the very end a crash can leave an almost empty folder in `.git/worktrees` that Git does not name. Then all other worktrees of the project are `incomplete` until `git worktree prune`, and Fleet says so.

It is `done` if the folder is not on its disk any more, Git does not know it, and nothing else is at the path. If its disk is not connected, the step is `unknown`, and `fleet reconcile RUN` tells more when it is back.

**On Linux Fleet cannot look for a folder that is not at its path.** While it deletes, it knows for sure that the folder went. But if it was stopped at the very end, or somebody else moved the worktree, it says that nobody can tell whether it was deleted or moved. If Git still knows the worktree, `git worktree repair` in a moved one tells Git the new place. If you did not move it and miss nothing, it was deleted, and `git worktree prune` is for what Git still knows.

### What you cannot rely on

- **A program or a task that starts after Fleet looked for those**, and changes nothing yet. It loses its folder. If it writes something, Fleet stops.
- **There is a moment between the last look at a file and its deletion**, of some microseconds. Another program that puts a new file under the same name exactly then loses it.
- **An edit that hides itself.** If a file has more than one name, Fleet sees a change by the time that somebody wrote in it. After the comparison with the commit it misses one that puts the old time back.
- **A file of your own in an ignored folder**, if [these rules](#files-that-git-ignores) say that the folder can be made again, or if it fits a pattern that [you gave for a build](#builds-in-other-places).
- **Two worktrees that share files** which no other folder has, not even a package manager. When the first one goes, those files change in the second one, so that one is `blocked` and has to be quiet for a day again.
- **Space that becomes free**: see [the same for folders](disk.md#what-you-cannot-rely-on).

With `--json` you get the same documents as for [stopping a container](services.md#json). A step is `{"remove-worktree":{…}}`. `worktree` is the ID, `own_dir` what Git keeps for this one worktree, `volume` the ID of the disk, and `contents` a digest of which files and folders there are and when each one changed. The sizes mean the same as for [a folder](disk.md#delete-some-of-it).

## When something last happened

This is the newest of:

- the times of all files and folders in it, also of those that Git ignores
- what Git keeps for this worktree alone, such as its index, its log and its own references
- the last commit
- the last activity of a T3 Code task in it

The time of a file is when its contents or its settings changed. So a file that was unpacked or copied with an old time is still new. For a file that has more names (a hard link) only the time of its contents counts. Some package managers share files between projects like that, and one more project would make all others look new.

24 hours is long enough for work that somebody leaves in the evening and goes on with the next day. A time in the future keeps a worktree too, because then one of the clocks was wrong.

### Programs

On a Mac Fleet asks `ps` and `lsof`, and on Linux it reads `/proc`. It keeps only how many programs work in each worktree: not their names, and not what they were started with.

The answer of `lsof` can be of any size, because one program that watches many projects has each file of them open. Fleet reads it while it comes and keeps almost nothing of it. If it takes more than 20 seconds, stops in the middle of a line, ends with an error or holds something that Fleet does not know, nothing of it counts, and all worktrees are `activity-unknown`.

On Linux a program can see a folder at another path, such as in a container or after `mount --bind`. Fleet translates the paths of your own programs back to those that you have. Sometimes that cannot be done, such as after `umount --lazy`, or for a program with mounts of its own that also cannot leave a folder (`chroot`). If such a program uses something on a disk with ext4, it counts as one that does not show what it uses.

**Docker Desktop on a Mac.** All its containers run in one virtual machine, and for macOS that is one program. If it has something open in a worktree, the worktree is `in-use`, and Fleet asks that Docker which containers mount it. The list, and each refusal, then says one of these:

| `facts.docker.state` | Meaning |
|---|---|
| `mounted` | These containers mount the worktree, a part of it or a folder around it. `running` and `stopped` have their number and the first names |
| `not-mounted` | No container that Docker shows does that. The machine has files open all the same, and Fleet does not know why |
| `unknown` | Docker did not answer in 12 seconds, or did not say of each mount where it is. `problem` has the reason |

**This only explains. It never makes a worktree removable.** Files that are only open to read count, and that nothing mounts it now does not prove that nobody uses it. If other programs work in it too, Fleet says how many. What you can do about a `not-mounted` is up to you: Fleet stops nothing and restarts nothing.

Fleet knows this machine by two files that it has open: the program for virtual machines of macOS itself, and the disk of Docker Desktop at its usual place in your `Library`. The name of a program is not enough. It compares the folders themselves and not their text, so a link or other capitals do not matter. Of a container it asks for the name, whether it runs, and its mounts, never the environment or arguments. What it cannot see:

- a machine of another app, such as OrbStack or Colima, or a disk of Docker Desktop that you moved. That is one more program
- containers that `docker ps` leaves out, such as those of extensions, of Kubernetes itself, or of a Docker in a container
- a mount without any open file. Then the worktree is not `in-use` because of Docker, and Fleet does not ask

**Your own programs.** If one of them does not show what it uses, it can be in any worktree. Then all of them stay, as `activity-unknown`. On Linux this is so for each program that guards its memory, such as an `ssh-agent` that you started in a shell. Only what belongs to the login itself does not count, because it works in no project: your `systemd` with its helper `(sd-pam)`, the `sshd` of your connection, and the `ssh-agent` and `gpg-agent` that Ubuntu itself starts for you. If you made one of those work in a worktree, Fleet does not see that. A program counts as yours if it has your rights, whoever started it.

On Linux all of them stay too if Fleet does not see every program: in a container or another sandbox with its own list of programs, or if `/proc` is mounted with `hidepid`.

**The programs of other users.** A Mac tells only root what these have open, and Linux too. This does not keep a worktree, because then none could ever go. So Fleet says it each time: in a line under the list, in the problems of `processes`, and as `has_other_users: false` in the facts of each worktree. If a program of another user changes something, that file has a new time. If it only reads, or waits, nothing shows it.

On Linux Fleet does not see a file that a program only has loaded in its memory, such as a library, and not open or as its own program. Nor does it see what one thread has open for itself alone, or what a program uses through an overlay or a FUSE mount, such as a container that got the worktree with `:O`.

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
| `.phpstan-cache` | Nothing is in it but files that PHPStan makes, under the names that it gives them |
| `.DS_Store`, `.eslintcache`, `.stylelintcache`, `*.pyc`, `*.pyo`, `*.tsbuildinfo` | Always |
| A link | Always. What it leads to stays |

This only counts if Git ignores it. A `dist` that is not ignored is `untracked`.

**Passwords and keys count in these folders too.** A file with the name `.env`, `.env.*`, `*.pem` or `*.key` keeps the worktree, for example `dist/.env`. There are two exceptions: all below a `node_modules`, and the public certificates that come with some packages (`certifi/cacert.pem` and `ca-bundle/res/cacert.pem`). Fleet looks only at the name. If you keep another file of your own in an ignored `dist`, this list is wrong for you.

You see how many files there are and the names of the first five, and never what is in them.

### Builds in other places

Some projects build into a folder that also could have your own work, such as `assets/js`. Only you can say that, in `~/.config/fleet/worktrees.toml` on the computer with the worktrees:

```toml
schema = 1

[[outputs]]
project = "/home/example/Projects/shop"
folder = "assets/js"
from = ["package.json", "src/main.ts"]
files = ["*.js", "*.js.map", "chunks/*.js"]
```

| Field | Meaning |
|---|---|
| `project` | The absolute path of a checkout. The rule counts for all worktrees of its repository |
| `folder` | Where the build writes, from the top of each checkout |
| `from` | At least one file that it is built from. All of them have to be in the worktree, as files that Git does not ignore |
| `files` | At least one pattern for what the build writes, from `folder`. A `*` stands for a part of one name, so never for a `/`. `*` alone is not allowed |

**Everything in that folder has to fit.** One other file, a link, a file with a password or key as above, or more than 100,000 files and folders, and the folder keeps the worktree as before. The rule is only about what Git ignores: what is staged, changed or untracked keeps the worktree as always. So choose narrow patterns: your own `notes.js` fits `*.js`.

Fleet reads this file for each look, and again directly before it removes something. A file with the same name in a checkout, or something from another computer, never counts. If anything in it is wrong, none of it counts: the list says so, and `remove` and `save` stop.

## What is in no commit

A worktree that has to stay often holds only a few files that matter. This shows which:

```sh
fleet worktrees changes 1d2e3f405162
```

```text
/home/example/worktrees/shop/cart
Compared with 1a2b3c4d5e6f on cart

What              Size  Path
ignored        4.0 KiB  .env
deleted              -  docs/old.md  (staged)
new           12.0 KiB  notes/
changed        4.0 KiB  src/cart.ts

4 in no commit, 20.0 KiB
```

The ID is in the list of `fleet worktrees`. Fleet looks at that moment, and stores nothing. You see paths and sizes, and never what is in a file.

| What | Meaning |
|---|---|
| `changed` | The last commit has another version, or another mode. Also if a folder came in the place of a file: then it is there once, with `is_folder` in JSON |
| `deleted` | The last commit has it, and the worktree has not |
| `new` | The last commit does not have it. A folder in which everything is new is there once, as `is_folder` in JSON |
| `ignored` | One of the [files that Git ignores](#files-that-git-ignores) and that nothing can make again |
| `conflicted` | A merge stopped here |

`staged` says whether it is ready for the next commit. It is `other` if the version that is ready is not the one in the folder. Then there are two versions that no commit has. It is also `other` for a new file that was staged, or announced with `git add -N`, and that is gone from the folder.

For `git status` a file is only gone if a folder came in its place. It says nothing about what is in that folder. Fleet does. If the disk has that folder with another spelling, such as an accent that is written in another way, Fleet only says that it is there, and the list is `partial`.

**Git does not say everything.** It is silent about a file of which it was told to look away, about one that a filter changes, and about what is in a submodule. `hidden` has how many of these there are and the first five, and the table says so too. Then nobody knows whether they changed.

**It is about files, and it is what Git knows.** Commits that are on no branch, a merge that is not finished, and what Git keeps for one worktree alone, such as `ORIG_HEAD` and refs below `refs/worktree`, are not in it. Git also compares a file only if its size or times are not as they were when it last looked. So it says nothing about a file that a filter changed at that time, if nothing names that filter any more.

JSON is [`fleet.worktree-changes`](../tests/client/worktree-changes.json). `changes` is a [source](readers.md): `partial` if there can be more than the list says, for example because a name is not UTF-8, or because the commit has a name that Git itself never gives a file, such as `../x` or `sub/.git/config`. Fleet does not look at such a path.

## Move them to a backup

```sh
fleet worktrees save 1d2e3f405162 --dry-run
fleet worktrees save 1d2e3f405162
```

This moves everything of `fleet worktrees changes` to a [backup](#the-backups), and the worktree gets the versions of the last commit back. Then `git status` has nothing to say about it. **Nothing gets lost and `restore` puts it back, so Fleet does not ask for a `yes`.** With `--dry-run` you see what would move. A program that lets a person decide can ask for [`--review --json`](operations.md#in-one-document). With the code of that, Fleet only goes on if exactly the same files would move. This is the same for `restore`.

It is an [operation](operations.md) with one step. A [paired computer](pairing.md#what-the-target-allows) does it with its own files, and only if its owner allowed it.

**The worktree counts as [`recently-active`](#when-something-last-happened) for a day after this**, because files in it changed. So it can go the next day at the earliest, if nothing else keeps it.

### When it refuses

Fleet looks at this one worktree for the plan and again directly before it moves anything. It leaves all of it as it is if:

- one of these reasons is there: `main-checkout`, `folder-missing`, `task-active`, `in-use`, `recently-active`, `activity-unknown`, `incomplete`, `locked`, `operation-in-progress`, `conflicted`, `submodules`, `nested-repository`, `other-disk` or `hidden-changes`. A terminal that is in the folder is `in-use` too
- **a file has another version ready for the next commit than there is in the folder** (`other` in the list). Then there are two versions, and Fleet can keep only one. Commit the one that is ready, or take the one in the folder with `git add`
- **a file is staged or announced with `git add -N`, and is gone from the folder.** Only Git has something of it then. `git checkout-index` with its path brings it back, and never replaces a file
- **the commit has a path that Git itself never gives a file**, such as `../x` or `sub/.git/config`, or a link with the name `.gitmodules`. Fleet writes nothing there, and not one file moves
- the worktree is on another disk than the Git folder of the project. Fleet moves by changing names, which works only on one disk
- the disk cannot give a file a new name without replacing another one
- Git knows a file by another name that this disk takes for the same one, such as `Cart.ts` and `cart.ts`, or an accent that is written in another way. This is also so after `git mv cart.ts Cart.ts`. Give it the old name back, or commit the new one
- a file belongs in a folder that is now a link or a file, also if Git ignores that
- `fleet-saved` in the Git folder is a link, a file, or on another disk
- a name is not UTF-8, there are more than 2,000 changes, or their paths together are too long for `manifest.json`, which can be 1 MiB. A new folder is one change

If a folder came in the place of a file, that folder moves as it is, also if it is empty or if Git ignores what is in it.

### How it moves

- **Files are never copied and deleted. They only get another name.** So the contents, the rights, the times and the extended attributes stay as they are. A program that still has a file open goes on writing in the backup.
- **First the list, then the files.** `manifest.json` is on the disk before the first file moves, and nobody changes it afterwards. What is in the backup and what is not, Fleet finds out by looking. So if Fleet is stopped, or the power fails, half a backup is a backup too, and nothing has to be repaired. `restore` puts back what is in it.
- **Nothing is replaced.** If a new file appears at a place at that moment, it stays, and the step is `failed` and names it. The other files still move.
- **Links are not followed.** If a folder becomes a link at that moment, nothing goes through it.
- **What was staged is not staged any more.** This is the last thing that changes. If Fleet is stopped before that, Git can say that these files are staged and different. Put the backup back, and everything is as it was.

**If something cannot move, the rest still does.** A folder that you may not write in, or a locked file, stays where it is. Then the step is `failed`, and `said` has how many changes are in the backup. Fleet shows the command that puts them back. "At least" in front of it means that a part of the backup could not be read. Without `said` nothing moved, or a Fleet from before 0.5.0 could not read a part of it.

If the step is `failed`, or Fleet was stopped, the ID of the operation is the ID of the backup. `fleet worktrees saved` shows what is in it.

If the disk does not promise to keep what moved, but everything is in its place, the step is `done` and says so in `said`. This is the same for `restore`.

### What you cannot rely on

- **Filters are not run**, because they are programs. A worktree with a filter counts as `hidden-changes`, so `save` leaves it. Only Git LFS is different: there the version of the commit comes back as Git keeps it, which is the small file that names the large one. `git lfs checkout` puts the large one back.
- **The version of the commit comes back exactly as Git keeps it**, also if `.gitattributes` has `ident` or `working-tree-encoding` for it. With `ident`, `$Id$` is not filled in, and Git does not call the file changed. With `working-tree-encoding` the file is in UTF-8, and Git calls it changed.
- **Git can still call a file changed that is exactly as in the commit**, because of line endings or that encoding. Fleet says so then. Nothing is lost.
- **There is a moment between the last look at what is staged and the change of the index**, of some milliseconds. What somebody stages exactly then is not staged any more. The file in the folder stays. If the staged version was another one than that, only a loose object in Git still has it, which `git fsck --lost-found` finds until Git cleans up.
- **Only files move.** What Git itself keeps for this worktree is not in the backup: commits that are on no branch, `ORIG_HEAD`, refs below `refs/worktree`, and the message of a commit that you did not finish. A `save` changes nothing of it, but it goes if you remove the worktree.
- **An accent in the name of a file can be written in another way after a `restore`** on a Mac, because Git does that. For the disk it is the same name.
- **Empty folders can stay**, in which files were that Git ignores.
- **A program that starts to use the worktree just after the last look** finds the versions of the commit.

## Put a backup back

```sh
fleet worktrees restore 5e6f708192a3b4c5d6e7f8091a2b3c4d
```

The ID is in the list of `fleet worktrees saved`. All that is in the backup goes back to where it was, with the same contents, rights and times. What was deleted is deleted again: the version of the commit goes to the backup. **Nothing is staged again.**

**It never overwrites anything.** A place has to be empty, or have exactly the version of the commit. If one place has something else, nothing goes back at all, and Fleet names it. Fleet looks again at each version of the commit after it moved that aside. If somebody just changed it, Fleet puts it back and stops.

If a save or a restore was stopped halfway, the version of the commit can be in the backup already while Git made the same file again. Then Fleet moves the one in the backup to `twice`, and goes on.

It also refuses if a task or a program is at work in the worktree, during a merge or a rebase, and for the main checkout. It does not matter that something happened recently, and Fleet does not look at the commit: you can have made new ones, as long as these files are the same in them.

**If the worktree is gone**, make one at the same path, with the branch or commit that `manifest.json` names, and then restore:

```sh
git worktree add /home/example/worktrees/shop/cart cart
```

It has to be a worktree of the same project. If Git uses Git LFS or other line endings for a file, that file is not exactly the version of the commit then, and Fleet says that it is in the way. Look whether it has anything of yours, move it away, and give the command again.

Folders that are gone are made again, with the usual rights. If a restore was stopped halfway, give the same command again.

## The backups

`fleet worktrees saved` shows the backups that Fleet made of such changes, where they are, and how much is still in them.

A backup is a folder `fleet-saved/<ID>` in the Git folder that all worktrees of a project share, mostly `.git`. It stays when the worktree is removed. **It goes when somebody deletes the project.** `manifest.json` in it says what was saved, and from where. `files` has what you made, under the same paths. `committed` has versions of the commit that are not in the worktree, and `twice`, which is mostly not there, more of those. So you can also take a file out yourself.

Fleet never deletes a backup, also not an empty one after a restore. You can delete its folder yourself. A folder in `fleet-saved` without a `manifest.json` is from an operation that was stopped before anything moved, and has nothing of yours.

JSON is [`fleet.backups`](../tests/client/backups.json). If the folder of a backup is gone, `contents` is `null` and `problem` is `missing-file`. That is no failure of the command. If one cannot be read for another reason, the exit code is 1. The others are still in the list. If the record of Fleet about it is damaged, `saved_at_ms`, `folder` and `path` are `null` too, and `problem` says where the backup itself is.

**A backup moves with its project.** After `git worktree repair` in the project, which Git needs too, Fleet finds it at the new place.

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
| `worktrees[].facts.docker` | What [Docker Desktop](#programs) says if it is one of the programs. Left out if it is not |
| `worktrees[].facts.pull_request` | [What GitHub says](#what-github-knows-about-it). `state` is `merged` or `closed`, with `repository` and `number`. A merged one also has the branch `into` and the merge `commit`. Left out if nobody asked GitHub, or if there is none |
| `worktrees[].facts.integration` | [The bigger pull request](#work-in-a-bigger-pull-request): `repository`, the closed `source`, the merged `aggregate`, and its `into` and `commit`. `revision` is `exact`, or `earlier` if the source went on after this commit. Left out like the one above |
| `worktrees[].size` | `null` if it was not measured |
| `worktrees[].problems` | What could not be read |
| `worktrees[].since_scan` | What [Fleet did to it after this look](operations.md#lists-from-before-an-operation). Left out if that is nothing. If it is there, do not use the `verdict` |
| `left_out` | How many did not fit. They do count in `removable` |
| `changes_since_scan` | Whether Fleet changed something after this look. Then `removable` and `removable_size` are from before that. Left out by a Fleet from before version 1.1 of this document |

The exit code is 1 if one of the three sources failed completely.

## Is the work merged?

Fleet looks whether the work is in the default branch of the remote. It asks only the Git on this computer, about what was fetched last. It uses no network and does not ask GitHub, except [if you say so](#what-github-knows-about-it). So after a merge you first have to `git fetch`.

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

Commits on a branch stay when a worktree is removed. That is different for a worktree without a branch, and for commits that only the log of the worktree still has, or its `ORIG_HEAD` or `REBASE_HEAD`, for example after an interactive rebase. Fleet counts those that no branch, tag, stash or log of the branch has. The stash belongs to the whole repository, so it stays.

### It changes nothing

Looking writes nothing in a project. Only `save` and `restore` do. Git gets the same settings as for [`fleet projects`](projects.md#how-it-asks-git), so the repository cannot make it start a program or use a network. Replaced commits (`git replace`) do not count.

Git can also merge two commits without changing a file, but it then writes in the repository. So Fleet does not use that. Files that it has to compare, and the index with which it compares a worktree before it goes, are for a moment in Fleet's own folder, in [`scratch-<number>`](storage.md).
