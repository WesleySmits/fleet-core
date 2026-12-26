# Share what your AI tools have already

```sh
fleet share [--without NAME]... [--review --json|--yes CODE] [--config PATH] [--json]
```

Begin here. Fleet looks which AI tools are on this computer and which skills and general instructions they have, shows you that, and asks one question. After your `yes` every tool has all of those skills, and you have [a configuration](configuration.md) without writing one. Run the same command again whenever you have a new skill.

```text
AI tools on this computer:
  claude  "~/.claude/skills"
  codex   "~/.agents/skills"

New skills to share. Each goes to every tool above:
  alice/fleet, which comes with Fleet and teaches an agent to use it: new for claude and codex
  alice/notes: from claude and codex
  alice/review: from claude; new for codex

General instructions. Every tool gets this text:
  "instructions/general.md":
    from claude "~/.claude/CLAUDE.md"
    new for codex "~/.codex/AGENTS.md"

Left alone:
  deploy: the tools have different files under this name. Make them the same, or give one of them another name, and run 'fleet share' again
    "~/.claude/skills/deploy"
    "~/.agents/skills/deploy"

What happens:
  Fleet makes "~/.config/fleet/fleet.toml"
  and puts copies of all this next to it: 7 files, 17.3 KiB.
  Every tool gets links to these copies. What was in that place is kept, and
  'fleet rollback' puts it back. The ID for that comes at the end.
```

