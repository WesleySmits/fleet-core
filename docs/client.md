# Build a program on Fleet

For programs that show or use what Fleet knows, such as a desktop app. Start `fleet` with `--json`, read one document, and look at its fields. Everything on this page is a promise, see [the contracts](contracts.md). [Examples of the documents](../tests/client) are part of the tests, so a change of an existing field does not go unnoticed.

## Commands

| Command | Document | How long |
|---|---|---|
| `fleet version --json` | `fleet.version` | At once |
| `fleet config check --json` | `fleet.config-check` | At once |
| `fleet status --all --json` | `fleet.overview`: what is stored about all computers | At once, without a connection |
| `fleet status --all --refresh --json` | `fleet.overview`, after measuring all of them | At least a second, at most 5 |
| `fleet status --refresh --json` | [`fleet.status`](status.md#json), after measuring only this computer. Works without a configuration, and `--all` does not | About a second |
| `fleet status --target ID --refresh --json` | [`fleet.status`](status.md#json), after measuring one | At least a second, at most 5 |
| `fleet attention --json`, with `--all` or with `--target ID` | [`fleet.attention`](attention.md#in-json): what needs a person, the most severe first, and what is not known. The rules are in Fleet, so a client needs none. It never measures or scans, so do that yourself now and then. Exit codes 10 and 11 [are no errors](attention.md#exit-codes). A Fleet before 0.5.0 does not know this command and answers with the error `usage`. The other computers can have an older one | A few seconds, at most about a minute. All computers are asked at the same time |
| `fleet status --history --json`, or with `--target ID` | [`fleet.status-history`](status.md#json): averages, moments and the last hour of one computer, as they are stored | At once, without a connection |
| `fleet monitor --json` | [`fleet.monitor`](monitor.md#json): whether this computer is measured by itself. A Fleet before 0.5.0 does not know this command and answers with the error `usage` | At once |
| `fleet monitor start --json`, `fleet monitor stop --json` | [`fleet.monitor`](monitor.md#json) after the change | Mostly within a second. Each question to the system ends after 10 seconds, and there are several. It also waits for another start or stop |
| `fleet computer --json`, or with `--target ID` | [`fleet.computer`](computer.md) | At once. With `--target` at most a minute |
| `fleet processes --json`, or with `--target ID` | [`fleet.processes`](processes.md) | At once, on Linux after half a second. With `--target` at most a minute |
| `fleet services --json`, or with `--target ID` | [`fleet.services`](services.md#services-in-json) | A few seconds. If Docker does not answer, at most half a minute |
| `fleet snapshots --json`, or with `--target ID` | [`fleet.snapshots`](snapshots.md) | Mostly within a second, at most 25. With `--target` at most a minute |
| `fleet tools --json`, or with `--target ID` | [`fleet.tools`](tools.md#json). Needs a configuration with tools | A second, at most half a minute. With `--target` at most a minute |
| `fleet tools update --dry-run --json`, also with names or `--target ID` | [`fleet.proposal`](tools.md#update-in-json). To really do it, run it without `--dry-run`: the first time that only gives a list on standard error, with a code. Show a person that list, and [pass on their yes](operations.md#pass-on-a-yes) to it | A few seconds for each tool, without a limit |
| `fleet services stop NAME...`, `fleet tools update NAME...`, `fleet worktrees remove ID...`, `fleet worktrees save ID`, `fleet worktrees restore BACKUP`, `fleet disk clean PATH...`, `fleet snapshots delete UUID...` or `fleet snapshots free SIZE`, each with `--review --json`, also with `--target ID` | [`fleet.operation-review`](operations.md#in-one-document): the plan, with the question for a person and the code of their yes. To do it, give the same command with `--yes CODE` instead of `--review` | As long as with `--dry-run` |
| `fleet services stop NAME... --json`, or with `--target ID` | [`fleet.operation-report`](services.md#json), or `fleet.proposal` if nothing was done | As long as the containers need |
| `fleet inventory --target ID --json` | [`fleet.inventory`](inventory.md#in-json): for each skill and instruction file, whether it is there as the configuration says | About a second. For another computer at most a minute |
| `fleet inventory diff PRODUCT OWNER/NAME --target ID --json` | [`fleet.inventory-diff`](inventory.md#what-changes-in-the-files): the texts that the next `fleet sync` changes | The same |
| `fleet sync --only TARGET/PRODUCT/OWNER/NAME... --review --json` | [`fleet.sync-review`](sync.md#a-review): what this would change, with the question for a person and the code of their yes. To do it, give the same command with `--yes CODE` instead of `--review`; that gives [`fleet.sync`](sync.md#for-programs) | Seconds. With another computer at most a minute. To do it can take longer |
| `fleet syncs --json` | [`fleet.syncs`](sync.md#earlier-syncs): the last syncs, with the ID that `fleet rollback` needs. Each run can have `undo`: what became of undoing it. A Fleet before 0.5.0 leaves that out | At once |
| `fleet rollback ID --review --json` | [`fleet.rollback-review`](sync.md#a-review-of-an-undo): what an undo would do now to each run, with the question for a person and the code for `--yes`. It changes nothing. A Fleet before 0.5.0 answers with the error `usage` | At once for this computer. Another one gets 30 seconds to connect and 30 for each answer |
| `fleet rollback ID --yes CODE --json` | [`fleet.sync`](sync.md#for-programs), or for one run a `fleet.run-report`, after undoing exactly what that review showed. If that one run cannot be undone after all, it is a [`fleet.plan-answer`](contracts.md). Without `--yes` it asks nothing and undoes all that it can | As long as a sync |
| `fleet operations --json` | [`fleet.operations`](operations.md#find-those-that-did-not-end-well): the operations of which nobody here knows how they ended, with the ID that `fleet reconcile ID --json` needs. A Fleet before 0.5.0 does not know this command and answers with the error `usage` | At once, without a connection |
| `fleet share --review --json` | [`fleet.share-review`](share.md#for-programs): the skills and texts here that can be shared, with the question and the code. To do it, give the same command with `--yes CODE` instead of `--review` | Seconds |
| `fleet projects --json`, or with `--target ID` | [`fleet.projects`](projects.md): what is stored about the Git projects. Says [what Fleet did since](operations.md#lists-from-before-an-operation) | At once. With `--target` at most a minute |
| `fleet projects --refresh --json`, or with `--target ID` | [`fleet.projects`](projects.md), after looking | Seconds to minutes, without a limit |
| `fleet projects park PROJECT... --json`, and [the others like it](projects.md#choose-what-you-see) | [`fleet.projects-changed`](projects.md#json). It changes only what is stored here. Give the ID, because a name can be double | At once. With `--target` at most a minute, and `undo` at once |
| `fleet disk --json`, or with `--target ID` | [`fleet.disk`](disk.md) with the last scan. Says [what Fleet did since](operations.md#lists-from-before-an-operation) | At once. With `--target` at most a minute |
| `fleet disk --refresh --json`, or with `--target ID` | [`fleet.disk`](disk.md), after scanning | Minutes, without a limit |
| `fleet snapshots delete UUID... --json` or `fleet snapshots free SIZE --json`, also with `--target ID` | [`fleet.proposal`](snapshots.md#the-answer-as-json). With `--dry-run` it only looks. Without it, the first time only gives a list on standard error, with a code. Show a person that list, and [pass on their yes](operations.md#pass-on-a-yes) to it | Mostly within a second, at most 25. With `--target` at most a minute |
| `fleet worktrees --json`, or with `--target ID` | [`fleet.worktrees`](worktrees.md): what is stored about old worktrees. Do not remove one because of it, but with `fleet worktrees remove`. Says [what Fleet did since](operations.md#lists-from-before-an-operation) | At once. With `--target` at most a minute |
| `fleet worktrees changes ID --json`, or with `--target ID` | [`fleet.worktree-changes`](worktrees.md#what-is-in-no-commit): what one worktree has that no commit has | Seconds, or minutes for a large one |
| `fleet worktrees saved --json`, or with `--target ID` | [`fleet.backups`](worktrees.md#the-backups): the backups of such changes | At once. With `--target` at most a minute |
| `fleet worktrees save ID --json` or `fleet worktrees restore BACKUP --json`, also with `--dry-run` and `--target ID` | [`fleet.operation-report`](worktrees.md#move-them-to-a-backup), or `fleet.proposal` with `--dry-run`. This needs no `yes`, but a code of `--review` is checked | Seconds, or minutes for a large one |
| `fleet worktrees --refresh --json`, also with `--pull-requests` and `--target ID` | [`fleet.worktrees`](worktrees.md), after looking | Minutes, without a limit |
| `fleet worktrees remove ID... --dry-run --json`, also with `--merged-pull-request`, `--closed-pull-request` or `--integrated-pull-request`, and `--target ID` | [`fleet.proposal`](worktrees.md#remove-one). To really do it, run it without `--dry-run`: the first time that only gives a list on standard error, with a code. Show a person that list, and [pass on their yes](operations.md#pass-on-a-yes) to it | Seconds to minutes, without a limit |
| `fleet disk clean PATH... --dry-run --json`, or with `--target ID` | [`fleet.proposal`](disk.md#delete-some-of-it). To really do it, run it without `--dry-run`: the first time that only gives a list on standard error, with a code. Show a person that list, and [pass on their yes](operations.md#pass-on-a-yes) to it | Seconds to minutes, without a limit |

The 5 seconds are for one call. With many computers, a second call at the same time can already make both take longer, because all answers wait for the same disk. [An example](limits.md#what-it-does-not-say). More than about ten computers behind one host need [a setting there](status.md#all-computers-at-once).

The configuration comes from `--config PATH`, or else from `FLEET_CONFIG` or [the usual place](configuration.md). None of these commands asks a question or reads its input.

An app that was not started from a terminal can lack variables that Fleet needs. Pass on:

- `HOME`, always.
- `FLEET_HOME`, `FLEET_CONFIG` and `XDG_STATE_HOME` if they are set. Without them the app can show another state than the command line does.
- `SSH_AUTH_SOCK` if the keys are in an agent, and `PATH` if the SSH configuration has a `ProxyCommand`.

## Read the answer

There is exactly one document on standard output, also after an error. In this order:

1. **`schema`** says what you got. Instead of the document in the table it can be:
   - `fleet.config-check` with exit code 3: there is no configuration, or it is wrong. `problems` says what, with a `code` for each. If a file does not exist, that is `missing-file`, and `problems[].file` says which: `config` or `lock`.
   - `fleet.error`: the command failed as a whole. It has a `code`. If the command was one that changes something, `action` says [whether it began and whether it can be repeated](contracts.md#did-it-begin-and-can-it-be-repeated). Do not derive that from the code. Only offer to do it again if `action.can_repeat` is `true`.
2. **`version.major`** has to be one that you know for this schema. If not, stop and say so.
3. **Ignore fields that you do not know.** They can be new.
4. **Treat an unknown error code as an error**, and show its `message`. Never read anything out of a `message` or out of the output without `--json`: those are for people and can change.

No document at all means that Fleet was stopped or could not start.

| Exit code | With `status` |
|---|---|
| 0 | Without `--refresh`: this is what is stored. With `--refresh`: everything was measured now |
| 1 | With `--refresh`: at least one value was not measured now. The document is complete and says which. With a `fleet.error` document: Fleet or the system failed |
| 2 to 6 | See [the table of all commands](contracts.md#errors) |

## Show a computer

`computers` in `fleet.overview` has this computer first (`is_here`), and then all others by name. `target` is the name, or `null` if the configuration has none for this computer. Look at `error` first, and then at `cpu`, `memory` and `disk` one by one, because each can have its own story.

| What you see | What it means |
|---|---|
| `is_current` is `true` | The value says how the computer is now |
| `last_good` and `failure` are `null`, and so is `error` | Never measured |
| `last_good` is there, `is_current` is `false`, `failure` is `null` | The last measurement went well, but was too long ago. If `age_ms` is `null`, the clock was set back and nobody knows how long |
| `failure` is not `null` | It was asked, and the last attempt failed at `failed_at_ms`. `last_good` is the value from before, or `null` if there never was one. If only one or two of the three have this, the others were measured |
| `error` is not `null` | It could not be asked, or what is stored about it cannot be used. The values from before are still there if Fleet can read them |
| `lost` is not `null` | The values from before were damaged and are gone. Only said once, by the refresh that replaced them |

**Use `is_current`, not a rule of your own.** It is `true` only if there is a value, the last attempt went well, and the value is known to be at most 30 seconds old at `now_ms`. If you keep a document on the screen for longer, ask again. Show an `error` beside it: a value from a moment ago can still be current while the computer can no longer be asked. `fleet.status` does not have this field: right after a `--refresh`, a value without a `failure` is the current one.

### Why an attempt failed

`failure.error.code` says it. A computer that is off has the same one at all three values:

- `not-reachable`: it is off, or there was no connection or no answer in time.
- `not-paired`: it answered, but does not know this computer any more. [Pair again](pairing.md).
- Any other: show the `message`.

### Why there is an error

`is_local` says whether the configuration has the computer with `transport = "local"`. It is `false` for this computer if it has no name there.

- **`is_local` without `is_here`**: the configuration calls it local, but it is another computer, or Fleet cannot tell. It is never measured here. The code is mostly `wrong-target`. If the file that says who this computer is cannot be used, the code tells that, and this computer is in the list without a name.
- **After `--refresh`, not `is_local`**: `not-paired` means [pair with it](pairing.md) first. `wrong-target`, `foreign-owner` and `not-permitted` mean that the configuration changed since, so pair again. `busy` means that somebody paired again at this moment, so ask again.
- **Any other**: a refresh replaces stored values that are damaged. If the error is still there after one refresh, a person has to look, and the `message` says where. Do not refresh again and again for it.

Without `--refresh` nobody looks at the pairing, so a computer that was never paired is just never measured.

### Times and numbers

- `now_ms` and all other times come from the clock of this computer, also for values of others.
- `cpu` is in steps of 0.01%, so 10000 is all of it. `memory` and `disk` are in bytes.

## Show what is on a computer

`fleet computer`, `fleet disk` and other commands that [look at a computer](readers.md) print a document with `now_ms` and one or more sources. Every source looks the same:

| `state` | `data` | What it means |
|---|---|---|
| `complete` | there | This is all. An empty list means that there is nothing |
| `partial` | there | What you see is right, but something is missing. `problems` says what |
| `absent` | `null` | This computer does not have it, such as Docker |
| `failed` | `null` | Nobody knows. Never show this as an empty list |

The exit code is 1 if a source is `failed`, and the document still has the others. `problems[].error.code` can be used, and `problems[].count` says how often it happened. **`now_ms` and all times in these documents come from the clock of the computer that was asked.** Calculate an age with the `now_ms` of the same document.

A source that is not in the document at all, such as [`timers`](services.md#services-in-json) of a Mac, says nothing. Do not show it as empty either.

[`state.conflicted_files`](projects.md#json) of a checkout is like that too: if it is not there while `conflicted` is not 0, an older Fleet looked and nobody knows the names. There can be more files with a conflict than names, so show the number as well.

If the whole computer gave no answer, you get a `fleet.error`, such as `not-reachable`, and nothing of an earlier answer.

## Show the last day

Each computer in `fleet.overview` also has a `history`: [96 steps of 15 minutes](status.md#json) with the highest value in each. It only has values from moments at which somebody or something ran a `--refresh`, so an app that wants a full line has to ask regularly. For each step and each of `cpu`, `memory` and `disk`:

| Value | `failed` | What it means |
|---|---|---|
| a number | `false` | The highest that was measured |
| a number | `true` | The same, but at least one attempt in this step did not measure everything |
| `null` | `false` | Nobody measured |
| `null` | `true` | Somebody tried and got no value |

`history_error` says what is wrong with the history, and nothing about the values. It has no influence on the exit code:

| `history` | `history_error` | Meaning |
|---|---|---|
| a day | `null` | All is well. Only if there is an `error`, the history can lack this measurement, also when the value is shown |
| a day | an error | It is shown, but it was damaged and starts again, or it did not get this measurement or can still lose it. Or [what the computer measured itself](status.md#what-another-computer-measured-itself) could not be stored safely. Or that is so for [the averages](#show-averages-peaks-and-the-last-hour) and the day itself is right. The message says which |
| `null` | an error | It cannot be used |
| `null` | `null` | Nothing can be told about this computer, and `error` says why |

If a computer is `null` at both, draw nothing. A step starts at `start_ms` plus its number times `step_ms`. Do not count on 96 steps or on 15 minutes: use `step_ms` and the length of the lists.

## Show averages, peaks and the last hour

`fleet status --history --json`, or with `--target ID`, gives a `fleet.status-history` document for one computer. Ask for each computer that you show in detail: for all of them together it would not fit in one document. It measures nothing, so ask again after a `--refresh`. Use the form without `--target` for the computer that has `is_here`.

`day` and `hour` are both a list of steps, of 15 minutes and of a minute. Take `start_ms`, `step_ms` and the length of the lists from the document.

- **Average over a period:** add up `sum` of all steps in it and divide by `count` of all steps in it, added up. If that is 0, the average is unknown. Do not take the average of averages, and do not show `highest` instead. Say that it is of the measurements and not of the time.
- **Peak over a period:** the largest `highest`, with its `highest_at_ms`. If that is `null` while there is a `highest`, only the step is known. That can also be so for a moment while a `--refresh` stores its result.
- **Gaps:** `highest` and `failed` together say the same as [in the table above](#show-the-last-day). But an empty minute in `hour` only means that no measurement is known. Before `since_ms`, or everywhere if that is `null`, Fleet kept no minutes yet. After it, an older Fleet can have measured too, or a refresh can have been interrupted. Then only `day` has the value.
- **A step with a `highest` and a `count` of 0** was measured by an older Fleet or came too late to count, or the clock was set back. A period with such a step has an average of only the other measurements.

**What the other computer measured itself** is already in `day` and `hour`, and in the `history` of `fleet.overview`. [`from_there`](status.md#what-another-computer-measured-itself) says how recent that part is. A Fleet before 0.5.0 leaves the field out: then only what was measured from here is there. **A gap after `read_ms` can still be filled later**, with or without an `error`, so do not say that nobody measured then. Neither for one that ended less than two minutes before it: the two clocks can be a minute apart, and an answer takes a few seconds. That is also so while the computer cannot be reached: the reason is then with the measurement, and `error` can be `null`.

**Why there is a gap** is in `failures`, in `from_there.failures` and in `slept`. [Status](status.md#why-values-are-missing) says how Fleet knows. For one of the three values in one step:

| In the document | What to say |
|---|---|
| a `highest`, and a failure in this step that lacks this value | Measured, although not every attempt succeeded, and why |
| a `highest`, and only failures that lack other values | Measured. `failed` is `true` here too, because it is about all three |
| no `highest`, and a failure that lacks this value | Not measured, and why: from here, or on the computer itself if it is in `from_there` |
| no `highest`, no failure, and the step is between `from_ms` and `until_ms` of a `slept` | Not measured. The computer slept `slept_ms` of the time between those two. Say that it slept in the whole step only if there is no room for anything else |
| none of these | As under gaps above. If `failed` is `true`, nobody knows why |

A `failure` at a value in `fleet.overview` is only about the newest attempt, and goes with the next success.

If this gives a `fleet.error`, `fleet.overview` can still have the values and the day. With `unsupported-version`, a newer Fleet made the file. For what is damaged, one refresh starts it again.

## Ask again

- **Fleet sends no notifications.** Ask as often as you want to know. It measures this computer by itself only after [`fleet monitor start`](monitor.md), so an app does not have to stay open for the history.
- **Calls may overlap**, also with those of other programs and of a person. The newest measurement wins.
- **Show what works before the rest.** Every answer is stored as soon as it is there. While `--refresh` still waits for a computer that is off, `fleet status --all --json` in another process already has the new values of the others.
- If you stop a `--refresh` halfway, what was stored stays. `ssh` can then stay for about a minute with a computer that is silent.
