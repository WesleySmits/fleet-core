# Configuration

Two files say what the owner wants. `fleet.toml` says which skills go to which computer. `fleet.lock`, always in the same folder, says exactly which files those skills consist of. [`examples/local`](../examples/local) is a small working example.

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

## Which file is used

1. `--config PATH`
2. `FLEET_CONFIG`, which must be an absolute path
3. `~/.config/fleet/fleet.toml`

Fleet never picks up a `fleet.toml` from the current folder by itself. Otherwise a cloned repository could decide what is installed.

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

A target that is another computer has `transport = "ssh"` and says how to get there. Then [pair with it](pairing.md) once.

```toml
[targets.laptop]
platform = "linux-x86_64"
transport = "ssh"
ssh = "laptop"                              # a host or alias, as in: ssh laptop
fleet = "/home/example/.local/bin/fleet"    # where Fleet is on that computer
ssh_config = "/Users/example/ssh/work"      # may be left out: use this file, not your own settings
profiles = ["work"]
```

User, port, address and key belong in your SSH configuration, not here. The paths of the skills folders are those on that computer.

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

Lists and tables may be left out when they are empty, and so may `ssh_config`. All other fields are required, and unknown fields are refused.

## Rules

- **Paths in the lock** consist of ASCII letters, digits, `.`, `_`, `-` and `/`, without `..` or empty parts. No part of a source or pinned file may be a symbolic link.
- **Names in the lock** are written exactly as on disk, including upper and lower case. A Mac would find `skill.md` for `SKILL.md`, but another computer would not.
- **`ssh`** consists of ASCII letters, digits, `.`, `_` and `-`, and does not start with `-`. **`fleet`** is an absolute path of the same characters and `/`. The shell on the other computer sees it, so it can hold nothing that a shell takes for more than a word. Both have at most 255 characters.
- **A target that is this computer** cannot have `ssh`, `fleet` or `ssh_config`.
- **A repeated entry** in `profiles`, `skills` or `requires` is refused.
- **Skills folders** of two products on one target may not be the same, or differ only in upper and lower case.
- **Files in one package** may not differ only in upper and lower case.
- **Two packages on one target** may not have the same name from different publishers, because they would get the same link. This includes packages that are only required by another.

## Limits

| What | At most |
|---|---|
| `fleet.toml` and `fleet.lock`, each | 512 KiB, and 20,000 of the characters `.`, `[` and `{` together |
| Targets | 100 |
| Entries in one `requires` | 20 |
| Entries in any other list, and profiles, products and packages | 1,000 |
| All files of one package together | 64 MiB |

A lock file with 133 skills of 10 files each is about 230 KiB. The limits keep a check fast and small even for a file that was made to be slow.

## What the check does not do

It looks whether each pinned file exists, but does not open it. A file that no longer matches its digest is therefore not reported here.

It does not look at the targets, so it cannot tell whether a skills folder exists.

If a file is not valid TOML, only the first mistake in it is reported. If it has another schema version, only that is reported. Problems between the two files are reported only when both can be read. Fix those first and check again.

## Problems

With `--json` the answer is a `fleet.config-check` document. Each problem has a `file` (`config` or `lock`, whose paths are in the same document), a `line` (`null` if the problem is the whole file), a `code` and a `message`. At most 200 problems are listed; `problem_count` counts all of them.

| Code | Meaning |
|---|---|
| `missing-file` | A configuration file, source or pinned file does not exist, or a skill has no `SKILL.md` |
| `unreadable` | The operating system refused to read a file or folder |
| `message-too-large` | The file is too large or has too many tables |
| `invalid-syntax`, `duplicate-key` | The file is not valid TOML |
| `unsupported-version` | This program does not know the schema version |
| `unknown-field`, `missing-field`, `invalid-value` | A field is not as described above, or a list is too long |
| `unknown-profile` | A target uses a profile that does not exist |
| `unsafe-path` | A path could lead outside its folder |
| `name-conflict` | Two things would get the same name in the same place |
| `missing-pin`, `duplicate-pin` | A package does not have exactly one pin |
| `dependency-cycle` | Packages require each other in a circle |
| `package-too-large` | The files of a package exceed the limit |
