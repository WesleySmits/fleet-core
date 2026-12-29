# Make every computer as the configuration says

```sh
fleet sync [--target ID] [--same] [--take-over] [--dry-run] [--config PATH] [--json]
```

## Add or change a skill

Do your AI tools have skills already? Begin with [`fleet share`](share.md). It writes the configuration for you. By hand it goes like this:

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

A changed skill comes in the place of the old one. A second `sync` right after it changes nothing and says so. With many skills this takes a while, and after every 50 it says how far it is.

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
- **What was there before Fleet stays kept.** If Fleet [took over your folder](#take-over-what-is-exactly-the-same), it does not put it back: you asked to take the skill away. The answer says where the folder is. To have it in its old place again, first undo the `remove` and then the `sync` that took it over.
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

They are placed like a skill: `AGENTS.md` becomes a symbolic link to a read-only copy that Fleet keeps. So looking first, taking over a link and undoing work in the same way. Another computer needs a pairing that [names the file](pairing.md#pair-by-hand).

- **Your own file stays.** If there is an `AGENTS.md` that is not a link, Fleet refuses it and changes nothing. Put its text in a part, move the file away and run `sync` again. If the parts give exactly the text of the file, [`--same`](#take-over-what-is-exactly-the-same) does that move for you.
- **Edit the parts, not the placed file.** Some editors put a new file in the place of the link. That one is yours from then on, and `sync` refuses to replace it. If somebody changes the read-only copy itself, `sync` says `modified-release` and leaves that alone too.
- **`sync` does not take them away,** not even after you take them out of the configuration, and `fleet remove` is only for skills. [`fleet rollback`](#undo-it) with the ID of the `sync` that placed them does.
- **`fleet explain` and `fleet plan` do not know about them yet.** To look first, use [`fleet inventory`](inventory.md) or `fleet sync --dry-run`.
- **Fleet shows no text of them**, not in answers and not in errors. The text is in [the state folder](storage.md) of each computer that gets it and of the one where you run `sync`, where only you can read it. Older texts stay there too, so do not put a password in them.

## Look first

[`fleet inventory --target ID`](inventory.md) shows how one computer differs from your configuration, and writes nothing at all. `fleet sync --dry-run` says what would change on every computer and changes no skill there. It does bring `fleet.lock` in line, because that is what it looks at, and it keeps the plans that it made. Nobody carries those out by themselves.

## Only some of it

```sh
fleet sync --only desk/codex/example/format-note --only laptop/codex/example/format-note
```

`--only TARGET/PRODUCT/OWNER/NAME` places one skill for one program on one computer, and `OWNER/instructions` its general instructions. Give it as often as you like. A whole `sync` needs no question, because the whole configuration is the permission. For a part of it Fleet shows what each place has now and what it gets, and asks for a `yes`:

```text
desk
  place: example/format-note for codex
    "/home/example/.codex/skills/format-note": 1 (0f1e2d3c) becomes 1 (4b5a6978)
laptop
  nothing is done here: not-reachable: ...
fleet.lock gets the new files of example/format-note. Every other place that has it gets those with the next 'fleet sync'.
```

- **What a skill requires goes along.** A skill that is only there because others require it goes together with those.
- **Only what it needs is pinned** in `fleet.lock`, and also each skill that has no pin yet, because nothing can be placed without. Other skills that you edited stay as they were everywhere.
- **What Fleet did not make, or what somebody edited, stays.** `--only` cannot have `--take-over` or `--same`.
- **A yes is for exactly this list.** Fleet looks again just before it begins, on the other computers too. If anything that would change is different by then, or a computer that was off is back, it changes nothing (`not-approved`).
- [`fleet rollback`](#undo-it) undoes it like every sync.

An agent or a program [passes on a yes](operations.md#pass-on-a-yes) with `--yes CODE`. With `--review --json` it gets the list and that code in one document, see [below](#a-review).

## Take over links that something else made

A program that placed your skills before can have left links in the folder. Fleet leaves those alone and refuses the skill:

```text
  refused: example/format-note for codex
    not-managed: /home/example/.codex/skills/format-note: a link that Fleet did not make leads to "/home/example/old/format-note"; 'fleet sync --take-over' replaces it
```

With `--take-over`, Fleet puts its own link there. **Look first with `--take-over --dry-run`:** that names each link that would go, and where it leads. What a link leads to is never read, changed or removed.

- [`fleet rollback`](#undo-it) puts back exactly the same link. If what it led to is gone by then, the link leads to nothing.
- Any link is taken over, but a file or a folder only if it [is exactly the same](#take-over-what-is-exactly-the-same). The link of another installation of Fleet always stays: one that goes through a release, `releases/` and 64 hexadecimal digits. If that installation is gone, remove such a link yourself.
- Only for skills and instructions that the configuration asks for. All other links stay as they are.
- **The other program does not know about it** and can put its own link back. Tell it to leave the skill alone first. If it did put one back, `sync` refuses that skill again, so you do find out.

## Take over what is exactly the same

You can have a skill in an ordinary folder, and the same skill in the configuration. Then `fleet sync --same` puts the link of Fleet in the place of that folder. It does the same for an instruction file.

```text
desk
  placed: example/format-note for codex
    in the place of the same "/home/example/.codex/skills/format-note", kept in "/home/example/.local/state/fleet/kept/65e814b7c0de4a5f9b1d2e3f40516273/format-note"
```

**Fleet compares first.** The folder has to hold exactly the files of the skill: the same names, the same contents, and the same files that can be executed. A `.DS_Store` file does not count. If there is anything else, such as one more file, a link, an empty folder or a `.git`, or if Fleet cannot read all of it, the skill is refused and the answer says what differs. `--same --dry-run` names each path that would go.

**Fleet deletes and copies nothing.** It moves the folder as a whole to [its state folder](storage.md#what-is-in-it), in the same moment as the link gets the name. Nothing is left in the skills folder that a program could take for a second skill. After the move Fleet compares once more. If somebody edited the folder in between, it goes back and the skill is a `conflict`.

- [`fleet rollback`](#undo-it) moves the same folder back, with its times, permissions, extended attributes and `.DS_Store`. What you changed inside the kept folder comes back too.
- **An undo overwrites nothing.** If something new has the name, the folder stays kept and the answer says where it is.
- **A kept instruction file that you edit may not come back by itself.** Many editors save by putting a new file in the place of the old one. Fleet does not take that for the file that it moved, and refuses the undo. The answer names the place. Remove the link and move the file back yourself.
- **A source of your configuration always stays,** also with `--take-over`. If your skills folder is the folder with your sources, or a part of your instructions is the file that the program reads, Fleet refuses that one. So does a folder with a source in it, or one inside a source. Otherwise the next `sync` would find a link where the source was. Keep your sources in another folder. Fleet only knows the sources of the configuration that you use, on the computer where you run `sync`. It does not see that another computer has the same folder through a network disk.
- **A program that has a file open during the move** keeps writing in the kept original. The new place does not get that text.
- **Hard links are separated.** If `AGENTS.md` and `CLAUDE.md` are one file with two names, only the name that Fleet takes over becomes a link, and an edit through the other one no longer counts for both. Fleet does not say so.
- An update of the skill, and an undo of only that update, do not touch what is kept. Fleet never throws it away. If you are sure that you do not need it, you can delete it yourself. The `sync` that took it over can then not be undone.
- **A link that Fleet did not make** is replaced only if it leads to exactly the same. Fleet reads that when it makes the plan, and does not change or keep it: only the link goes. Any other link stays. [`--take-over`](#take-over-links-that-something-else-made) replaces those too, and does everything that `--same` does.
- **The state folder has to be on the same disk.** Otherwise the folder cannot be moved in one moment, so it stays (`unsafe-storage`). A folder that you may not write in stays as well (`not-permitted`).
- Fleet knows the kept folder by its number on the disk (its inode). After you restored the state folder from a backup, that is another one. Then Fleet refuses to put it back, and you have to move it yourself. The answer names the place, and `fleet remove` still names it too.
- [A paired computer](pairing.md) with an older Fleet refuses `--same` with `unsupported-version` and changes nothing. The other way round, an older Fleet that asks a newer one for `--take-over` stops at the first skill of which such a folder is there, also with `unsupported-version`. That folder stays, and the skills after it on that computer do not get their turn. Update the older one.

## The configuration is the permission

For [`fleet apply`](apply.md) somebody reads the plan and types `yes`. For `sync`, what is in `fleet.toml`, in the folders of the skills next to it and in the parts of the instructions is the `yes`. So **whoever can write there decides what is placed on all your computers.** Every file in the folder of a skill goes along, except `.DS_Store`, so keep notes and secrets out of it. Keep all of it where only you can write, and look at a change that somebody else made before you run `sync`. An agent that follows a skill does what is in it, and general instructions count in every session.

That is also why Fleet never picks up a configuration from the folder where you happen to be. A repository that you cloned could then bring its own skills to your computers. [Where Fleet looks](configuration.md) is fixed, unless you name another file yourself with `--config` or `FLEET_CONFIG`.

Everything else is the same as with `apply`. Each skill is a run of its own, with its own plan and [journal](storage.md#runs), and every check is made. Another computer still accepts only what [its pairing](worker.md#what-a-controller-can-change) allows.

## What goes wrong stays small

- **The configuration has a problem,** such as a mistake in a name. No skill is placed anywhere, and the report is that of `fleet config pin`. The lock file can have been updated for other skills.
- **`fleet.lock` cannot be updated,** for example because you saved it at that moment (`busy`). No skill is placed either. Run `fleet sync` again.
- **Something that Fleet did not make is in the way.** It stays, unless you ask to take over [a link](#take-over-links-that-something-else-made) or [what is exactly the same](#take-over-what-is-exactly-the-same). That skill is `refused` with the path and the reason, and all others go on.
- **Something comes in the way during a run.** That skill is `conflict`. What is not of Fleet stays, but a part of what the run did can stay too, and a link that the run took over can be gone. `fleet inspect RUN` says what it left, where that link led, and where a folder that it took over is kept.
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

**To see first what it would do,** add `--review`. That changes nothing, and ends with the command that undoes exactly what it showed. What it leaves alone, for example on a computer that is off, stays out of that. A program gets the same [as a document](#a-review-of-an-undo).

If a later `sync` changed the same skill, that one has to be undone first. The answer gives its ID. It cannot do that for a later `fleet remove`: then it says that the link was removed, and `remove` told the ID.

## For programs

`--json` gives a `fleet.sync` document, also for `fleet remove`. `id` is what `rollback` needs, or `null` if there is nothing that it can undo. `pinned` has the `name` and `change` (`added` or `changed`) of each package that was updated in `fleet.lock`; after an undo it is empty. `undo_first` has the IDs of later syncs that have to be undone before this one. Their order means nothing. If the configuration has a problem, the answer is a [document of `fleet config pin`](configuration.md#add-or-change-a-skill) instead. Each of the `computers` has:

| Field | Meaning |
|---|---|
| `target` | Its name in the configuration |
| `error` | Why nothing was done there, or nothing more after `skills`. `null` if all had their turn |
| `skills` | For each skill, and for instructions under the name `<owner>/instructions`: `product`, `skill`, `outcome`, `run` and `reason`, and two that are left out if they are empty. `taken_over` has the `path` and the old text (`to`) of each link that Fleet did not make and replaced. For a folder or file, `kept` is `true` and `to` is where it is now; with `--dry-run` only the folder in which it would be kept. `still_kept`, after a `remove`, has the paths of what Fleet took over there before and still keeps |
| `not_tried` | How many skills are missing in `skills` |

`outcome` is `unchanged`, `changed`, `refused`, `conflict` or `unknown`, and with `--dry-run` `planned` instead of `changed`. `run` is `null` if nothing was started, and `reason` is there for the last three. After `unknown`, `error` can be `null` while `not_tried` is not 0.

### A review

`fleet sync --only ... --review --json` only looks. It writes nothing, also not `fleet.lock`, and gives a `fleet.sync-review` document. The exit code is 0 if it could look at the configuration, whatever it found.

| Field | Meaning |
|---|---|
| `pinned` | What would be updated in `fleet.lock` |
| `computers` | Each with `target`, `error`, which says why nothing is done there, and `skills` |
| `skills` of a computer | `product`, `skill`, `outcome` (`planned`, `unchanged` or `refused`), `reason`, and `items`: this one and everything that it requires, as in [`fleet inventory`](inventory.md#in-json) |
| `question` | The list for the person who decides, or `null` if nothing would change |
| `approval_code` | For `--yes`, only after that person said yes to exactly this `question`. `null` if there is none |

Then give the same command with `--yes CODE` instead of `--review`. The answer is a `fleet.sync` document. It also has what you chose and was right already, and what Fleet left alone, with the reason. Then the exit code is not 0. If the connection to Fleet is lost before that answer, look with [`fleet syncs`](#earlier-syncs) and `fleet inventory` before you try again.

### A review of an undo

`fleet rollback RUN --review --json` only looks, for a sync and for one run. It gives a `fleet.rollback-review` document. The exit code is 0 if it could look, whatever it found, also if a computer is off.

| Field | Meaning |
|---|---|
| `id` | The whole ID of the sync or the run |
| `undo_first` | The IDs of later syncs that have to be undone before this one. The yes does not do that |
| `computers` | Each with `target`, `error`, which says why some of its runs are `unknown`, and `runs`: all of them, in the order in which they are undone |
| `question` | The list for the person who decides, or `null` if there is nothing to undo |
| `approval_code` | For `--yes`, only after that person said yes to exactly this `question`. `null` if there is none |

Each of the `runs` has `run`, `product`, `skill`, `reason` and `outcome`:

| `outcome` | Meaning |
|---|---|
| `planned` | The yes undoes it. `changes` says what that does, and is empty for all others |
| `not-started` | It never began. The yes makes sure that it never will. If it begins right before that and stops halfway, the yes is also for ending it, as `fleet reconcile` does. A review leaves it as it is. If another run on that computer is not finished, the yes cannot do this and the answer says so |
| `unchanged` | Everything is as it was before this run |
| `refused` | It cannot be undone now, or its journal is lost and nobody can say whether it began. `reason` has [the code](recovery.md#undo-a-run) |
| `unknown` | Nobody could look. `error` of its computer says why |

Each of the `changes` has a `path`, and what is there `now` and `then`, each with a `kind`: `nothing`, `release` with the `version` and `tree` that Fleet placed, `link` with the text (`to`) of a link that Fleet did not make, or `kept` with the place in which Fleet keeps your folder or file (`in`). If `then` is `nothing`, it is taken away. Otherwise something is put back.

Then give the same command with `--yes CODE` instead of `--review`. It looks again. If it finds something else to do than the review, it does nothing and says `not-approved`: a later `sync` of the same skill, a computer that was off and is there, or one that is gone. A run that was `not-started` and begins just then is not undone, but `refused`. If it also stops halfway in that moment, Fleet can end it first, as the question says: it puts back what the run did. Otherwise it is `refused` too, and the next review says that it needs `fleet reconcile`. The answer is the same document as without `--yes`. For a sync it also has the runs that were left out, with the reason, or in `not_tried`. Then the exit code is not 0.

**A code counts once.** As soon as an undo of one of these runs has begun, the code is worth nothing, also if somebody undid that undo. This computer only knows of an undo that began here. So if the answer is lost, you can give the same command again: it does nothing twice. Then ask for a new review, which shows what is left.

A review stores nothing on this computer. Another computer is asked for a plan, and [that leaves a file there](remote.md#what-you-cannot-rely-on). Nobody carries it out, and it expires after 15 minutes.

### Earlier syncs

`fleet syncs` shows the last 50 syncs that began here, the newest first, also those of `fleet share`, `fleet remove` and an undo. It asks no other computer. With `--json` it gives `fleet.syncs`: `now_ms`, `syncs`, and `omitted`, how many older ones there are. Each of the `syncs` has:

| Field | Meaning |
|---|---|
| `id` | What `fleet rollback` needs |
| `at_ms` | When it began, by the clock of this computer, or `null` if nobody can tell |
| `undone_by` | The `id` of the last sync that began to undo this one, or `null`. It can have undone only a part |
| `runs` | What was about to start: `run`, `target`, `product`, `skill`, and `did`, which is `place`, `remove`, `undo` or `null`. [`fleet inspect RUN`](recovery.md) says how it ended. `undo` says what became of undoing it, see below |
| `error` | Why what is stored about it cannot be used, or has too many runs to show (`message-too-large`), or `null` |

`undo` is left out if nothing here began to undo that run, or if that was undone itself. It has the `run` that did it or tried to, the `sync` that this was a part of, or `null` if somebody undid only this run, and the `outcome`, with the same meaning as above: `changed` if the run was undone, `refused` if everything is still as it was, `conflict` if it was undone for a part, and `unknown` if nobody here knows. So a sync is undone completely if all of its runs have `changed`. If somebody began to undo that undo and it is `unknown` or `conflict` how that ended, `run` and `sync` are those of that last one. After `unknown`, `fleet reconcile` with that `run` finds out, and `fleet syncs` knows it from then on. An undo on another computer by a Fleet before 0.5.0 is `unknown` too.

## What you cannot rely on

- **A program that is already running.** Most read their instructions at the start of a session, so a new text counts from the next session. Fleet does not tell a program about it and does not check that it reads the file.
- **An instruction file directly in the home folder**, or in another folder that has Fleet's state folder in it. Fleet refuses that, as it does for skills.
- **Which computer this is, the first time.** If exactly one target with transport `local` could be this computer, it takes that name. So a new computer to which you copy the configuration of another one becomes that other one. Give it a target of its own first, and name it once with `--target`. If the configuration has several targets with transport `local` that could be this one, `sync` refuses them all. Name the right one once with `--target`. From then on this computer knows its name, and the others stay an error on it.
- **A run that somebody starts at the other computer at the same moment.** `sync` waits two seconds, once, and can then report it as not finished, or refuse a skill as `outdated-plan`. The next `sync` finds out.
- **All computers at once.** They change one after the other, and one that is off stays behind until the next `sync`.
