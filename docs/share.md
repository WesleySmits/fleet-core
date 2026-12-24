# Share the skills that you have already

```sh
fleet share [--yes CODE] [--config PATH] [--json]
```

Begin here. Fleet looks which AI tools are on this computer and which skills they have, shows you that, and asks one question. After your `yes` every tool has all of those skills, and you have [a configuration](configuration.md) without writing one. Run the same command again whenever you have a new skill.

```text
AI tools on this computer:
  claude  "~/.claude/skills"
  codex   "~/.agents/skills"

New skills to share. Each goes to every tool above:
  alice/notes: from claude and codex
  alice/review: from claude; new for codex

Left alone:
  deploy: the tools have different files under this name. Make them the same, or give one of them another name, and run 'fleet share' again
    "~/.claude/skills/deploy"
    "~/.agents/skills/deploy"

What happens:
  Fleet makes "~/.config/fleet/fleet.toml"
  and copies the skills to the folder "skills" next to it: 5 files, 12.3 KiB.
  Every tool gets a link to the same skill. What was in that place is kept, and
  'fleet rollback' puts it back. The ID for that comes at the end.
```

An agent has no terminal to answer in. It shows you the list, and passes your yes on with [`--yes CODE`](operations.md#pass-on-a-yes). The code is only for exactly these files, on this computer.

## Where it looks

| Tool | Is here if there is | Skills |
|---|---|---|
| `claude` | `~/.claude` | `~/.claude/skills` |
| `codex` | `~/.codex` | `~/.agents/skills` |
| `antigravity` | `~/.gemini` | `~/.gemini/config/skills` |

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` move the folder of their tool, if they are set. The skills of Codex stay in `~/.agents/skills`, because Codex looks there in both cases. Fleet writes the folders that it found in the configuration. A tool that is in the configuration already is used as it is there, under the name that it has there.

A skill is a folder with a `SKILL.md` in it, or a link to such a folder. A name that begins with a dot belongs to the tool itself and is skipped. So is what Fleet placed.

## What it shares

- **The same files under the same name** in several tools are one skill. So is a link from one tool to the skill of another.
- **Different files under the same name** are left alone, all of them. Fleet never chooses and never merges.
- **What Fleet cannot take** is left alone too, with the reason: a name with other characters than lowercase letters, digits and single hyphens, a link or a `.git` inside, a file that cannot be read, or a skill that is [too large](configuration.md#limits).
- **A folder that is a source of your configuration** is left alone, as [`sync --same`](sync.md#take-over-what-is-exactly-the-same) does. So is a tool that reads its skills from the folder where Fleet keeps the copies.
- **Every other skill goes to every tool.** You cannot choose them one by one. To take one out later, [remove it](sync.md#remove-a-skill).

It starts nothing that is in a skill.

## What it changes

1. It copies the skills to `skills` in the folder of the configuration, `~/.config/fleet` if you did not choose another one. Only you can read what it makes there.
2. It pins them in `fleet.lock` and writes `fleet.toml`. A new one has your user name as the owner, the name of this computer as the target and one profile, `shared`.
3. It does what [`fleet sync --same`](sync.md#take-over-what-is-exactly-the-same) does. So your own folder, if it is exactly the same, makes place for a link and is kept. Computers that are [paired](pairing.md) and have the same profile get the new skills as well.

If you have a configuration, Fleet only adds to it: the skills to the profile that this computer has, and a tool that is not in it. Every other byte stays, also your comments. If it cannot do that safely because of how the file is written, it changes nothing, shows the lines to add and ends with exit code 3. A folder in `skills` with other files is never overwritten.

**Stopped halfway?** Run it again. The old configuration is there or the new one, never half of one. Folders named `.share` and files named `.share.toml` or `.tmp-…` next to it can be left behind. The next `fleet share` that writes something removes the first two.

**Changed in the meantime?** If a skill or the configuration is not the same any more as in the list, Fleet stops before it changes anything (`not-approved`). Look again.

## Undo it

The end of the answer has the command, `fleet rollback ID`. It puts back exactly what was there, on every computer. The configuration stays, so the next `fleet sync` places the skills again. If you do not want that, move `~/.config/fleet` away.

## After that

- To change a skill, edit it in `~/.config/fleet/skills` and run [`fleet sync`](sync.md). Do not edit what the tools have: that is a link to a read-only copy.
- For another computer, run [`fleet add NAME`](pairing.md).
- **Before that folder goes to Git or to anybody else,** look for passwords in it. Fleet copies every file of a skill and does not look what it says.

## When it stops

- **No AI tool that it knows.** It says where it looked and changes nothing.
- **Another computer decides here.** If this computer is paired as a target and has no configuration of its own, run `fleet share` on the other one (`wrong-target`). Fleet does not fetch the skills that are only on this computer. Copy them by hand.
- **The configuration has a problem.** The answer is that of [`fleet config check`](configuration.md#problems).

## For programs

`--json` gives a `fleet.share` document:

- `config` is the path of the configuration.
- `tools` has the `name` and the folder `skills` of each. `is_new` says that the configuration did not have it, and `is_missing` that its folder was not there.
- `skills` are the new ones: `name`, the paths where it was found (`from`), the tools that had it (`had_by`) and that it was new for (`new_for`), its `files`, and `is_copied` if the folder of the configuration had it already.
- `left_alone` has the name of each (`what`), its `paths` and the `reason`, which is an [error](contracts.md). A name can hold any character.
- `add_by_hand` has the lines to add if Fleet could not do that, and is `null` otherwise.
- `sync` is the [answer of `sync`](sync.md#for-programs), or `null` if nothing was placed.

The exit codes are those of `sync`. Without a terminal and without the right code it is 4 (`not-approved`), and nothing was changed.
