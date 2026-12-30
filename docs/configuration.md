# Configuration

Two files say what the owner wants. `fleet.toml` says which skills go to which computer, and which development tools belong on all of them. `fleet.lock`, always in the same folder, says exactly which files those skills consist of. [`examples/local`](../examples/local) is a small working example.

You do not have to write them: [`fleet share`](share.md) makes both from the skills and instructions that your AI tools have already, and adds new ones later.

```sh
fleet config check [--config PATH] [--json]
```

This checks both files, shows which ones it used and why, and lists the problems it finds. It writes nothing.

| Exit code | Meaning |
|---|---|
| 0 | No problems |
| 1 | Fleet itself failed |
| 2 | The command line, `FLEET_CONFIG` or `HOME` is wrong; no file was read |
| 3 | There are problems. The report lists them, also if a file is missing or cannot be read |

## Add or change a skill

You never have to type a digest. [`fleet sync`](sync.md) does what is described here by itself, before it places the skills. To update only the lock file, and place nothing, edit the files of a skill and run:

```sh
fleet config pin [--config PATH] [--json]
```

This reads the folder of every package in `fleet.lock` and corrects its list of files: new and removed files, digests, sizes and whether a file is executable. It says which packages it added or changed. If everything is right already, the file is not touched.

To add a skill, put its folder in `skills` next to `fleet.lock`, under the name after the slash, and name it in a profile. For `example/format-note` that is `skills/format-note`, with a `SKILL.md` in it. The same command then adds the pin, with version `1` and license `unknown`. Change those as you like: Fleet leaves them alone from then on. If there is no `fleet.lock` yet, Fleet makes it.

