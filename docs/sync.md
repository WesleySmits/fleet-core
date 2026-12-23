# Make every computer as the configuration says

```sh
fleet sync [--target ID] [--config PATH] [--json]
```

`sync` places every skill that [the configuration](configuration.md) asks for, on this computer and on every other one that is [paired](pairing.md). What is right already stays as it is. It asks nothing and needs no terminal, so a script or an agent can run it.

```text
desk
  placed: example/format-note for codex
  right already: 3
laptop
  refused: example/format-note for codex
    not-managed: /home/example/.codex/skills/format-note: a file that Fleet did not make is in the way
  right already: 3
To undo all of this: fleet rollback 65e814b7
```

If you change a skill and `fleet.lock`, the next `sync` puts the new version in the place of the old one. A second `sync` right after it changes nothing and says so.

**A skill that you take out of the configuration stays on the computers.** `sync` does not remove skills yet.

## The configuration is the permission

For [`fleet apply`](apply.md) somebody reads the plan and types `yes`. For `sync`, what is in `fleet.toml` and `fleet.lock` is the `yes`. So **whoever can change these two files decides what is placed on all your computers.** Keep them where only you can write, and look at a change that somebody else made before you run `sync`. An agent that follows a skill does what is in it.

That is also why Fleet never picks up a configuration from the folder where you happen to be. A repository that you cloned could then bring its own skills to your computers. [Where Fleet looks](configuration.md) is fixed, unless you name another file yourself with `--config` or `FLEET_CONFIG`.

Everything else is the same as with `apply`. Each skill is a run of its own, with its own plan and [journal](storage.md#runs), and every check is made. Another computer still accepts only what [its pairing](worker.md#what-a-controller-can-change) allows.

## What goes wrong stays small

- **Something that Fleet did not make is in the way.** It stays. That skill is `refused` with the path and the reason, and all others go on.
- **A computer is off.** That is an `error` at that computer. All computers are done at the same time, so the others do not wait for it.
- **The connection breaks after a run was allowed to start.** That skill is `unknown`, with the ID of its run, and nothing more is tried on that computer. `fleet inspect RUN` tells how it ended, [once there is a connection](remote.md#when-the-connection-is-lost).
- **An earlier run on a computer is not finished.** Nothing is tried there. The error names the command that solves it, [`fleet reconcile RUN`](recovery.md#after-an-interruption).
- **Two of these commands run at once.** At each computer the second one waits for the first, and then finds everything right.

`not tried` counts the skills that this kept from their turn. After you solved it, run `fleet sync` again.

| Exit code | Meaning |
|---|---|
| 0 | Everything is as the configuration says |
| 5 | Something was refused, or a computer could not be used |
| 6 | Nobody here knows how something ended, or an earlier run is not finished |
| 1, 2, 3 | As [everywhere](contracts.md#errors). Nothing was changed |

## Undo it

```sh
fleet rollback 65e814b7
```

With the ID of a `sync`, `rollback` [undoes](recovery.md#undo-a-run) every run that it made, on all computers, the newest first. If one is refused, the others go on. The answer looks like that of `sync` and has the same exit codes, and what it changed can be undone in the same way.

**The next `sync` places the skills again**, unless you change the configuration too.

If Fleet is killed during a `sync`, there is no ID for all of it. Every run that was made can still be undone by its own ID: the names in `runs/` and `sent/` in [the state folder](storage.md).

## For programs

`--json` gives a `fleet.sync` document. `id` is what `rollback` needs, or `null` if nothing was changed. Each of the `computers` has:

| Field | Meaning |
|---|---|
| `target` | Its name in the configuration |
| `error` | Why nothing was done there, or nothing more after `skills`. `null` if all had their turn |
| `skills` | For each: `product`, `skill`, `outcome`, `run` and `reason` |
| `not_tried` | How many skills are missing in `skills` |

`outcome` is `unchanged`, `changed`, `refused` or `unknown`. `run` is `null` if nothing was started, and `reason` is there for the last two. After `unknown`, `error` can be `null` while `not_tried` is not 0.

## What you cannot rely on

- **Which computer this is, the first time.** If the configuration has several targets with transport `local` that could be this one, `sync` refuses them all. Name the right one once with `--target`. From then on this computer knows its name, and the others stay an error on it.
- **A run that somebody starts at the other computer at the same moment.** `sync` can then report it as not finished, or refuse a skill as `outdated-plan`. The next `sync` finds out.
- **All computers at once.** They change one after the other, and one that is off stays behind until the next `sync`.
