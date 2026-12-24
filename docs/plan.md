# Plans

A plan says exactly what would change to install one skill for one product on one computer. Making a plan changes nothing outside [Fleet's own state folder](storage.md). [`fleet apply`](apply.md) carries it out.

```sh
fleet plan --target desk --select skill:example/format-note [--product codex] [--config PATH] [--json]
fleet explain desk skill:example/format-note [--product codex] [--config PATH] [--json]
```

`plan` proposes the skill together with everything it requires. Leave out `--product` if the target has only one. `explain` says who asks for a skill, which version is pinned, what is there now and which run put it there. A skill can be wanted for one product and not for another; it says that too. It also says when `plan` would refuse because of an unfinished run or a changed release. It writes nothing at all.

| Exit code | `fleet plan` |
|---|---|
| 0 | A plan was stored, or there is nothing to change |
| 1 | Fleet or the operating system failed, for example because the disk is full |
| 2 | The command line is wrong |
| 3 | [The configuration](configuration.md) has problems, or it does not ask for this skill here. Also if the plan would be larger than 1 MiB (`message-too-large`) or `identity.json` is damaged |
| 4 | The configuration is for another computer or owner than this one, or the target is not [paired](pairing.md) with this computer |
| 5 | Something is in the way, or the journal of a run is damaged (`damaged-journal`) |
| 6 | A run is unfinished (`unsettled-run`) |

Only a stored plan has a run ID. If one part cannot be done, Fleet gives every reason and stores nothing.

The text shows what a person has to know before approving. Its last line names what only `--json` shows. Versions, licenses, profiles and paths come from files, so they are always in quotes, with special characters escaped. What Fleet says itself is never in quotes.

If the right files are there but were installed under another name, version or license, there is nothing to change. `plan` then says as what they were installed.

For [another computer](remote.md), that one makes the plan and this one checks it. The text then begins with the name of the computer and how it is reached. The exit codes are the same, with those of [the connection](pairing.md#when-it-does-not-work) as well.

## What Fleet may change

Fleet installs a skill as a symbolic link in the skills folder of a product. The link leads to a read-only folder in `releases/`. Fleet replaces a link only if all of this is true:

- Its text is exactly the path of a release in this state folder.
- Fleet's record of this path names the same release, a skill with this link name, this owner and this installation.
- Every file of that release is as it was pinned.

Another case is a link that Fleet did not make and that you asked to [take over](sync.md#take-over-links-that-something-else-made). Its text is in the plan (`foreign`), so that an undo can put back the same. In the same way, a folder or file that [is exactly the same](sync.md#take-over-what-is-exactly-the-same) can be replaced. Its inode is in the plan (`kept`), with the run that took it over, or `null` for the run of this plan.

Everything else is left alone and refused: files, folders, other links, and links that Fleet cannot prove it made. An empty place is free, unless there is a record of it that is damaged or belongs to somebody else. If a release of the pinned version is already there but was changed, the plan is refused too. That includes its permissions.

The skills folder has to exist, belong to you and be writable. It may not be a symbolic link, but folders above it may be. It may not lie in or above Fleet's state folder, whatever path is used for it. Fleet never makes it.

## What is stored

| Name | Contents |
|---|---|
| `plans/<run>.json` | One plan |
| `sent/<run>.json` | A plan for [another computer](remote.md), and how to reach it. That computer has the same plan in `plans/` |
| `identity.json` | The target and owner that this state folder is for, and a random ID for this installation |
| `owners/<digest>.json` | Who manages one link. The name is the SHA-256 of the full path of the link. Only a run writes it |

**The first stored plan decides which computer this is.** After that, Fleet refuses a plan for another target or owner. If the first one had a wrong name and nothing was installed yet, delete `identity.json` and `plans/` while Fleet does not run.

If `identity.json` is damaged, `plan` and `explain` fail with exit code 3 and change nothing. Put the file back from a backup. A new one would have another random ID, and Fleet would then refuse every link that it made before.

A plan has two parts:

- **The body** is what somebody approves: action (`install`, [`remove`](sync.md#remove-a-skill), or [`rollback`](recovery.md#undo-a-run) with the run that it undoes), owner, target, product, skill, the digests of both configuration files, the skills folder with its device and inode, each link and package before and after, the text of a link or the inode of a folder or file that Fleet did not make on either side, for a removal the paths of what stays kept, and the links that are right already and have to stay so. The same situation gives the same body and digest. A comment or another order in `fleet.toml` or `fleet.lock` changes the digest of that file, and so the plan.
- **Around it** are the run ID, the times, the folder with the package sources (`null` if they are on another computer) and the digest of the body.

A plan is valid for 15 minutes. Fleet refuses a stored plan whose body does not match its digest, that says it is valid for longer, that was made later than it is now, or that is for another owner, target or installation. An expired plan can still be read, but not carried out.

## What a plan does not prove

- **It is about one moment.** Anything can change after it. `apply` therefore looks again.
- **Source files are not read.** `plan` checks that they exist, not that they match their pins. That happens when they are copied.
- **The digest does not cover the times and the source folder.** It finds damage and mistakes. A program that runs under your account can write a new plan with a correct digest.
