# What needs attention

`fleet attention` says what needs you, the most severe first, and what it does not know.

```
fleet attention
fleet attention --all
fleet attention --target laptop
```

Without an option it is about this computer, and needs no configuration. `--all` is about this one and every other one in it.

## What it looks at

It only uses what is quick to read, and stores nothing:

- **Measurements** are the last ones that are stored here, the same as in [`fleet status`](status.md). It does not measure.
- **Projects** come from the last scan of [`fleet projects --refresh`](projects.md), on the computer that they are on. It never starts a scan, because that can take minutes.
- **Services, timers and Docker** are read now, as [`fleet services`](services.md) does.

All computers are asked at the same time, with two connections for each. An SSH server [refuses some if more than ten begin at once](status.md), so that can happen with more than five computers behind one host. One that is off or broken does not hold up the others, and is in the list itself. Each gets 30 seconds to connect and 30 to answer. The computers that are asked can have an older Fleet, because the rules are applied here.

## The rules

| Found | Severity |
|---|---|
| The disk is 90% full or more, with less than 20 GiB free | Critical |
| The same, with less than 50 GiB free | Warning |
| The same, with more free | Information |
| A service or timer failed that is not part of the operating system | Warning |
| Docker is there, but does not respond | Warning |
| A checkout has conflicts | Warning |
| A checkout has commits that were not pushed | Information |
| A computer does not answer | Information, because most are off now and then |
| A computer is not paired, or something else is wrong with it | Warning |
| The last attempt to measure a computer failed, while it can be reached | Warning |

A computer "does not answer" if `ssh` got no answer from it at all. That is also so if `ssh` itself refused, for example because a host key changed. `error` says which.

Projects that are [hidden or parked](projects.md#choose-what-you-see) are left out. The reasons for a checkout are [those of `fleet projects`](projects.md#what-needs-attention).

## What is not known

Something that nobody could look at is never called fine. It is in a list of its own, with the reason. That is also so if something else was found on that computer.

**Commits that nobody can compare are not known.** A checkout has no number of unpushed commits if it follows no branch, if that branch is gone, if it is on a commit instead of a branch, or if the project has no remote. Then `projects` is in this list with `not-compared`, so the verdict is never `clear`. `fleet projects` shows which ones they are. Follow a branch, or hide or park the project, if you want it to be `clear`.

Without Git nobody can look for projects, so then they are not known either. A scan that could not read something is `partial`, also if that was in a project that is hidden or parked.

An answer can also be too old:

| Source | Too old after | Why |
|---|---|---|
| Measurements | 10 minutes | It is about what is stored on the computer that asks. For this computer [the monitor](monitor.md) measures each minute, so then it does not run. It does not measure others: `fleet status --refresh` does. A full disk from before does not count any more |
| Projects | 24 hours | You start a scan yourself, and work goes on after it. What it found stays in the list with its age, because it is mostly still so. Only the rest cannot be called fine |

An age that nobody can tell, because a clock was set back, is too old as well. Services are read now, so they cannot be.

A checkout that the last scan did not find, for example because its disk was not there, stays in the list and says so.

## Exit codes

| Exit code | Meaning |
|---|---|
| 0 | Nothing was found, and everything is known |
| 10 | Something was found, however severe. More can be unknown |
| 11 | Nothing was found, but something is not known |

Others mean that the command itself failed, [as always](contracts.md#errors). A computer that gives no answer is no failure of the command. A `--target` with transport `local` that is another computer than this one is, as for every command: `wrong-target`, with exit code 4. `--all` still answers for the others, so there it is a finding.

## In JSON

`--json` prints a `fleet.attention` document. [An example](../tests/client/attention.json). `verdict` is `clear`, `found` or `unknown`, the same three as the exit codes. `computers` has this one first and then the others by name. `target` is `null` for this computer without an option, and with `--all` if the configuration has no name for it.

**All ages are in milliseconds at `now_ms`,** and already corrected for the clock of the other computer. `null` means that nobody can tell. If you keep the document, add the time since you got it.

Each computer has:

- `findings`, the most severe first. At most one of each `code`, and at most one that begins with `computer-`. So the computer and the `code` together stay the same while the numbers change. `age_ms` is of the look that it comes from.
- `unknown`: a `source`, a `reason`, the age of the last answer, the first `error` if there is one, and how many different ones there are besides it. A source can be there more than once, as `partial`, `too-old` and `not-compared`.
- `looked_at`: each source that gave an answer, with its age, also if nothing was found in it or the computer does not have it.

| `code` | `facts` |
|---|---|
| `computer-not-reachable`, `computer-not-paired`, `computer-not-measured`, `computer-error` | `error`. `last_measured` is `null` if it was never measured, and else has the age of the oldest value. `failed` has those of `cpu`, `memory` and `disk` that the last attempt could not measure |
| `disk-almost-full` | `used_bytes` and `total_bytes` |
| `services-failed` | `services`, each with `name`, `scope` (`user` or `system`) and `last_exit` |
| `timers-failed` | `timers`, each with `name`, `scope`, the unit that it `starts`, and `last_age_ms`, how long ago it went off |
| `docker-not-responding` | `error` and `other_errors` |
| `conflicted`, `unpushed` | `projects`, how many there are, and `checkouts` |

`left_out` next to a list says how many did not fit in the document. What is least severe is cut first. `can_be_more_projects` and `can_be_more_checkouts` say that the scan itself did not fit, so nobody knows how many there are.

A checkout that Fleet [removed after the scan](operations.md#lists-from-before-an-operation) is not in it. If nobody knows what an operation did after the scan to a project that counts, or not all journals could be read, `projects` is in `unknown` as `partial`, with the reason. So then the verdict is never `clear`.

A checkout has the IDs `project` and `checkout` of [`fleet.projects`](projects.md#json), and the fields that say what is going on there. `not_seen` is `null` if the last scan found it. If not, the rest is from before, and its `age_ms` says when the project was last seen.

| `reason` | Meaning |
|---|---|
| `missing` | Nobody looked yet, or the Fleet there is too old to tell it |
| `failed` | It could not be read |
| `partial` | What was found is right, but there can be more |
| `not-compared` | Only for `projects`: [nothing tells whether all commits were pushed](#what-is-not-known) |
| `too-old` | [See above](#what-is-not-known) |
| `not-reachable` | The computer gave no answer |
| `not-asked` | It is not paired, or the configuration is about another computer |

The `source` is `measurements`, `user-services`, `system-services`, `user-timers`, `system-timers`, `projects` or `preferences`, which is about what is hidden or parked. `services` is all services, timers and Docker together, if there was no answer about any of them. Only `looked_at` has `docker`, because Docker that fails is a finding.
