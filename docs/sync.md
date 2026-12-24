# Make every computer as the configuration says

```sh
fleet sync [--target ID] [--take-over] [--dry-run] [--config PATH] [--json]
```

## Add or change a skill

1. **To add one,** put its folder in `skills` next to `fleet.toml`, for example `skills/format-note` with a `SKILL.md` in it. Name it in a profile in `fleet.toml`: `"example/format-note"`.
2. **To change one,** edit the files in its folder. That is all.
3. Run `fleet sync`.

## What it does

First it brings `fleet.lock` in line with the folders of the skills, exactly like [`fleet config pin`](configuration.md#add-or-change-a-skill). Then it places every skill that [the configuration](configuration.md) asks for on this computer and on every other one that is [paired](pairing.md). What is right already stays as it is. It asks nothing and needs no terminal, so a script or an agent can run it.

```text
fleet.lock: added example/format-note
desk
  placed: example/format-note for codex
  right already: 3
laptop
  refused: example/format-note for codex
    not-managed: /home/example/.codex/skills/format-note: a file that Fleet did not make is in the way
  right already: 3
To undo all of this on the computers: fleet rollback 65e814b7
```

A changed skill comes in the place of the old one. A second `sync` right after it changes nothing and says so.

**A skill that you take out of the configuration stays on the computers.** `sync` never removes one by itself. To do that, [remove it](#remove-a-skill).

## Remove a skill

```sh
fleet remove PUBLISHER/NAME [--target ID] [--dry-run] [--config PATH] [--json]
```

1. Take the skill out of the profiles in `fleet.toml`.
2. Run `fleet remove example/format-note`.

That takes the link of this one skill away from every product on every computer in the configuration, or only on `--target`. It asks nothing, and [`fleet rollback`](#undo-it) puts it back everywhere. What the skill requires has to be there then, as Fleet placed it.

- **While a profile still asks for it,** nothing is removed at all (`still-required`): the next `sync` would place it again.
- **Where another skill that Fleet placed requires it,** it stays in that folder and the answer names that skill. From the other folders and computers it does go. What the removed skill itself required stays too. Remove those one by one, each before what it requires.
- **Only what Fleet placed goes.** A file, folder or link of somebody else with the same name stays, and is `refused` as `not-managed`, so that you know it is still there. A skill of which the files were edited on that computer stays as well (`modified-release`).
- **Nothing is deleted next to `fleet.toml`.** To throw the skill away for good, delete its folder there together with its block in `fleet.lock`. Fleet also keeps the files in its own state folder, because the undo needs them.
- **A program that is running** can have read the skill already. It is gone in a new session.

The answer looks like that of `sync`, with the same exit codes.

## General instructions

`sync` also places the general instructions of each program that has them in [the configuration](configuration.md#general-instructions), after its skills. Edit a part, run `fleet sync`, and every program on every computer has the new text:

```text
desk
  placed: alice/instructions for claude
  placed: alice/instructions for codex
```

They are placed like a skill: `AGENTS.md` becomes a symbolic link to a read-only copy that Fleet keeps. So looking first, taking over a link and undoing work in the same way. Another computer needs a pairing that [names the file](pairing.md#pair).

- **Your own file stays.** If there is an `AGENTS.md` that is not a link, Fleet refuses it and changes nothing. Put its text in a part, move the file away and run `sync` again.
- **Edit the parts, not the placed file.** Some editors put a new file in the place of the link. That one is yours from then on, and `sync` refuses to replace it. If somebody changes the read-only copy itself, `sync` says `modified-release` and leaves that alone too.
- **`sync` does not take them away,** not even after you take them out of the configuration, and `fleet remove` is only for skills. [`fleet rollback`](#undo-it) with the ID of the `sync` that placed them does.
- **`fleet explain` and `fleet plan` do not know about them yet.** To look first, use `fleet sync --dry-run`.
- **Fleet shows no text of them**, not in answers and not in errors. The text is in [the state folder](storage.md) of each computer that gets it and of the one where you run `sync`, where only you can read it. Older texts stay there too, so do not put a password in them.

## Look first

`fleet sync --dry-run` says what would change on every computer and changes no skill there. It does bring `fleet.lock` in line, because that is what it looks at, and it keeps the plans that it made. Nobody carries those out by themselves.

## Take over links that something else made

A program that placed your skills before can have left links in the folder. Fleet leaves those alone and refuses the skill:

```text
  refused: example/format-note for codex
    not-managed: /home/example/.codex/skills/format-note: a link that Fleet did not make leads to "/home/example/old/format-note"; 'fleet sync --take-over' replaces it
```

With `--take-over`, Fleet puts its own link there. **Look first with `--take-over --dry-run`:** that names each link that would go, and where it leads. What a link leads to is never read, changed or removed.

- [`fleet rollback`](#undo-it) puts back exactly the same link. If what it led to is gone by then, the link leads to nothing.
- Only links are taken over. A file or a folder that Fleet did not make always stays, and so does the link of another installation of Fleet: one that goes through a release, `releases/` and 64 hexadecimal digits. If that installation is gone, remove such a link yourself.
- Only for skills and instructions that the configuration asks for. All other links stay as they are.
- **The other program does not know about it** and can put its own link back. Tell it to leave the skill alone first. If it did put one back, `sync` refuses that skill again, so you do find out.

## The configuration is the permission

For [`fleet apply`](apply.md) somebody reads the plan and types `yes`. For `sync`, what is in `fleet.toml`, in the folders of the skills next to it and in the parts of the instructions is the `yes`. So **whoever can write there decides what is placed on all your computers.** Every file in the folder of a skill goes along, except `.DS_Store`, so keep notes and secrets out of it. Keep all of it where only you can write, and look at a change that somebody else made before you run `sync`. An agent that follows a skill does what is in it, and general instructions count in every session.

That is also why Fleet never picks up a configuration from the folder where you happen to be. A repository that you cloned could then bring its own skills to your computers. [Where Fleet looks](configuration.md) is fixed, unless you name another file yourself with `--config` or `FLEET_CONFIG`.

Everything else is the same as with `apply`. Each skill is a run of its own, with its own plan and [journal](storage.md#runs), and every check is made. Another computer still accepts only what [its pairing](worker.md#what-a-controller-can-change) allows.

## What goes wrong stays small

- **The configuration has a problem,** such as a mistake in a name. No skill is placed anywhere, and the report is that of `fleet config pin`. The lock file can have been updated for other skills.
- **`fleet.lock` cannot be updated,** for example because you saved it at that moment (`busy`). No skill is placed either. Run `fleet sync` again.
- **Something that Fleet did not make is in the way.** It stays, unless it is a link and you ask to [take it over](#take-over-links-that-something-else-made). That skill is `refused` with the path and the reason, and all others go on.
- **Something comes in the way during a run.** That skill is `conflict`. What is not of Fleet stays, but a part of what the run did can stay too, and a link that the run took over can be gone. `fleet inspect RUN` says what it left, and where that link led.
- **A computer is off.** That is an `error` at that computer. All computers are done at the same time, so the others do not wait for it.
- **The connection breaks after a run was allowed to start.** That skill is `unknown`, with the ID of its run, and nothing more is tried on that computer. `fleet inspect RUN` tells how it ended, [once there is a connection](remote.md#when-the-connection-is-lost).
- **An earlier run on a computer is not finished.** Nothing is tried there. The error names the command that solves it, [`fleet reconcile RUN`](recovery.md#after-an-interruption).
- **Two of these commands run at once,** also `remove` and the undo of a sync. The second one waits until the first is done, says so on standard error, and only then reads the configuration or what there is to undo.

`not tried` counts the skills that this kept from their turn. After you solved it, run `fleet sync` again.

| Exit code | Meaning |
|---|---|
| 0 | Everything is as the configuration says |
| 5 | Something was refused or ended as a conflict, a computer could not be used, or `fleet.lock` was changed in the meantime |
| 6 | Nobody here knows how something ended, or an earlier run is not finished |
| 1, 2, 3 | As [everywhere](contracts.md#errors). No skill was placed |

## Undo it

```sh
fleet rollback 65e814b7
```

With the ID of a `sync` or a `remove`, `rollback` [undoes](recovery.md#undo-a-run) every run that it made, on all computers, the newest first. If one is refused, the others go on. The answer looks like that of `sync` and has the same exit codes, and what it changed can be undone in the same way.

It does not touch `fleet.lock`, the folders of your skills or the parts of your instructions. So **the next `sync` places the new text again**, unless you put those back too, or take a new skill out of `fleet.toml`.

**If a `sync` is stopped halfway,** for example with Ctrl-C, this works too. The ID is on standard error before the first run starts, and each run is written down before it starts. If a run was not finished, `rollback` names the `fleet reconcile RUN` that has to come first. A run that never started is taken back, so that it cannot start later either, and counts as `unchanged`.

**If the undo itself is stopped halfway,** give the same command again, with the same ID. Standard error says that too.

If a later `sync` changed the same skill, that one has to be undone first. The answer gives its ID. It cannot do that for a later `fleet remove`: then it says that the link was removed, and `remove` told the ID.

## For programs

`--json` gives a `fleet.sync` document, also for `fleet remove`. `id` is what `rollback` needs, or `null` if there is nothing that it can undo. `pinned` has the `name` and `change` (`added` or `changed`) of each package that was updated in `fleet.lock`; after an undo it is empty. `undo_first` has the IDs of later syncs that have to be undone before this one. Their order means nothing. If the configuration has a problem, the answer is a [document of `fleet config pin`](configuration.md#add-or-change-a-skill) instead. Each of the `computers` has:

| Field | Meaning |
|---|---|
| `target` | Its name in the configuration |
| `error` | Why nothing was done there, or nothing more after `skills`. `null` if all had their turn |
| `skills` | For each skill, and for instructions under the name `<owner>/instructions`: `product`, `skill`, `outcome`, `run` and `reason`, and `taken_over` with the `path` and the old text (`to`) of each link that Fleet did not make and replaced. It is left out if there are none |
| `not_tried` | How many skills are missing in `skills` |

`outcome` is `unchanged`, `changed`, `refused`, `conflict` or `unknown`, and with `--dry-run` `planned` instead of `changed`. `run` is `null` if nothing was started, and `reason` is there for the last three. After `unknown`, `error` can be `null` while `not_tried` is not 0.

## What you cannot rely on

- **A program that is already running.** Most read their instructions at the start of a session, so a new text counts from the next session. Fleet does not tell a program about it and does not check that it reads the file.
- **An instruction file directly in the home folder**, or in another folder that has Fleet's state folder in it. Fleet refuses that, as it does for skills.
- **Which computer this is, the first time.** If exactly one target with transport `local` could be this computer, it takes that name. So a new computer to which you copy the configuration of another one becomes that other one. Give it a target of its own first, and name it once with `--target`. If the configuration has several targets with transport `local` that could be this one, `sync` refuses them all. Name the right one once with `--target`. From then on this computer knows its name, and the others stay an error on it.
- **A run that somebody starts at the other computer at the same moment.** `sync` waits two seconds, once, and can then report it as not finished, or refuse a skill as `outdated-plan`. The next `sync` finds out.
- **All computers at once.** They change one after the other, and one that is off stays behind until the next `sync`.
