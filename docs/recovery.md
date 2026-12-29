# Finish or undo a run

```sh
fleet reconcile RUN [--json]
fleet rollback RUN [--json]
```

`reconcile` settles a run that [`fleet apply`](apply.md) could not finish. `rollback` puts back what a finished run changed, or [everything that one `fleet sync` changed](sync.md#undo-it). `RUN` is the ID of the run, or the start of it: at least four characters for `reconcile`, and eight for `rollback`, because that asks nothing. If the run was for [another computer](remote.md), the work is done there.

## After an interruption

If Fleet was killed, or a run ended as `unknown`, every other command that changes something says `unsettled-run` and names the run. Then:

```sh
fleet reconcile 65e814b7
```

It needs no approval and no terminal, because it makes no new change. An expired plan is no problem either. It finds out how far the run came, and then does one of two things:

- **All links were changed:** it checks them, writes down who made them and says `committed`.
- **Anything else:** it puts back what was changed, in reverse. The reason is `interrupted`.

To find out about a step that was announced and not confirmed, it looks at the place of the link and at the temporary name `.fleet-<run>-<number>`. It removes a temporary name only if it holds a link of this run. Something of yours that got caught there goes back to its own place if that is possible. Otherwise it stays, and the report names it.

A plan that nobody carried out is taken back: it ends as `abandoned` with the reason `withdrawn`, and can never be carried out any more.

The answer is the same report as that of `fleet inspect`. The [outcomes](apply.md#how-a-run-can-end) are the same as well.

| Exit code | `fleet reconcile` |
|---|---|
| 0 | The run has ended as `committed`, `rolled-back` or `abandoned`, now or at an earlier time |
| 1, 2, 3 | As with [`apply`](apply.md#how-a-run-can-end) |
| 5 | The run has ended as `conflict`: something of somebody else is in the way, and was left alone. Or Fleet may still be busy with it (`busy`), or [a file of Fleet is damaged](#damaged-files) (`damaged-journal`, `damaged-plan`) |
| 6 | The run is still not finished. The text says why. Solve that and run the same command again. Or another run has to be finished first (`unsettled-run`) |

You can run it as often as you like, also after it was killed itself. A run that has ended is only shown.

**If the skills folder is not there,** nothing changes and the run stays open. Connect the disk that it is on. If the folder is gone for good, make an empty one in the same place. Then run `reconcile` again. It takes the folder that is at that path now, also if it was put back from a backup. If the real folder comes back later, it can still hold links and a temporary name of that run, and `fleet plan` can refuse because of them.

## Undo a run

```sh
fleet rollback 65e814b7
```

This makes a new plan that puts back every link as it was before that run, and carries it out at once. It asks nothing and needs no terminal, and it says what it did. The rollback is a run of its own: `inspect` and `reconcile` work for it, and it can be rolled back too.

With `--review` it only shows what it would do. An agent or a program can [pass on a yes](operations.md#pass-on-a-yes) to that with `--yes CODE`. [A review of an undo](sync.md#a-review-of-an-undo) says how.

Fleet refuses all of it, with every reason, if one thing is not as the run left it:

| Code | Meaning |
|---|---|
| `outdated-plan` | A link is gone, or a later run changed it. The text names the run that has to be rolled back first |
| `not-managed` | Something else is in the place of a link |
| `modified-release` | A file of the new or the old version was edited. The error names the folder |
| `still-required` | A skill that is there afterwards requires one that would not be there |
| `nothing-to-roll-back` | Only a run that ended as `committed` can be rolled back. For a `conflict`, `fleet inspect` says what it left |
| `damaged-journal`, `damaged-plan` | A file of a later run is damaged or gone, so Fleet cannot tell whose link it is |
| `unsettled-run` | This or another run has to be finished first, with `reconcile` |

If every link is as it was before the run already, Fleet says so and gives 0. The exit code is 6 for `unsettled-run` and 5 for the others. A damaged record in `owners/` gives 3, because then Fleet cannot tell what else is installed. Once the rollback has started, the exit codes are those of `apply`.

If the configuration still asks for the skill, the next [`fleet sync`](sync.md) places it again.

To go back several versions, start with the last run and undo them one by one. A run that you have rolled back does not count any more. A later run that ended as `conflict` cannot be rolled back, and stays in the way of the earlier ones.

A rollback deletes nothing: both versions and all journals stay in the state folder. It does not need the folder with the sources.

## Damaged files

Fleet never repairs or guesses a file of its own that it cannot read. The error names the file. It is always in [the state folder](storage.md). Make sure that no Fleet process runs, and copy the whole state folder before you begin.

**If you have a backup of that file, put it back** and run the command again. A backup of a journal has to be from after the interruption. An older one says that less happened than really did.

Without a backup:

| File | What to do |
|---|---|
| `open.json` | The error names the runs that are not finished. Move the file out of the state folder and run `fleet reconcile` for that run. If no run is named, moving it away is enough |
| `runs/<run>/<number>.json` | Also if the whole folder of the run is gone. Follow the steps below |
| `plans/<run>.json` | Also if it is gone. For a run that is not finished, follow the steps below. For a finished run, `inspect` and `rollback` are not possible any more |
| `sent/<run>.json` | The run is on the other computer, with its plan and journal. Use `fleet inspect`, `reconcile` and `rollback` there, and move this file away |
| `syncs/<id>.json` | The runs themselves are fine. Move it away, and undo each run by itself with its own ID. The names in `runs/` and `sent/` are those IDs |
| `ended/<run>.json` | How an undo on another computer ended. Only `fleet syncs` uses it, and says that it does not know. `fleet reconcile RUN` asks that computer and writes it again |
| `owners/<digest>.json` | Move it away. Fleet then no longer knows that it made that link, and leaves it alone. To let Fleet manage it again, look at the link, remove it and install the skill again. A run that commits writes the records of its links anew, also over a damaged one |
| `operations/plans/<run>.json`, `operations/courses/<run>.json`, `operations/open.json` | They hold up nothing, so leave them, or move the plan and the journal of that operation away together. With only a plan left, Fleet takes it for one that never began. Look yourself what became of [the operation](operations.md): Fleet cannot tell any more. A plan that was not carried out yet is made again by giving the command again |
| `operations/answers/<run>.json` | Run `fleet reconcile RUN`. It asks the other computer how [the operation](operations.md#find-those-that-did-not-end-well) ended, and writes the file again, unless nothing of it is left there |
| `operations/sent/<run>.json` | The operation is on the other computer, with its plan and journal. Use `fleet reconcile RUN` there, and move this file away |
| `identity.json` | There is no way without a backup to keep what is installed under Fleet's control. See [Plans](plan.md#what-is-stored) |

The steps for a run with a damaged journal or plan:

1. If `plans/<run>.json` can be read, it names the skills folder and the links under `changes`.
2. Look in the skills folder for names that begin with `.fleet-<run>-`. A link into `releases/` in the state folder is of Fleet: remove it. So are `.fleet-<run>-a` and `.fleet-<run>-b` if they are links to each other. Anything else is yours: move it to where you want it.
3. If there is a folder `kept/<run>` in the state folder, look in it. A link into `releases/` is of Fleet: remove it. A folder or file in it is [yours](sync.md#take-over-what-is-exactly-the-same): if there is a link of Fleet in its old place, remove that link and move yours back.
4. Move `runs/<run>`, `plans/<run>.json` and, if it names this run, `open.json` out of the state folder. Keep them until everything works.
5. Run `fleet plan` for the skill. Where the run was halfway, it says `not-managed` and names the link, because the link and the record of who made it do not agree. Look at each one. If it leads into `releases/` and you do not need it, remove it.
6. Run `fleet plan` and `fleet apply` again.

This is safe because Fleet does not rely on the journal alone. It only touches a link if its text, the record of who made it and the files that it leads to agree, or if you asked to [take it over](sync.md#take-over-links-that-something-else-made). Without the journal it can refuse too much, but not overwrite something of yours.

## What you cannot rely on

- **A run that still goes on.** `reconcile` answers `busy` while a Fleet process holds the state folder. It cannot tell which run that process is busy with.
- **A journal without its last record.** Fleet notices a gap, but not that the end is missing. The journal then says that less happened than really did, so `reconcile` can leave a link of that run in place. The report names it.
- **A link that was changed and changed back.** Fleet sees what is there, not who put it there. A link with exactly the text of this run counts as made by this run.
- **The last moment.** As with [`apply`](apply.md#what-you-cannot-rely-on), there is a moment between looking at a temporary name and removing it.
- **Other uses of a skill.** `still-required` is about skills that Fleet installed in the same skills folder. Fleet does not know who else uses a skill.
- **Loss of power.** The tests kill Fleet at every step, also during `reconcile`. They do not cut the power.