- **What stays.** Comments, order and all other text stay as they are. Only what is inside the block of a removed file goes with it, and one empty line above it; a comment above that block stays. A pin that no profile uses any more stays too.
- **What is refused.** A symbolic link, anything named `.git`, a file that is not a regular one, and a name that the [rules](#rules) do not allow. Files named `.DS_Store` are skipped. Every other file is pinned, so keep notes and secrets out of these folders.
- **Never a worse file.** The new text goes through the same check as above before it is written. If the lock file would have a problem, or a folder is missing or cannot be read, nothing is written and the exit code is 3. The lines in the report are those of the file as it is.
- **One pin for one folder.** If a folder has a pin under another name already, a skill in a profile does not get a second one. That is most likely a mistake in the name, and the report says which pin has the folder.
- **Problems in `fleet.toml` alone** do not stop it, as long as the file can be read. A skill in a profile that has neither a pin nor a folder is one of those: the others are pinned, it is reported, and the exit code is 3.
- **Written in one step.** After an interruption the old or the new file is there. If the program was killed, a file named `.tmp-…` can stay behind next to it, which you can remove. If `fleet.lock` is a symbolic link, the file it leads to is written. The new file has the same ordinary permissions (`rwx`), but not the group, access control lists, extended attributes or hard links of the old one. A file that is read-only is replaced too.
- **Changed in the meantime.** If somebody else changes `fleet.lock` during the run, that change stays and Fleet asks you to try again. Only a change in the instant between that last look and the replacement is lost.

The list of files has to be written as `[[package.files]]`, as below, if a file has to be added or removed.

With `--json` the answer is a `fleet.config-pin` document: `packages` has the `name` of each package and its `change`, `added` or `changed`, and `check` holds what `fleet config check` says now. If there are problems and nothing was written, the answer is a [`fleet.config-check`](#problems) document instead.

Exit codes 0, 2 and 3 mean the same as for the check. These two are new. With 1, 2 and 5, `--json` gives a `fleet.error` document.

| Exit code | Meaning |
|---|---|
| 1 | The file could not be written. Only with the code `not-durable` the new file is there, but a loss of power can undo it |
| 5 | `fleet.lock` was changed in the meantime (`busy`). Nothing was written; try again |

## Which file is used

1. `--config PATH`
2. `FLEET_CONFIG`, which must be an absolute path
3. `~/.config/fleet/fleet.toml`

Fleet never picks up a `fleet.toml` from the current folder by itself. Otherwise a cloned repository could decide what is installed: `fleet sync` places what is in the configuration and in the skill folders next to it without a question.

If `fleet.toml` is a symbolic link, Fleet uses the `fleet.lock` next to the link, not the one next to the file it points to.

## fleet.toml

```toml
schema = 1
owner = "alice"

[targets.desk]
platform = "macos-arm64"        # or linux-x86_64
transport = "local"             # this computer
profiles = ["work"]

[targets.desk.products.codex]
skills = "/Users/example/.codex/skills"   # absolute; where skill links are placed

[profiles.work]
skills = ["example/format-note"]
```

The skills of a target go to each of its products. A product can also have `profiles` of its own. Those skills go only there, on top of the ones of the target. A skill that you move to one product [stays with the others](sync.md), because `sync` removes nothing:

```toml
[targets.desk.products.claude]
skills = "/Users/example/.claude/skills"
profiles = ["writing"]          # may be left out
```

A target that is another computer has `transport = "ssh"` and says how to get there. [`fleet add`](pairing.md#add-a-computer) writes this and pairs with it. If you write it yourself, run that after it, or [pair by hand](pairing.md#pair-by-hand).

```toml
[targets.laptop]
platform = "linux-x86_64"
transport = "ssh"
ssh = "laptop"                              # as in: ssh laptop; "alice@laptop" works too
fleet = "/home/example/.local/bin/fleet"    # where Fleet is on that computer
ssh_config = "/Users/example/ssh/work"      # may be left out: use this file, not your own settings
profiles = ["work"]
```

### General instructions

Programs with an AI agent read a file with general instructions, each under a name of its own: `CLAUDE.md`, `AGENTS.md` or `GEMINI.md`. Keep the text in one place, next to `fleet.toml`, and [`fleet sync`](sync.md#general-instructions) places it for each program. A text can have parts, so that a program or a computer gets something of its own:

```toml
[targets.desk.products.codex.instructions]
file = "/Users/example/.codex/AGENTS.md"    # absolute; where the program reads it
parts = ["instructions/general.md", "instructions/codex.md", "instructions/desk.md"]
```

The parts are joined in this order, with one empty line between them and one line end at the end. One part alone is placed exactly as it is. They are in no lock file: what the files say when `sync` begins is what is placed.

### Projects

To let [`fleet projects`](projects.md) look in other folders than `Projects` in the home folder, a target of either kind can name them. It plays no part in installing skills:

```toml
[targets.desk]
projects = ["/Users/example/Projects", "/Volumes/Example/work"]     # absolute; on that computer
```

The port, address and key belong in your SSH configuration, not here. So does the user, unless you write it as `user@host`. The paths of the skills folders are those on that computer.

### Development tools

The tools that belong on every computer, for [`fleet tools`](tools.md). They are the same for every target and play no part in installing skills:

```toml
[tools.gh]                      # lowercase letters, digits and hyphens

[tools.python]
formula = "python@3.13"         # of Homebrew; may be left out if it is the same as the name
command = "python3"             # what you type; may be left out if it is the same as the name
```

### Builds in worktrees

Which ignored folders a build of yours writes is not in `fleet.toml`, but in [`~/.config/fleet/worktrees.toml`](worktrees.md#builds-in-other-places) on each computer. It decides what may be deleted there, so no other computer can send it.

## fleet.lock

This shows one package. A real file also needs the pin of `example/other`.

```toml
schema = 1

[[package]]
name = "example/format-note"    # publisher/name; linked as format-note
kind = "skill"
version = "1.0.0"
license = "MIT"
source = "skills/format-note"   # relative to this file
requires = ["example/other"]    # each needs a pin of its own

[[package.files]]
path = "SKILL.md"               # every skill has this file
sha256 = "<64 lowercase hexadecimal digits>"
size = 123
executable = false
```

Lists and tables may be left out when they are empty, and so may `ssh_config`, the `projects` of a target, the `profiles` and `instructions` of a product, and the `formula` and `command` of a tool. All other fields are required, and unknown fields are refused.

## Rules

- **Paths in the lock** consist of ASCII letters, digits, `.`, `_`, `-` and `/`, without `..` or empty parts. No part of a source or pinned file may be a symbolic link.
- **Names in the lock** are written exactly as on disk, including upper and lower case. A Mac would find `skill.md` for `SKILL.md`, but another computer would not.
- **`ssh`** is a host, or a user and a host with one `@` between them. Each consists of ASCII letters, digits, `.`, `_` and `-`, and does not start with `-`. **`fleet`** is an absolute path of the same characters and `/`. The shell on the other computer sees it, so it can hold nothing that a shell takes for more than a word. Both have at most 255 characters.
- **A `formula`** is one of Homebrew itself: no tap, no cask and no path. Like a `command`, it starts with a lowercase letter or digit, and has only those, `@`, `.`, `_`, `+` and `-`, at most 100.
- **A target that is this computer** cannot have `ssh`, `fleet` or `ssh_config`.
- **A repeated entry** in `profiles`, `skills` or `requires` is refused.
- **Skills folders** of two products on one target may not be the same, or differ only in upper and lower case.
- **The `file` of instructions** has a name of upper case letters and `.md`, and is not directly in `/`. Two products of one target may not have the same one, also not if only upper and lower case differ. `fleet sync` also refuses one file under two paths, for example through a symbolic link. Only the disk knows that, so this check does not say it.
- **The `parts` of instructions** are paths like those in the lock, relative to the folder of `fleet.toml`. Each is a UTF-8 text that is not empty. A byte order mark at the start is left out.
- **`<owner>/instructions`**, such as `alice/instructions`, is the name of the general instructions. No skill can have it, also if you have no general instructions. If you already have a skill with that name, give it another one in `fleet.toml` and `fleet.lock`.
- **Files in one package** may not differ only in upper and lower case.
- **Two packages on one target** may not have the same name from different publishers if both go to the same product, because they would get the same link. This includes packages that are only required by another.

## Limits

| What | At most |
|---|---|
| `fleet.toml` and `fleet.lock`, each | 512 KiB, and 20,000 of the characters `.`, `[` and `{` together |
| Targets, and tools | 100 each |
| Entries in one `requires`, `projects` or `parts`, and products of one target | 20 |
| Entries in any other list, and profiles and packages | 1,000 |
| All files of one package together | 64 MiB |
| The parts of one text with instructions together | 256 KiB |

A lock file with 133 skills of 10 files each is about 230 KiB. The limits keep a check small, and done within seconds, even for a file that was made to be slow.

## What the check does not do

It looks whether each pinned file exists, but does not open it. A file that no longer matches its digest is therefore not reported here. `fleet config pin` finds those and corrects the lock file.

It does not look at the targets, so it cannot tell whether a skills folder, or the folder of an instruction file, exists.

If a file is not valid TOML, only the first mistake in it is reported. If it has another schema version, only that is reported. Problems between the two files are reported only when both can be read. Fix those first and check again.

## Problems

With `--json` the answer is a `fleet.config-check` document. Each problem has a `file` (`config` or `lock`, whose paths are in the same document), a `line` (`null` if the problem is the whole file), a `code` and a `message`. At most 200 problems are listed; `problem_count` counts all of them.

| Code | Meaning |
|---|---|
| `missing-file` | A configuration file, source, pinned file or part of the instructions does not exist, or a skill has no `SKILL.md` |
| `unreadable` | The operating system refused to read a file or folder |
| `message-too-large` | The file is too large or has too many tables |
| `invalid-syntax`, `duplicate-key` | The file is not valid TOML, or a part of the instructions is not UTF-8 |
| `unsupported-version` | This program does not know the schema version |
| `unknown-field`, `missing-field`, `invalid-value` | A field is not as described above, or a list is too long |
| `unknown-profile` | A target uses a profile that does not exist |
| `unsafe-path` | A path could lead outside its folder |
| `name-conflict` | Two things would get the same name in the same place |
| `missing-pin`, `duplicate-pin` | A package does not have exactly one pin |
| `dependency-cycle` | Packages require each other in a circle |
| `package-too-large` | The files of a package exceed the limit |
