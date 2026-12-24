# Development tools

```sh
fleet tools
fleet tools --target laptop
```

```text
gh               outdated   "2.90.0", newest "2.91.0"
  gh is "/opt/homebrew/bin/gh"
jq               missing    not from Homebrew, which has "1.8.1"
  no jq was found in the folders that Fleet looks in
python           elsewhere  "3.13.2"
  python3 comes from the system: "/usr/bin/python3"
Homebrew got its list of versions 3 h ago
```

[The configuration](configuration.md#development-tools) has one list of tools that belong on every computer. This shows for each of them what Homebrew has, and which program you get when you type its command. With `--target` it asks [a paired computer](pairing.md) about the list of this one. It reads everything at this moment, changes nothing and stores nothing. It keeps to [the rules for every command that looks](readers.md).

## The states

| `state` | Meaning |
|---|---|
| `right` | Homebrew has the newest version that it knows |
| `outdated` | Homebrew has an older version |
| `missing` | Homebrew does not have it, and there is no such command |
| `elsewhere` | There is such a command, and it does not come from this formula |
| `unknown` | Homebrew could not tell, or a folder could not be read. The problems say why |

**With `elsewhere` two things can be true at once**: Homebrew has the formula, and you get another program. Then `installed` has the version of Homebrew, and `found` has the program that you get. Fleet never takes such a tool over.

A tool can also be `right` or `outdated` while `found` is `null`. Homebrew has it then, and no folder leads to its command.

## Which program you get

Fleet looks for the command in these folders, in this order. The first one that has a program with that name counts:

1. `~/.local/bin`, `~/.cargo/bin` and `~/.bun/bin`
2. `/opt/homebrew/bin` and `/usr/local/bin`
3. `/usr/bin` and `/bin`

**Your own `PATH` can give something else.** Over SSH it is almost empty, so Fleet does not use it. If you have other folders in it, or another order, look with `type -a gh`.

`found` has the `path`, the `real_path` after all links, and the `manager`. The real path is all that tells who manages it, so no tool is ever started, also not to ask for its version:

| `manager` | How Fleet knows it |
|---|---|
| `{"homebrew": {"formula": "node"}}` | It is in the `Cellar` of Homebrew |
| `corepack` | It belongs to corepack, also if that came with a formula |
| `rustup`, `pipx`, `mise`, `volta`, `nvm` | It is in the folder where that program keeps its tools |
| `system` | It is in a folder of the operating system |
| `{"app": {"name": "Example"}}` | It is inside an app in an `Applications` folder |
| `unknown` | None of these |

## What Homebrew knows

Fleet starts `/opt/homebrew/bin/brew`, or else `/usr/local/bin/brew`, with `info --json=v2 --formula` and the names. All questions together get 20 seconds.

- **The newest version is the newest that Homebrew knows.** It only gets a new list with `brew update`, and Fleet never does that. `updated_at_ms` says when it got the last one. After a week the text says that this is old.
- If there is no such list yet, Homebrew would get it when it is asked anything. So Fleet does not ask, and the source is `failed`. Give the command `brew update` once. This needs Homebrew 7 or newer, with its cache in the usual place.
- **A formula that Homebrew does not know costs only itself.** That tool is `unknown`, and the others are still there. The same goes for a formula of a tap, and for an alias: `nvim` has to be written as `neovim`, because an alias can go to another formula later.
- Without Homebrew, such as on Linux, the source `homebrew` is `absent`. That is no failure, and `found` is still there.

## Update them

```sh
fleet tools update                 # all that are missing or outdated
fleet tools update jq gh           # only these
fleet tools update --dry-run       # shows the plan and changes nothing
fleet tools update --target laptop
```

```text
This is what Fleet would do:
  Update jq with Homebrew
    All that changes:
      oniguruma 6.9.9 -> 6.9.10
      jq 1.8.0 -> 1.8.1
    These use some of it, and stay as they are: php.
    If one does not work any more after this, 'brew upgrade NAME' can help.

THIS CANNOT BE UNDONE:
  Update jq with Homebrew
    oniguruma 6.9.9 -> 6.9.10
    jq 1.8.0 -> 1.8.1
```

**Fleet cannot put an old version back.** So it shows every formula that changes, and you have to type `yes`. Without a terminal it is refused with `approval-required`. A paired computer has to be paired with [`--allow-changes`](pairing.md#what-the-target-allows).

It is [an operation](operations.md): planned, looked at again, written down, done and read back. Each tool is one step.

- **A name has to be in the configuration.** Another one is refused with `invalid-value`, before anything is planned.
- **The plan is what Homebrew itself says that it would do**, with `--dry-run`. Its text has to have the form that Fleet knows, line by line. If there is anything else in it, that tool is refused. That is also so for a formula that Homebrew would have to build.
- **Only the tool and what it needs change.** Homebrew can also update other formulae that use the tool, but Fleet switches that off. The plan names what is installed, uses something that gets another version, and stays as it is.
- **Directly before each step Fleet asks Homebrew again.** If a formula or a version is different from the plan, the step is `blocked`, with `outdated-plan`. Only what an earlier step did already may be missing.
- **`done` means that the folders of Homebrew have the new version of the tool.** What Homebrew said is not enough. If more changed than was planned, or less, the report says which.
- **Fleet never gives `brew update`, and never cleans up.** So it can only update to what Homebrew knows. If that is more than a week old, the plan says so. Old versions stay on the disk until you give `brew cleanup`.

### What is refused

If one tool is refused, the others go on. The answer says why, and the exit code is not 0.

| Why | Code |
|---|---|
| A database would change, whether it runs or not: Cassandra, CouchDB, Elasticsearch, InfluxDB, MariaDB, Memcached, MongoDB, MySQL, Neo4j, OpenSearch, Percona Server, PostgreSQL, Redis or Valkey | `not-permitted` |
| A formula would change that is in use as a service: `brew services list` has it with any other status than `none`, or its program runs now | `not-permitted` |
| Something would change that such a database or service uses, because that can break it. If a formula does not say what it uses, Fleet takes it that it uses everything | `not-permitted` |
| It is [`elsewhere`](#the-states), and you named it. Without names it is only left out | `not-permitted` |
| It is pinned. `brew unpin NAME` ends that | `not-permitted` |
| It is `unknown` | `unreadable` |
| Homebrew said something that Fleet does not understand | `internal` |

A service that Homebrew does not tell about, such as one of a tap that it does not trust, counts as in use.

### If it stops halfway

Homebrew gets 30 minutes for each tool. After that, or if Fleet is stopped, it can go on by itself. The step is then `unknown`. `fleet reconcile RUN` looks at the folders again, and says `failed` if the new version is still not there after an hour. If only a part of what the tool needs was changed, the report names that part. It stays, and the next plan goes on from there.

### Update in JSON

The answer is a `fleet.proposal` or a `fleet.operation-report`, with the same exit codes as [stopping a container](services.md#json). A step in the plan is `update-tool`:

| Field | Meaning |
|---|---|
| `formula` | The formula of the tool |
| `changes` | All that changes, each with `formula`, `from`, which is `null` if it is new, and `to` |
| `stay` | The names of what is installed, uses something that gets another version, and stays |
| `listed_at_ms` | When Homebrew got its list of versions |

- A tool that needs nothing is not in the answer at all.
- `said` in the report has what is not as it was planned, or what was changed if the step failed.
- What was refused is only in the proposal, so look at that first, with `--dry-run`. If the rest was done, only the exit code of the report says that something was left out.

### What you cannot rely on

- **That everything still works afterwards.** Something in the list of what stays can need the old version.
- **That Fleet knows every service.** One that you start in another way than with `brew services` counts only while its program runs, and only if it was started from the folders of Homebrew. If you changed what a formula is linked to by hand, Fleet does not know that.
- **That nothing changes between the last look and the step.** If somebody gives `brew update` in that moment, Homebrew can install a newer version. The step is not `done` then, and the report says what is there.
- **That your own settings of Homebrew do not count.** A file `brew.env` can switch something on that Fleet switches off. It counts for the plan just as it does for the step, and what Fleet does not understand is refused.

## JSON

`--json` prints a `fleet.tools` document with `now_ms` and two sources. `homebrew` has its folder, `prefix`, and `updated_at_ms`. `tools` has the tools by name:

| Field | Meaning |
|---|---|
| `name`, `formula`, `command` | As in the configuration |
| `state` | See [above](#the-states) |
| `installed` | `null`, or the `version` that Homebrew installed, `is_outdated`, and `is_pinned`: somebody told Homebrew to leave it at that version. If `newest` is `null` too, Fleet does not know whether it is installed |
| `newest` | The newest version that Homebrew knows, or `null` |
| `found` | See [above](#which-program-you-get). `null` if there is none, or if a folder could not be read |

The exit code is 1 if a source is `failed`. It is 3 if there is no configuration, or if it names no tools (`missing-field`). A tool that is missing or outdated does not change the exit code.
