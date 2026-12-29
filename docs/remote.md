# Bring a skill to another computer

You type on one computer, the **controller**. The skill goes to another one, the **target**, over your own SSH connection. The target checks and does the work itself, with the same steps and the same care as [`fleet apply`](apply.md) on one computer.

## Step by step

1. **[Pair the two computers](pairing.md)**, once. Offer the skills folder with `--product`.

2. **Say what goes there.** In `fleet.toml` on the controller, a profile of the target or of the product has to name the skill, and `fleet.lock` has to pin it. See [the configuration](configuration.md).

3. **Install it.** On the controller, in a terminal:

   ```sh
   fleet apply --target laptop --select skill:example/format-note
   ```

   Fleet asks the target for [a plan](plan.md), checks that it is what you asked for, and shows it. Read it and type `yes`. Only then are the files sent that the target does not have yet, and only those of this plan. At the end you see the outcome and the ID of the run.

   For an update, edit the skill, run `fleet config pin` and give the same command again. If everything is right already, Fleet says so and asks nothing.

4. **Look, or undo it.** The controller remembers which computer a run was for, so the ID is enough:

   ```sh
   fleet inspect 65e814b7
   fleet rollback 65e814b7
   ```

   `rollback` asks nothing.

To do all skills and all computers with one command and without a question, use [`fleet sync`](sync.md).

To look at a plan first and carry it out within 15 minutes, use two commands:

```sh
fleet plan --target laptop --select skill:example/format-note
fleet apply 65e814b7
```

Every command takes `--json`. The first form of `apply` also works for a target that is this computer.

## When the connection is lost

The approval is your `yes` to `apply`, or what Fleet sends by itself for `sync` and `rollback`.

Fleet says which of these it is:

- **"this command changed nothing on laptop"**: it broke off before your approval was sent. Solve the problem and give the same command again.
- **"… and does not tell what run 65e814b7… did before"** after that: you gave the ID of a run, and this command did nothing. An earlier one can have changed something. Only `fleet inspect` tells, once there is a connection again.
- **`outcome-unknown`, exit code 6**: your approval was on its way. The target finishes a run that it has started, also when nobody listens any more. So it can have succeeded, and nobody here can tell. Fleet does not try again by itself.

**Ctrl-C after your `yes`** is the same, but Fleet ends without a word. The change can still happen. The plan on your screen ends with the ID of the run, for `fleet inspect 65e814b7`. If it says `unknown-run`, the approval was never sent.

After `outcome-unknown`:

1. Wait until `ssh laptop` works again.
2. Ask what happened. The error has the exact command:

   ```sh
   fleet inspect 65e814b7
   ```

3. Do what fits the answer:

   | `fleet inspect` says | What to do |
   |---|---|
   | `committed` | Nothing. It has succeeded |
   | `abandoned`, `rolled-back`, `conflict` | It has ended without success, and the report says why. Solve that and make a new plan with `fleet apply --target …` |
   | there is no journal of this run | It has not begun. If your approval did arrive, it still can, until the plan expires 15 minutes after it was made. `fleet reconcile 65e814b7` takes the plan back, and then it never happens. Or carry it out: `fleet apply 65e814b7` asks you again. After those 15 minutes, make a new plan |
   | it is not finished | If Fleet is still busy there, look again a little later. If it was stopped halfway: `fleet reconcile 65e814b7`. That finishes the run or puts everything back |

None of these can make the change twice. A second `apply` or `reconcile` of a run that has ended changes nothing and gives the first outcome.

If the controller itself is gone, you can do the same on the target. The run is stored there under the same ID, and `fleet inspect` and `fleet reconcile` work there too.

## What is checked

| Check | Protects against |
|---|---|
| The controller compares the plan with your own configuration and lock file before you see it, or before it is carried out without a question: computer, owner, product, folder, skill, every package with every file, and what is to be done | A target that plans something else, or answers for another one |
| An approval is for exactly one plan, for that installation, and lasts at most 15 minutes by the clock of the target | An approval that is used for something else, and clocks that differ |
| The run is stored on the controller, and on its disk, before the approval leaves | A run that nobody here knows about |
| The target takes the folder from the pairing and not from the request, looks at everything again after the approval, and accepts only files that the plan names and that it does not have, each with its size and SHA-256 | A controller that asks for more than you approved |
| The controller sends a file only if it is in the plan and was compared with `fleet.lock` | A target that asks for other files of yours |
| For a rollback, the controller sends a file only if it belongs to a package that it planned to install on that target before | A target that says that there was more in the old version |

The program on the target never runs anything out of a package.

## What is stored

On the target it is the same as after [`fleet plan`](plan.md#what-is-stored) and `fleet apply` there. The controller keeps `sent/<run>.json`, with the plan and the way to that computer: the host, the program there and the SSH configuration. It also keeps a copy of every file that it sent under `objects/`. That is why a rollback does not need the sources any more. An `apply` of a plan that was only made does need them, because its files are copied when you carry it out. After a `no` those copies stay too.

If you change `ssh` or `fleet` of a target in the configuration, runs from before still use the old way. If that does not work any more, use `fleet inspect` on the target.

## When it does not work

What `fleet pair` and `fleet status` say about a connection is in [Pairing](pairing.md#when-it-does-not-work). For the commands on this page, Fleet gives up after 30 seconds without an answer to one question, or after two minutes if it has just sent a part of a file.

| Code | Exit code | What to do |
|---|---|---|
| `not-paired`, `wrong-target` | 4 | Pair again. Runs from before a new installation of Fleet on the target cannot be used after that |
| `invalid-message` | 3 | The target planned something else than you asked for, or said something that cannot be right. Is the same version of Fleet on both computers? |
| `missing-object` | 5 | A rollback needs a file that is on neither computer any more, or one that did not come from the controller |
| `damaged-plan` | 5 | The error names the file. See [Damaged files](recovery.md#damaged-files) |
| `not-permitted` | 4 | The target has the file by now, for example from another run at the same moment. Give the command again |
| `unsettled-run` | 6 | The message names a run on the target that has to be finished first, with `fleet reconcile` |
| `approval-required`, `not-approved` | 4 | `apply` needs a yes to exactly this plan: typed in a terminal, or [passed on](operations.md#pass-on-a-yes) |

The other codes are those of [`plan`](plan.md), [`apply`](apply.md#how-a-run-can-end) and [`rollback`](recovery.md#undo-a-run).

## What you cannot rely on

- **A plan leaves a file on the target**, `plans/<run>.json`, also if you then say no, and so does a [review of an undo](sync.md#a-review-of-an-undo). It does nothing by itself and expires after 15 minutes.
- **More than 30 seconds of silence after your approval is `outcome-unknown`**, also if the target is just slow. Ask with `fleet inspect`. Before the approval it is `not-reachable`, and nothing has changed.
- **A target that lies about its own state.** The controller sees that a plan or an answer does not fit. It cannot see whether the target really did what it says.
- **The same run at both ends.** The run is stored on both computers, so somebody at the target can carry it out too. If that is before the files have come, it ends as `abandoned`. Nothing has changed then, and you make a new plan.
- **Runs that somebody made on the target itself** are not known on the controller. If one is in the way, the message names it, and you finish it there.
