# What is placed on a computer

`fleet inventory --target ID` shows every skill and instruction file of one computer: what the configuration asks for, what is really there, and whether the two are the same. It changes nothing, also not `fleet.lock`, and it needs no state folder.

```text
Target: desk
codex: "/home/example/.codex/skills"
  example/format-note: right already
  example/other: will change
  "own": not from this configuration
codex: "/home/example/.codex/AGENTS.md"
  alice/instructions: edited there
    modified-release: ...
```

[The rules for commands that look](readers.md) hold here too. For [a paired computer](pairing.md) the worker there looks, and only at the folders and files in the pairing. The configuration cannot make it look anywhere else: a place that is not in the pairing is `blocked` with `not-permitted`. That computer needs a Fleet that knows this question, or the answer is `unsupported-version`.

## In JSON

`fleet inventory --target ID --json` gives `fleet.inventory`:

| Field | Meaning |
|---|---|
| `target`, `now_ms` | Which computer, and its clock |
| `unsettled` | `null`, or why nothing can be placed there because of an earlier run |
| `unpinned` | What the configuration has and `fleet.lock` does not yet: `name`, and `change` is `added` or `changed`. The next `fleet sync` pins it, and the rest of this answer is about how it is after that |
| `folders` | Each place with its `product`, `path`, `is_instructions` and `error`. If `error` is not `null`, Fleet could not use that place, and says nothing about what is in it |
| `items` | One for each skill or instruction file of each product |

An item has:

| Field | Meaning |
|---|---|
| `product`, `kind`, `name`, `path` | `kind` is `skill` or `instructions`. `name` is the name in the folder |
| `state` | See below |
| `skill` | `OWNER/NAME`, or `null` for what is not of this configuration |
| `profiles`, `required_by` | Why it goes there: the profiles that have it, and the skills that need it |
| `desired` | `version` and `tree` of what the configuration asks for, or `null` |
| `installed` | `skill`, `version`, `tree` and `run` of what Fleet placed there, or `null`. With `edited` the files are not those any more |
| `reason` | `null`, or why Fleet leaves it alone |

Compare the `tree`, not the `version`: a skill keeps its version when you edit it.

| `state` | Meaning |
|---|---|
| `current` | Exactly what the configuration asks for |
| `different` | Fleet placed something else there, such as an earlier text. `fleet sync` replaces it |
| `missing` | It is not there. `fleet sync` places it |
| `edited` | Somebody edited what Fleet placed there. `fleet sync` leaves it alone |
| `foreign` | Something that Fleet did not make has its name. `fleet sync` leaves it alone, unless you [take it over](sync.md#take-over-links-that-something-else-made) |
| `blocked` | Fleet cannot use the folder. `reason` says why |
| `unused` | Fleet placed it, but the configuration does not ask for it any more. [`fleet remove`](sync.md#remove-a-skill) takes it away |
| `external` | A skill that the configuration does not ask for, and that Fleet did not place. It stays |

Names that begin with a dot, and what has no `SKILL.md`, are left out if the configuration does not ask for them.

## What changes in the files

`fleet inventory diff PRODUCT OWNER/NAME --target ID` shows what the next `fleet sync` changes in the files of one skill. For the general instructions, the name is `OWNER/instructions`. This is the only one of the two that shows what is in a file.

With `--json` it gives `fleet.inventory-diff` with `target`, `product`, `skill`, `state`, `files` with only the files that differ, and `omitted`, how many more there are that do not fit in the document. Each file has a `path`, and `before` and `after`. One of those is `null` if there is no such file. Otherwise it has `sha256`, `size`, `executable` and `contents`:

| `contents` | Meaning |
|---|---|
| `{"text": "..."}` | All of the file, with every character as it is |
| `"binary"` | It is not a text |
| `"too-large"` | The file has more than 48 KiB, or all of them together more than 144 KiB |
| `"elsewhere"` | This computer does not have that text. Fleet does not get it from the other one |

`before` is what Fleet placed there. If somebody edited it since then, the edit is not in it: `state` is `edited`.
