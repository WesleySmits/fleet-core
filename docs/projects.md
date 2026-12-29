# Your Git projects

```sh
fleet projects --refresh
fleet projects
fleet projects --target laptop --refresh
```

```text
3 projects in /home/example/Projects, seen 2 minutes ago

ID            Project               Branch            Checkouts  Tasks  Needs attention
4f0c1f9a7be2  shop                  main                     12      3  1 waiting for you, 3 uncom…
b81d02c6e3aa  notes                 (detached)                1         1 detached

ID            Project               Branch            Checkouts  Tasks  Nothing to do
0a9d5e77c1f4  website               main                      2
```

This shows every Git repository on a computer with all its checkouts: the main one and the ones that `git worktree add` made. For each checkout it says what is not committed or pushed, and where Git is halfway.

`--refresh` looks, which can take from a second to more than a minute, and stores the result. Without it you see the last result at once, with its age, also while somebody else is looking. The result is stored [on the computer that was asked](storage.md), so `--target` shows what that computer knows. With `--target`, a `--refresh` has no limit for all of it together, see [the rules for every command that looks](readers.md#another-computer).

Fleet changes nothing in a project. [What you want to see of it](#choose-what-you-see) is stored elsewhere.

## Where it looks

In the folder `Projects` in your home folder, or in [the folders that the configuration names](configuration.md#fleettoml):

```toml
[targets.desk]
projects = ["/home/example/Projects", "/srv/work"]
```

- **At most five folders deep.** The path of the folder itself can be a symbolic link. Links below it are not followed, and other disks below it are not part of it.
- **Not below** folders that programs fill, such as `node_modules`, `target`, `vendor` and `Library`, or hidden ones. A repository that lies directly in one of those is found.
- **Not inside a repository**, except for one that lies directly in it. Submodules are not projects of their own. If the folder that you name is a repository itself, Fleet does look for others in it.
- **Linked checkouts are found anywhere**, because Git knows where they are. So a checkout in another folder or on another disk is there too, as long as its repository is in one of the folders.

## What needs attention

| In the table | `attention` | Meaning |
|---|---|---|
| conflicted | `conflicted` | Files with a conflict that nobody solved |
| halfway | `operation-in-progress` | A merge, rebase, cherry-pick, revert, `git am` or bisect was not finished |
| uncommitted | `uncommitted` | Changed, staged or new files |
| unpushed | `unpushed` | Commits that the branch that it follows does not have |
| upstream gone | `upstream-gone` | The branch that it follows does not exist any more, so nobody knows what was pushed |
| no upstream | `no-upstream` | It follows no branch, or only one of this same repository (which can be itself), while the project has a remote |
| no remote | `no-remote` | The project has no remote, so its commits are only in this repository |
| detached | `detached` | It is on a commit and not on a branch |
| missing | `folder-missing` | Git knows this checkout, but its folder is not there |
| unread | `unreadable` | Fleet could not find out. It is not known to be fine |

The number is in how many checkouts of the project. What weighs most comes first. A project in the lower part has nothing of all this. If not all checkouts of a project fit in the list, it says how many are `not shown` and needs attention too: nobody knows how those are.

A project with a task that waits for you comes before all others, see [Tasks](#tasks-of-t3-code).

**What is not known is not 0.** Without a branch to follow there is no number of unpushed commits. Fleet asks no server, so "unpushed" is what your computer knew after the last `git fetch` or `git push`.

## Choose what you see

```sh
fleet projects park notes
fleet projects hide old-shop b81d02c6e3aa
fleet projects pin shop
fleet projects prefer shop /home/example/worktrees/shop/sale
fleet projects undo
```

| Command | What the list does then |
|---|---|
| `park` | The project goes to its own part, below the others. It no longer counts as needing attention, unless a task in it waits for you |
| `hide` | The project is left out. The last line says how many are, how many of those could not be read and how many have a task that waits for you. `fleet projects --all` shows them |
| `activate` | It is as before `park` or `hide` |
| `pin`, `unpin` | The project comes first in its part, with a `*` |
| `prefer` | The branch in the table is the one of this checkout. Without a checkout it is the main one again. If the checkout is not there any more, the list says so and shows the main one |
| `undo` | Puts back the last of these changes. Only the last one: a second `undo` says that there is nothing to undo |

Give a project by its name, its ID or the start of its ID (at least 4 characters), and a checkout by its ID or its full path. If two projects have the same name, Fleet asks for the ID. If one of the names is wrong, nothing changes. Fleet looks for the name in the stored list, so do a `--refresh` first if a project is new.

- **These are yours, on the computer where you type.** Also with `--target laptop`: nothing changes on the laptop, and somebody who types there does not see it. Two computers do not share them. Each computer that you look at has its own `undo`.
- **They belong to the folder of the repository.** A project that is away keeps them for when it comes back. One that is moved to another folder begins again. Those for a paired computer belong to its name in the configuration.
- **There is room for 1,000**, for all computers together and with what `undo` can put back. After that Fleet refuses a new one and drops nothing.
- **If the file with them is damaged**, or is from a newer Fleet, the list is shown without them and the exit code is 1. Fleet never replaces such a file: nobody could make it again. It is `projects/preferences.json` in [the state folder](storage.md).

`attention` in the JSON stays what Fleet found, whatever you choose here.

## Tasks of T3 Code

If you use the T3 Code app on that computer, each `--refresh` also counts its tasks for each checkout: how many there are, how many are at work, how many wait for an answer of a person, and when something last happened.

- **Only numbers and times.** Fleet asks for no title and no message, and shows none.
- **Which tasks.** Those that are not archived. One that another task started is not counted as a task. If such a one, or one that is archived, is at work or waits for a person, that does count. So there can be more at work than there are tasks.
- **Where.** A task belongs to the nearest checkout around its folder. The others are in `elsewhere`.
- **The app does not notice.** Fleet opens its database only to read, for at most five seconds. It makes and changes no files there.
- **If the app stores its tasks in another form than Fleet knows**, this source is `failed`, and the projects are still there. Fleet does not guess. If there is no `.t3` in your home folder, the source is `absent`, which only `--json` says. If it is there without a database, or if the home folder is not known, the source is `failed`: somebody can use the app, and Fleet cannot see how.

The app has to use its normal folder, `.t3` in your home folder.

## If it cannot see everything

- **A project does not disappear because Fleet could not look.** If a folder or disk cannot be read, everything that was known in it stays, with `not seen now`. It only goes if the place where it was could be read, and it is not there. If you take a folder out of the configuration, its projects go too.
- **A folder where a disk used to be** counts as a disk that is not there, until there is a project in it. A disk that goes away while Fleet looks counts as not read.
- **A linked checkout is only `missing` if its place is there.** If the folder around it is gone too, or its disk is not there, it stays as it was known, with `unread`.
- **A linked checkout that was moved without Git** is `missing` at the old place. If the new place is in a folder where Fleet looks, it is there a second time, as `unread`. If not, Fleet cannot know the new place. `git worktree repair`, in the new place, puts that right.
- **Git can leave out a checkout without saying so**, for example if a crash left an empty file in `.git/worktrees`. Fleet compares the list of Git with that folder. If there is more in it, or it cannot be read, the project says so, and the checkouts that were known stay with `unread`. The problem says which of two things helps. If the notes of Git still say where the checkout is, `git worktree repair`, in the checkout that is not in the list, can put that right; do not use `git worktree prune` before that, because it makes Git forget the checkout. If they do not say that any more, only `git worktree prune` helps. Look first with `git worktree prune -n`, because it also forgets checkouts on a disk that is not connected.
- **A slow checkout does not hold up the others.** Four are read at the same moment, and each gets 10 seconds. After two of the same project gave no answer, the rest of that project is not tried this time.
- **A list that is too long is cut, and says so.** About 1,500 checkouts fit. The main checkouts stay longest, then the ones that need attention, and then the newest.
- **A worktree that Fleet removed after the last look** stays in the list until the next one, but gives no reason to look at the project any more. The list says how many are [`gone since then`](operations.md#lists-from-before-an-operation). If the last look could not see a worktree, and Fleet ever did something to it, the list says that it is not certain.
- **A stored result that is damaged** gives an error. The next `--refresh` replaces it and says that what was known before is gone.

## How it asks Git

Fleet uses `/usr/bin/git`, version 2.36 or newer. On a Mac that is part of the developer tools. If they are not there, the source is `absent`, and no window opens.

A repository can hold settings that start programs. Fleet asks in a way that does not run them:

- Hooks, also those in the settings, the file system monitor and checks of signatures are off, and so are all filters.
- Nothing is fetched, also not in a repository that leaves out contents until they are needed.
- Git does not refresh its index file on the way.
- Another history that somebody put in the place of the real one (`git replace`) does not count.
- Settings that make Git look less closely at the time of a file (`core.trustctime`, `core.checkStat`) do not count.
- What a checkout says about where its files are does not count: Git looks in the checkout itself.
- If Git warns about anything, such as a folder that it cannot open, the state is not known.
- Submodules are not opened. One only counts as changed if it is on another commit.
- A repository of another user is a problem of that project, because Git refuses it. `safe.directory` in your own settings still counts.

**Files that you told Git not to look at** (`git update-index --skip-worktree` or `--assume-unchanged`) can have changes that Git does not tell, so Fleet does not show them here either.

**Files that Git ignores**, such as an `.env`, are not reported. So "Nothing to do" does not mean that a folder holds nothing that is only there.

This has a price. Without its filter, a file that is stored in another form (such as with Git LFS) counts as changed if something touched it after the last `git status` of your own. A new folder counts as one new file. And if a repository uses a split index, Git itself sets the time of one of its files.

The disk of a project or of one checkout can hang, such as a network disk without a server. Git is then stopped after its time. But Fleet itself also looks at folders, to find repositories and to see where a checkout is, and that has no limit. So one such disk can hold up the whole look, and then you have to stop it yourself.

## JSON

`--json` prints a `fleet.projects` document with `now_ms`, two sources, `projects` and `tasks`, and your preferences. Both sources are `null` if nobody looked yet, and `tasks` also if there is no Git. [An example](../tests/client/projects.json).

| Field | Meaning |
|---|---|
| `preferences` | For each project that you said something about, by its ID: `state` (`active`, `parked` or `hidden`), `is_pinned`, and `checkout`, the ID of the preferred one or `null` for the main one. It can have projects that are not in the list now |
| `preferences_error` | Why `preferences` is `null`, and otherwise `null` |
| `needs_attention` | For each project in the list, by its ID, whether a person should look at it. See below |

`needs_attention` has one of these for a project:

- `true`: a task in it waits for you, or there is [a reason](#what-needs-attention). That is also so if the project was not seen, has `problems` or has checkouts that are left out. For a parked project only a task counts.
- `false`: none of that, as far as the last look goes, or you hid it.
- `null`: nobody knows. Nothing that counts was found, but not all tasks could be read, or one waits in another folder and not all checkouts of this project are known. Or [Fleet changed a checkout after the look](operations.md#lists-from-before-an-operation), or can have. Do not show it as fine. The list for people has no such word: there the project is under "Nothing to do" or "Parked", and if tasks could not be read it says why.

If there is a `preferences_error`, it counts as if you parked and hid nothing. The whole field is left out if there is no list, if the answer would become too large with it, and by a Fleet from before version 1.3 of this document.

Nothing is left out for a preference: hidden projects are in `projects` too, so a program that follows them has to do that itself.

| Field of `projects.data` | Meaning |
|---|---|
| `roots` | The folders: `path` as asked, `real_path` where it leads to, and `is_other_disk`. The last two are `null` if it could never be read |
| `projects` | By name |
| `projects_left_out` | How many did not fit |
| `changes_since_scan` | Whether [Fleet did something to one of the checkouts](operations.md#lists-from-before-an-operation) after this look. Left out by a Fleet from before version 1.4 of this document |

| Field of a project | Meaning |
|---|---|
| `id` | Stays the same for as long as the repository is in the same folder |
| `name` | The name of its folder. Two projects can have the same |
| `git_dir` | What all its checkouts share. Two folders with the same one are the same project |
| `remote` | Host and path of `origin`, or else of the first remote, without user, password or port. `null` if there is none, or if its address is a folder or something that Fleet does not know |
| `checkouts`, `checkouts_left_out` | The main one first, and how many did not fit. A bare repository can have none |
| `is_seen`, `last_seen_ms` | `false` if the last look did not find it or could not read it. Then the rest is from before |
| `problems` | About the project as a whole |

| Field of a checkout | Meaning |
|---|---|
| `id`, `path` | The ID belongs to the path |
| `is_main`, `is_missing`, `is_locked`, `is_detached` | Locked means that `git worktree lock` protects it |
| `is_seen` | `false` if its disk is not there, its folder could not be read, or Git left it out. Then `state` is from before |
| `is_other_disk` | Whether it is on another disk than the home folder. `null` if that is not known |
| `branch`, `head`, `last_commit_ms` | `null` if there is none or it is not known |
| `state` | `null` if it could not be read, was never read, or the folder is missing |
| `state.upstream` | `null` if the branch follows none, or only one of this same repository. `ahead` and `behind` are `null` if they are not known |
| `state.changed`, `staged`, `untracked`, `conflicted` | Numbers of files. One that is staged and then changed again counts in both |
| `state.conflicted_files` | The names of some of those with a conflict, below the checkout: at most 20, and fewer if they are very long, cannot be shown or do not fit in the document. So there are `conflicted` minus this many more. Nothing is escaped, so a name can hold a line ending or another control character. The field is left out if there is no conflict, and also if a Fleet from before version 1.2 of this document looked: then `conflicted` is not 0 and the names are not known |
| `state.operation` | `merge`, `rebase`, `apply-mailbox`, `cherry-pick`, `revert`, `bisect` or `null` |
| `attention` | [The reasons](#what-needs-attention), and empty if there is nothing |
| `since_scan` | What [Fleet did to it](operations.md#lists-from-before-an-operation) after it was seen. Left out if that is nothing. If its `state` is `gone`, `attention` is how it was, and does not count in `needs_attention`. If it is `changed` or `unknown`, `needs_attention` is never `false` for an active project, but `null`, and so it is for all of them if `changes_since_scan` has an `error`. With `is_seen: false` it is always `unknown`, because nobody can tell when it was last seen |
| `problems` | Why something is not known |

If a file with a conflict has a name that is not UTF-8, or one that Git itself never gives a file, it counts in `conflicted`, and `problems` of the checkout says how many there are. The names are only in the JSON.

| Field of `tasks.data` | Meaning |
|---|---|
| `checkouts` | For each `checkout` in this document that has any, by its `id`: `tasks`, `running`, `waiting` and `last_active_ms` |
| `elsewhere` | `tasks`, `running` and `waiting` of what belongs to no checkout in this document. With more than 5,000 folders with tasks the source is `partial`: those where one is at work were read first, and a checkout without numbers can have older tasks |

The exit code is 1 if one of the two is `failed` or there is a `preferences_error`, and 0 if only a part is missing.

A command that changes preferences prints a `fleet.projects-changed` document. [An example](../tests/client/projects-changed.json).

| Field | Meaning |
|---|---|
| `target` | The paired computer that it is about, or `null` for this one |
| `changes` | For each project that was named: `project`, `name`, and its preferences `before` and `after`. They are the same if it was so already. `name` is `null` if it is not known, which is always so after the undo for a paired computer |
| `can_undo` | Whether `fleet projects undo` now puts back these changes |

An `undo` without anything to undo gives `nothing-to-roll-back`, a wrong or double name `invalid-value`, and one more than fits `message-too-large`.
