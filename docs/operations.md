# Operations

An operation changes something on a computer that is not a skill, such as stopping a container. This page has the rules for all of them. These are the kinds: [stopping a Docker container](services.md#stop-a-docker-container), [removing snapshots of a Mac](snapshots.md#remove-snapshots), [deleting a folder that can be made again](disk.md#delete-some-of-it), [removing a worktree](worktrees.md#remove-one), [moving the changes in a worktree to a backup](worktrees.md#move-them-to-a-backup), [putting them back](worktrees.md#put-a-backup-back), and [installing and updating development tools](tools.md#update-them). Skills keep [their own way](plan.md), because a skill can always be put back as a whole. What an operation did can often not be put back.

## What Fleet always does

1. **Plan.** You name what you want. The computer that it is about looks up exactly what that is there, and stores it as a plan. Nothing changes yet. What cannot be done, or not safely, is refused with a reason. Then nothing at all happens, except with [tools](tools.md#update-them): there the rest goes on.
2. **Allow.** The approval is for that one plan, by its digest. Both the plan and the approval last at most 15 minutes.
3. **Look again.** Directly before each step Fleet checks that it is still the same thing. If not, that step is `blocked` and nothing happens to it.
4. **Write down, then do.** The step is in the journal before it is taken.
5. **Read back.** Afterwards Fleet looks what is there. Only that decides whether the step is `done`, not what a program said about it.

## Can it be undone

Every plan says it as `recovery`, in one of three words:

| Word | Meaning | What you have to do |
|---|---|---|
| `reversible` | Fleet can put it back exactly | Give the command |
| `compensable` | It can be made good in another way, such as starting a container again | Give the command, which names exactly what it is about |
| `irreversible` | It is gone | See exactly what it is, with the words that it cannot be undone, and say yes to it: type `yes`, or let your agent [pass it on](#pass-on-a-yes) |

An operation is as final as its worst step. With `--dry-run` you see the plan, and nothing happens.

## Pass on a yes

An agent has no terminal, so it cannot type `yes`. It can pass on yours, for exactly the list that you saw. This goes for every command that asks for a `yes`, also [`fleet apply`](apply.md#approval), except `fleet pair offer`.

1. It gives the command. Fleet shows the list on standard error, changes nothing and ends with `approval-required`. The message has a code, such as `--yes 1a2b3c4d`.
2. It shows you the list, and asks.
3. Only if you say yes, it gives the same command again with that code. Fleet then does it without another question, and shows what was approved.

- **The code is of the list and of all that is behind it.** It is the start of a SHA-256 of what was shown, of what the question says that Fleet does, and of the whole plan. That has more than fits on a screen: which files there are in a folder or worktree and when each one changed, the whole commit, the ID of a container, and every file of a skill. If any of it is different by then, Fleet changes nothing. It shows the new list and ends with `not-approved` and a new code. That list needs a new yes. An old one never counts.
- **It is for one computer.** The list says which one. The code goes with the ID of the installation of Fleet there, so it is worth nothing on a computer that gets the same name later. On a computer that has no such ID yet, a code lasts until that computer starts again.
- **What changes by itself does not matter:** the ID and time of a plan, how long ago something was, how many bytes a folder or worktree that goes takes or gives back, how many snapshots hold on to it, that Homebrew's list of versions is old, on which branch or commit a worktree is that gets a backup back, and the words of the reason why something is not possible. In a terminal Fleet also stops if less becomes free than it said, or if a new snapshot holds on to it. With a code it shows the new numbers and goes on.
- **A code is always checked,** also for something that needs no yes. It cannot go together with `--dry-run`. If by then nothing is left to do, or Fleet refuses it, you get the reason of that and nothing changes.
- **It is not a secret, and proves nothing.** Whoever can give the command gets the code too. It keeps an honest agent from passing on a yes to something else than you saw. It does not hold back a program that does not ask you.
- **All other checks stay the same,** also those on another computer.

### In one document

With `--review --json` every command for an operation gives the list and the code in one `fleet.operation-review` document, also with `--target ID`: `services stop`, `tools update`, `worktrees remove`, `worktrees save`, `worktrees restore`, `disk clean`, `snapshots delete` and `snapshots free`. It cannot go together with `--dry-run` or `--yes`. Like `--dry-run` it changes nothing, and only leaves a plan in [the state folder](storage.md) that Fleet removes by itself. It also gives a question if the change can be put back or made good again, and needs no yes.

| Field | Meaning |
|---|---|
| `proposal` | The same as in `fleet.proposal`: `operation` and `refused` |
| `question` | The list for the person who decides, with the computer and what cannot be done |
| `approval_code` | For `--yes`, only after that person said yes to exactly this `question` |

`question` and `approval_code` are both `null` if nothing can be done. The exit code is 0, or that of the first thing in `refused`: look at the document, because the rest can still be possible.

Then give the same command with `--yes CODE` instead of `--review`. The answer is a `fleet.operation-report`. Without a code `worktrees save`, `worktrees restore` and mostly `services stop` do what you name at once, so a program that asks a person has to give it. If the connection to Fleet is lost before that answer, look what became of it before you try again.

## The steps

Each step stands alone. If one is blocked or fails, the others go on.

| State | Meaning |
|---|---|
| `waiting` | Not begun. If the operation has ended, it never will |
| `started` | It is going on, or Fleet was stopped during it |
| `done` | It was read back. Only of [letting macOS choose](snapshots.md#let-macos-choose-free) it means that macOS ended it without an error and the list could be read afterwards, or that none of the planned snapshots was there any more, however it ended |
| `already` | It was so already, and nothing was done |
| `blocked` | It is not what was planned any more, or nobody could tell, so nothing was done |
| `failed` | It was tried, and it is not done, or only in part. `fleet reconcile` still finds out if it was done later than anybody expected. It cannot tell who did it, so a container that somebody stopped by hand in the meantime is `done` too |
| `unknown` | It was tried, and nobody can tell yet. It cannot be looked up now, or something else, such as Docker, can still be doing it |

The whole is `not-started`, `unfinished`, `done`, `partly`, `not-done` or `unknown`. `not-done` means that no step is `done`. One that is `failed` can have done a part: of a folder or a worktree, files can be gone. Its error says so.

A `fleet.operation-report` has `can_be_partial` for that, with `true` or `false` for each step of `course`, in the same order:

- `true` means that a part of the step can be done and the rest not. That is so after a `failed` step of `disk clean`, `worktrees remove`, `worktrees save`, `worktrees restore` or `tools update`. The error and `said` tell more, such as how much a save has in the backup. A `failed` step of `snapshots free` only has it if a snapshot is gone. While such a step is `started` or `unknown` it is always `true`: nobody can tell yet. It is also `true` after a `tools update` that is `done`, but with something in `said`: the tool itself is there, and those words can say that another formula of the plan did not change.
- `false` means that this step did all of it or nothing. The state says which, except for a container or a snapshot that is `started` or `unknown`: then it is one of the two. `snapshots free` that is `done` has it too, but there it says nothing about how much space came free, and nothing about how macOS ended: `done` has the two meanings of the table above. `gone` has the planned snapshots that were not there any more when Fleet looked. For a `tools update` that is `done` it goes by what the Fleet that did it told: it saw nothing of the plan that did not change. One from before 0.5.0 does not tell if it could not look at the other formulae, and then nothing in the report shows that. So whoever needs to know that all of that plan is there asks Homebrew.

It is left out if there is no `course`, and by a Fleet from before version 1.1 of this document. Then only the state and the error say something.

## Lists from before an operation

The lists of [`fleet worktrees`](worktrees.md), [`fleet disk`](disk.md) and [`fleet projects`](projects.md) are from the last time that somebody looked. When Fleet shows one, it reads in the journals on the same computer what it did there after that. It does not look again, and changes nothing in what it stored: the time of the list and all sizes stay those of the last look.

An entry that is not as it was any more has `since_scan`, with a `state`, `at_ms` and the `run` that did it:

| State | Meaning |
|---|---|
| `gone` | Fleet removed it, or found that it was gone. There is nothing at that path now either. `at_ms` is when Fleet found out, which can be later, such as with `fleet reconcile` |
| `changed` | Something in it or around it is not as it was. A backup was made or put back, or a folder in it is gone. Or Fleet removed it, and something is at that path again. What the list says about it, such as the size, is from before |
| `unknown` | A step on it is going on, was stopped halfway, `failed` or is `unknown`. It can be there, be gone, or be there in part |

A step that is `blocked` or `waiting` did nothing, so it is not in the list. After a crash an entry is `unknown` until `fleet reconcile`, or the next operation, finds out how the step ended. Then the list says it too.

A path is only compared by its name. A Mac shows the same files below `/` and below `/System/Volumes/Data`, and Fleet knows that these are the same.

The list as a whole has `changes_since_scan`:

| Field | Meaning |
|---|---|
| `is_changed` | Whether something in the list is not as it was, or can be otherwise. Then every total and number in it is from before that, and Fleet does not calculate a new one |
| `error` | Why some journals could not be read, and otherwise `null`. Then more can have changed than the list says, so take nothing in it for as it was. The exit code stays 0 |

**If `changes_since_scan` is not there, the list says nothing about this.** That is so if a Fleet from before 0.5.0 answered, also on a paired computer. It is not the same as `is_changed: false`.

A look that began before a step ended does not count as newer, because it can have seen the folder before it went. So right after a `--refresh` there can be an entry with `since_scan` too. A look that began after the step has none.

It is only about what Fleet did with folders and worktrees. What you or another program did after the look is not in it, and neither is what `fleet tools update`, `fleet snapshots delete` and `fleet snapshots free` did. So the number of `snapshots` of `fleet disk` stays that of the scan, also if `is_changed` is `false`.

## If Fleet is stopped halfway

Fleet never does a step again by itself, and does not go on with the steps that were still to come. The next operation looks what became of the step that was going on, writes that down and ends the operation. `fleet reconcile RUN` does the same for one operation, and also looks again at steps that are `unknown` or `failed`. To do the rest, give the command again. That makes a new plan of what is there then.

`fleet reconcile` for a plan that nobody carried out takes it back. An approval that was still on its way then does nothing. Its steps are `blocked`, with the code `withdrawn`.

If the journal of the last operation cannot be read, that does not hold up the next one: no step builds on another, and each looks at what is there first. But the next one says so, with the ID, in `unsettled`. `fleet reconcile RUN` keeps saying what is wrong with it. The files are never repaired or removed.

One operation at a time goes on on each computer. Another one gets `busy`.

### Find those that did not end well

```
fleet operations [--json]
```

This shows every operation that began on this computer, or was sent from here to another one, and of which nobody here knows how it ended. Use it if you lost the ID, because Fleet itself or the connection was gone before the answer. It reads what is stored on this computer, asks no other one, changes nothing and does not wait for an operation that goes on. The exit code is 0, also if the list has something.

A plan that was only made and did not begin here is not in it. One that was sent to another computer is, also if it never arrived there: this computer cannot know that.

One of which the end is written down here is not in it either, also if the program that asked for it never got that answer. So a program that lost an answer first makes sure that the `fleet` it started has ended, because until then it can still begin. Then it reads this list. If the operation is not in it, it did not begin or its end is known: look what is there now, as after any change. That only holds if `omitted` is 0 and none is `unreadable` without `steps`, because that can be the one. If you look for it by what it does, `omitted_steps` has to be 0 too. One that a Fleet from before 0.5.0 sent can also be in `older`.

Then give `fleet reconcile RUN` with an ID from the list. It does nothing again. Once it knows how the operation ended, that one is no longer in the list. If it answers `busy`, an operation still goes on there, so ask again later.

With `--json` it gives `fleet.operations`: `now_ms`, `operations`, `older`, and `omitted`, how many of both do not fit in the document. That needs thousands of them, because steps are left out first. The newest of the `operations` is first. Each has:

| Field | Meaning |
|---|---|
| `run` | What `fleet reconcile` needs |
| `target` | The other computer that it is about, or `null` for this one. Also `null` if it is `unreadable` and nothing can tell which one |
| `state` | See below |
| `at_ms` | When it began, or was sent, by the clock of this computer. `null` if nobody can tell |
| `steps` | What it was going to do: the `task`, as in a plan, and its `state` as in [the steps](#the-steps). Each `state` is `null` for another computer, because the journal is there. The list is empty if the plan or the journal cannot be read |
| `omitted_steps` | How many more steps there are that do not fit in the document |
| `error` | Why what is stored about it cannot be used, or `null` |

| State | Meaning |
|---|---|
| `unfinished` | It was stopped halfway, or it still goes on |
| `unknown` | It ended, and of at least one step nobody could tell what it did |
| `no-answer` | It was sent to the other computer, and this one did not hear how it ended |
| `unreadable` | What is stored about it is damaged. See [Recovery](recovery.md#damaged-files) |

`older` has only IDs. A Fleet from before 0.5.0 sent those to another computer and did not write down what it heard, so most of them ended well. `fleet reconcile RUN` asks, and writes it down.

If nothing of an operation is left on the other computer, `fleet reconcile RUN` answers `outcome-unknown`, and the operation stays in the list. Fleet there removes [a plan that nobody carried out](#what-you-cannot-rely-on), but somebody can also have moved the files of one that did begin away. It cannot begin any more. Look there yourself, at what is in `steps`, and then move its file in `operations/sent` on this computer away. For one in `older`, that file says what it was going to do.

If only the journal is gone there, Fleet there takes it for one that never began. `fleet reconcile RUN` then answers `outcome-unknown` too if this computer already heard that it did begin.

## What you cannot rely on

- **`fleet operations` only knows what is stored here.** What another computer started on this one is in the list too, because its journal is here, but not who asked for it. What another computer started on a third one is only known on those two. After you removed the pairing, or paired with another installation of Fleet, `fleet reconcile` refuses the operations of the old one, and they stay in the list until you move their files in `operations/sent` away.
- **Between the last look and the step there is a moment.** Each kind of operation says how small it is and what Fleet does against it.
- **An approval is no wall against programs of the same user.** They can do the same as you without Fleet.
- **Plans that were not carried out disappear** after half an hour, at the next plan. Journals stay.
