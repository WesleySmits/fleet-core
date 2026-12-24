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
