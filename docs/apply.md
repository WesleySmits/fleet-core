# Carry out a plan

```sh
fleet apply RUN [--yes CODE] [--json]
fleet apply --target desk --select skill:example/format-note [--product codex] [--config PATH] [--yes CODE] [--json]
fleet inspect RUN [--json]
```

`RUN` is the ID that [`fleet plan`](plan.md) gave, or at least the first four characters of it.

The second form makes the plan and carries it out in one go. A run for [another computer](remote.md) is carried out there. The commands find that computer by the ID of the run, and everything on this page holds for it too.

`apply` shows the plan, asks, and changes the links in the skills folder. `inspect` says what a run did according to its journal and what is there now. It only reads, and works for every stored plan, also one that has expired or was never carried out.

## Approval

A person has to type `yes` after the question. Any other answer, the end of the input and Ctrl-C at the question change nothing in a skills folder and carry nothing out. For a run on [another computer](remote.md), copies of the files can stay in the state folder here, under `objects/`, and the plan stays there. What was typed before the question does not count.

Ctrl-C after the `yes` stops Fleet without a word. A run on this computer can be left unfinished then, and one on another computer goes on. `fleet inspect RUN` tells, with the ID at the end of the plan.

Standard input and standard error both have to be a terminal. Otherwise Fleet shows the plan, changes nothing, and answers `approval-required` with a code. With [`--yes CODE`](operations.md#pass-on-a-yes) an agent then passes on the yes of a person to exactly that. With `--json` the question goes to standard error too, so that standard output stays one document. No option skips the question. To place what the configuration asks for without one, use [`fleet sync`](sync.md).

## What happens

1. Fleet locks its state folder and the skills folder, and checks everything in the plan again: the folder, every link that changes, every link that has to stay, their releases and the records of who made them. If anything is different, the run ends here.
2. It copies the new packages into its own state folder, checks every file and looks once more. It also tries on two links of its own whether the disk can exchange links safely.
3. It changes the links one by one, in the order of the plan. Each step is in the [journal](storage.md#runs) before it is taken.
4. It reads everything back, writes down who made the links, and only then says `committed`.

If a step fails, Fleet puts back what it did, in reverse. Old releases stay, so nothing has to be made again for that. To undo a run that succeeded, use [`fleet rollback`](recovery.md#undo-a-run).

**Fleet never overwrites or removes something it did not make.** The only exceptions are a link that you asked to [take over](sync.md#take-over-links-that-something-else-made), and a folder or file that [is exactly the same](sync.md#take-over-what-is-exactly-the-same): Fleet moves that to its state folder. A new link is only made where nothing is. An old link is first moved to a temporary name, `.fleet-<run>-<number>` in the same folder, and looked at there. If it turns out to be something else, it goes back.

## How a run can end

| Outcome | Meaning |
|---|---|
| `committed` | Every link is as planned, and was read back |
| `abandoned` | No link was changed. Something of yours may have taken the place of one just before its turn. It is still there, and the report names it |
| `rolled-back` | Every link that was changed was put back |
| `conflict` | Something was changed by somebody else during the run. That was left alone, and the rest was put back |
| `unknown` | A link could not be put back, for example because the folder became read-only. The run is not finished. Solve that, and then use [`fleet reconcile`](recovery.md) |

Everything but `committed` comes with a reason, and with the full paths of what was in the way or is not as before. A package that was changed is named by its folder in `releases/`.

If you save something in the place of a link at the very moment that it changes, Fleet puts it back. If you save there again before it is back, both versions are kept: one in its place and one under the temporary name. The report names both.

| Exit code | `fleet apply` |
|---|---|
| 0 | `committed`, now or at an earlier time |
| 1 | Fleet or the operating system failed before the run started |
| 2 | The command line is wrong |
| 3 | There is no such run (`unknown-run`) |
| 4 | Not approved, no terminal and no `--yes`, an expired plan, another owner or computer, or a folder that you may not change |
| 5 | The run ended without success, or another Fleet process is busy (`busy`) |
| 6 | The run stopped before it was finished, or it was carried out but the answer could not be printed, or [the connection was lost](remote.md#when-the-connection-is-lost) after the approval (all `outcome-unknown`). Or it or another run was unfinished already (`unsettled-run`) |

If the answer cannot be printed, for example because the disk is full, standard error says so and names the run. `fleet inspect RUN` then tells how it ended.

`inspect` gives 0 if the run ended or never started, and 6 if it is not finished. If it cannot look for temporary names, because the skills folder cannot be read, it says so and `temporary` is `null`.

**A second `apply` of the same run changes nothing.** It gives the outcome of the first time and says so.

## After an interruption

If Fleet is killed or the disk fails, the run stays unfinished. `inspect` then says how far it came and what every link leads to now. All links work: each is the old one or the new one. A temporary name can be left in the skills folder, and `inspect` names it.

**Look before you delete something with a temporary name.** Mostly it is a link of Fleet. But if you had put something of yours in the place of a link just before Fleet was killed, that is where it is now.

Until such a run is finished, Fleet makes no new plan and carries out no other one. [`fleet reconcile RUN`](recovery.md) finishes it or puts everything back.

## What you cannot rely on

- **All links at once.** Links change one after the other. A program that reads the skills folder in between can see a new skill next to an old one.
- **The last moment.** No system can remove a link only if it is still the expected one. Between looking at a temporary name and removing it is a moment without a step in between. Whoever puts something exactly there, under a name with the ID of the run, can lose it.
- **What comes after.** `committed` says what was there when Fleet looked. `inspect` looks again.
- **Paths after a move.** If somebody moves the skills folder during a run, Fleet puts back the links in the moved folder. The report names the old path.
- **Disks without a safe exchange.** On exFAT, FAT and HFS+, Fleet changes nothing and says `unsafe-storage`.
- **Loss of power.** Fleet waits for the disk after every step, but this is not tested.