An agent has no terminal to answer in. It shows you the list, and passes your yes on with [`--yes CODE`](operations.md#pass-on-a-yes). The code is only for exactly this, on this computer: the files of each skill, where a link leads, and everything that is written and placed.

## Where it looks

| Tool | Is here if there is | Skills | General instructions |
|---|---|---|---|
| `claude` | `~/.claude` | `~/.claude/skills` | `~/.claude/CLAUDE.md` |
| `codex` | `~/.codex` | `~/.agents/skills` | `~/.codex/AGENTS.md` |
| `antigravity` | `~/.gemini` | `~/.gemini/config/skills` | `~/.gemini/GEMINI.md` |

`CLAUDE_CONFIG_DIR` and `CODEX_HOME` move the folder of their tool, if they are set. The skills of Codex stay in `~/.agents/skills`, because Codex looks there in both cases. Fleet writes the folders that it found in the configuration. A tool that is in the configuration already is used as it is there, under the name that it has there. Such a folder is about this computer only: [`fleet add`](pairing.md) uses the usual one on the other.

A tool is left alone, and the others go on, if Fleet cannot place anything for it: its folder in the configuration is gone, or it has none yet and you are not allowed to make it.

A skill is a folder with a `SKILL.md` in it, or a link to such a folder. A name that begins with a dot belongs to the tool itself and is skipped. So is what Fleet placed.

## What it shares

- **The same files under the same name** in several tools are one skill. So is a link from one tool to the skill of another.
- **Different files under the same name** are left alone, all of them. Fleet never chooses and never merges.
- **What Fleet cannot take** is left alone too, with the reason: a name with other characters than lowercase letters, digits and single hyphens, a link, a `.git` or an empty folder inside, a file that cannot be read, or a skill that is [too large](configuration.md#limits).
- **Names that differ only in upper and lower case,** such as `Review` and `review`, are left alone, all of them. Many disks see one name there.
- **A link to another place,** for example to a repository, is followed once. Fleet copies what is there and the list shows that place, also if it is somewhere in the folder of a tool. Only a link to a skill that is shared itself, under the same name, is not worth a line. From then on edits there do not count any more: the tools have the copy. The place itself stays as it is.
- **A folder that is a source of your configuration** is left alone, as [`sync --same`](sync.md#take-over-what-is-exactly-the-same) does. So is a tool that reads its skills from the folder where Fleet keeps the copies.
- **Every other skill goes to every tool.**
- **Leave one out** with `--without NAME`, for example because there is a password in it. You can give that more than once. It stays where it is and stands under "Left alone". Fleet does not remember it: without the option, the next `fleet share` offers it again. If another skill in the list requires it, that is an error, because Fleet would place it all the same. If a run that was killed made a copy of it next to the configuration already, the list says where. A name that is not that of a new skill is an error too, which says which ones are new. To take out a skill that is shared already, [remove it](sync.md#remove-a-skill).

It starts nothing that is in a skill.

## The skill that comes with Fleet

[`fleet`](../skills/fleet/SKILL.md) teaches an agent to use Fleet. `fleet share` adds it to your skills, also if you have no others, and names it in the list.

- **It is yours from then on.** Edit it like any other skill. If you do, Fleet never touches it again.
- **A newer Fleet can have a newer text.** The list says so, and your yes updates it, only if you did not edit it. Other computers get that text with the next `fleet sync`.
- **You have another skill named `fleet`?** That one stays, and this one is not added.
- **To get rid of it,** [remove it](sync.md#remove-a-skill) but leave its folder and its block in `fleet.lock`. Then `fleet share` does not offer it again. To leave it out before that, only this time, use `--without fleet`.

## General instructions

- **All the same, or only one tool has a text?** Then that is `instructions/general.md`, and every tool gets it. The list shows the file of each tool, both what is replaced and what is made.
- **Different texts?** Then each tool keeps exactly its own, in a file with the name of the tool, such as `instructions/claude.md`. A tool without a text stays without one. Fleet never merges them. To make one of them later, name the same file under [`parts`](configuration.md#general-instructions) for each tool and run `fleet sync`. Texts that differ only in the empty space at the end are different too, and the list says so.
- **A text that Fleet leaves alone** counts as a different one, unless it is empty. So the only other text stays with its own tool.
- **Left alone,** with the reason: an empty file, one that is not UTF-8 or is [too large](configuration.md#limits), and one that imports another file with `@` and a relative path. That path would not work from another folder. Write it in full or beginning with `~/`, and run `fleet share` again. Not every tool takes in a file with `@`, so the list warns if such a text goes to another tool.
- **The skills folder in the configuration has to go with the file.** If you have `~/.claude/skills` in there and `CLAUDE_CONFIG_DIR` is another folder now, Fleet cannot know which `CLAUDE.md` you mean. Then it leaves the instructions of that tool alone.
- **Codex reads `AGENTS.override.md` instead of `AGENTS.md`** if there is one. Then Fleet leaves the instructions of Codex alone.
- **A link to another file** is shown in the list, unless that is the file of another tool that gets the same text now. From then on edits there do not count any more.
- **Two tools with one skills folder,** because one of the folders is a link to the other, count as one tool. The second one is left alone, with its instructions.
- **Tools that have instructions in the configuration** keep what is there.

The list and the answers never show what a text says.

## What it changes

Only what is in the list happens. If the configuration asks for more, such as a skill for another profile that you edited, the list says that `fleet sync` has more to do and leaves that alone.

1. It copies the skills to `skills` and the texts to `instructions` in the folder of the configuration, `~/.config/fleet` if you did not choose another one. Only you can read what it makes there.
2. It pins them in `fleet.lock` and writes `fleet.toml`. A skill that the configuration has without a pin is pinned too, because nothing can be placed as long as one is missing. The list names it. A new one has your user name as the owner, the name of this computer as the target and one profile, `shared`.
3. It does what [`fleet sync --same`](sync.md#take-over-what-is-exactly-the-same) does, for what is in the list. So your own folder or file, if it is exactly the same, makes place for a link and is kept. Computers with the same profile get the new skills as well, if they are [paired](pairing.md). The list names them. They do not get the instructions: those belong to one computer in the configuration.

This takes a while with many skills, because each one is flushed to the disk for each tool. After every 50 it says how far it is.

If you have a configuration, Fleet only adds to it: the skills to the profile that this computer has, and a tool that is not in it. Every other byte stays, also your comments. If it cannot do that safely because of how the file is written, it changes nothing, shows the lines to add and ends with exit code 3. A folder in `skills` with other files is never overwritten, and a text gets a name that is free.

**Stopped halfway?** Run it again. The old configuration is there or the new one, never half of one. A folder `.share-` with 16 letters and digits, or a file `.tmp-…`, can be left behind next to it. Nothing uses those any more, and Fleet does not remove them. You can.

**Changed in the meantime?** If a skill, a text or the configuration is not the same any more as in the list, Fleet stops before it changes anything (`not-approved`). Look again.

## Undo it

The end of the answer has the command, `fleet rollback ID`. It puts back exactly what was there, on every computer. The configuration stays, so the next `fleet sync` places the skills again. If you do not want that, move `~/.config/fleet` away.

## After that

- To change a skill or a text, edit it in `~/.config/fleet` and run [`fleet sync`](sync.md). Do not edit what the tools have: that is a link to a read-only copy.
- For another computer, run [`fleet add NAME`](pairing.md).
- **Before that folder goes to Git or to anybody else,** look for passwords in it. Fleet copies every file of a skill and does not look what it says.

## When it stops

- **Too many files together.** All files of all skills have to fit in one [lock file](configuration.md#limits). If they do not, Fleet names the largest skills and asks nothing.
- **No AI tool that it knows.** It says where it looked and changes nothing.
- **Another computer decides here.** If this computer is paired as a target and has no configuration of its own, run `fleet share` on the other one (`wrong-target`). Fleet does not fetch the skills that are only on this computer. Copy them by hand.
- **The configuration has a problem.** The answer is that of [`fleet config check`](configuration.md#problems).

## For programs

`--json` gives a `fleet.share` document:

- `config` is the path of the configuration.
- `tools` has the `name` and the folder `skills` of each. `is_new` says that the configuration did not have it, and `is_missing` that its folder was not there.
- `skills` are the new ones: `name`, the paths where it was found (`from`, empty for the one that comes with Fleet), the tools that had it (`had_by`) and that it was new for (`new_for`), its `files`, the places where a link led (`links`), and `is_copied` if the folder of the configuration had it already.
- `updates_own_skill` says that the skill that comes with Fleet gets a newer text.
- `instructions` are the texts for tools that had none in the configuration: the files `parts` in the folder of the configuration, the files that the tools had (`from`, in the order of `had_by`) and those that are made (`to`, in the order of `new_for`), `has_import` if it takes in another file with `@`, `sha256`, `size`, where a link led (`links`), and `is_copied` if those parts were there already.
- `left_alone` has the name of each (`what`), its `paths` and the `reason`, which is an [error](contracts.md). A name can hold any character.
- `has_more` says that the configuration asks for more than was in the list, which `fleet sync` places.
- `add_by_hand` has the lines to add if Fleet could not do that, and is `null` otherwise.
- `sync` is the [answer of `sync`](sync.md#for-programs), or `null` if nothing was placed.

`fleet share --review --json` changes nothing and gives a `fleet.share-review` document with `share`, which is the same without `sync`, and `question` and `approval_code`. Those are the list for the person who decides, and the code to [pass on their yes](operations.md#pass-on-a-yes) with. Both are `null` if there is nothing to share, or if somebody has to add it by hand.

The exit codes are those of `sync`. Without a terminal and without the right code it is 4 (`not-approved`), and nothing was changed.
