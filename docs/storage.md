# Storage

Fleet keeps its own state in one private folder. `src/store` is the only code that reads or writes it.

## Where

`FLEET_HOME` if it is set, otherwise:

- macOS: `~/Library/Application Support/fleet`
- Linux: `$XDG_STATE_HOME/fleet`, or `~/.local/state/fleet`

Fleet makes the folder and any missing folder above it. Folders get mode 0700 and files 0600. Fleet refuses a state folder that is a symbolic link, belongs to another user or is open to others. It does not repair one.

## What is in it

| Name | Purpose |
|---|---|
| `runs/<run>/000001.json` and up | The journal of one run |
| `open.json` | Names the only run that may be unfinished |
| `identity.json`, `plans/<run>.json`, `owners/<digest>.json` | [Plans](plan.md), who they are for, and who manages each link |
| `sent/<run>.json` | A plan that [another computer](remote.md) keeps too, and how to reach it. Stored before that computer may carry it out |
| `ended/<run>.json` | How an undo on another computer ended, as this one heard it. Only `fleet syncs` uses it. A Fleet before 0.5.0 does not write it |
| `syncs/<id>.json` | The runs that one [`fleet sync`](sync.md) made, or one undo of it, and which are on another computer. Each is added before it starts. Removed at the end if none did |
| `operations/plans/<run>.json`, `operations/courses/<run>.json` | The plan of an [operation](operations.md), and what happened to each of its steps. The second is replaced as a whole before and after each step |
| `operations/sent/<run>.json` | An operation on another computer, and the way to it. Its journal is there |
| `operations/answers/<run>.json` | What this computer heard about that operation. Stored before it, without an outcome, and replaced once the outcome is known. An older Fleet does not write it |
| `operations/open.json` | The last operation that began. It may be unfinished |
| `status/this-computer.json`, `status/targets/<target>.json` | The last [measurements](status.md) |
| `history/this-computer.json`, `history/targets/<target>.json` | What was measured in [the last day](status.md#the-last-day), at most 2.6 KB for each computer. Stored after the measurement itself, so after an interruption it can lack that one |
| `averages/this-computer.json`, `averages/targets/<target>.json` | [Averages, moments and the last hour](status.md#averages-and-the-last-hour) of the same measurements, at most 20 KB for each computer. Stored after those, so after an interruption it can lack the last one |
| `gaps/this-computer.json`, `gaps/targets/<target>.json` | [Why values are missing](status.md#why-values-are-missing) in the same day: at most 200 failures and 200 times of sleep, so mostly a few KB and never more than 300 KB. Stored last. For another computer only if something failed. For this one also how long it had slept at the last measurement |
| `theirs/targets/<target>.json` | [What another computer measured itself](status.md#what-another-computer-measured-itself), as it told last: a day, averages and reasons like the three above, and the last error. Replaced as a whole under the lock of that computer. An older Fleet leaves it alone, also after a new pairing, so it names the pairing that it came over |
| `projects/this-computer.json` | The [Git projects](projects.md) as they were when somebody looked last |
| `projects/preferences.json` | [What somebody here wants to see](projects.md#choose-what-you-see) of the projects of this computer and paired ones, with what the last change replaced. Nobody can make it again, so Fleet never replaces a damaged one. Changed under `.lock-project-preferences` |
| `worktrees/this-computer.json` | The [worktrees](worktrees.md) and whether they could go when somebody looked last. Nothing acts on it |
| `disk/home.json`, `disk/<digest>.json` | The last [scan of the disk](disk.md): of the home folder, and of at most five other choices of folders |
| `offer.json`, `pairing.json` | An open offer and the controller of this computer. Both hold a secret, see [Pairing](pairing.md) |
| `paired/<target>.json` | A computer that this one is paired with, and the secret that they share |
| `objects/<2 digits>/<62 digits>` | The contents of one file, under its SHA-256 |
| `releases/<tree digest>/` | A complete package folder, read-only |
| `staging/<run>/` | Work in progress of one run |
| `kept/<run>/<name>` | A folder or file of yours that this run [took over](sync.md#take-over-what-is-exactly-the-same). It was moved here as it was, and an undo moves it back. Nobody can make it again, so Fleet never deletes it. During the move, a link of Fleet can be here instead |
| `scratch-<number>/` | Files that a program such as Git has to compare. Removed at once, and after an interruption by the next command that needs such a folder. One that another process still uses stays. Never read as data |
| `backups/<ID>.json` | Where a [backup of a worktree](worktrees.md#the-backups) is. The files themselves are in the repository |
| `.lock-<name>` | Locks. Never delete them while Fleet runs: two processes could then hold the same lock. They stay behind, also one `.lock-status-<target>` for each name that a target ever had. `fleet sync` and the undo of one hold `.lock-sync` from start to end, an operation `.lock-operations`, writing down what another computer said about one `.lock-operation-answers`, `fleet disk --refresh` `.lock-disk`, and `fleet worktrees --refresh` `.lock-worktrees` |
| `.tmp-<process>-<number>` | A write that was interrupted. Never read as data. Safe to delete while Fleet does not run |

Names use `a-z`, `0-9`, `-`, `_` and `.`, and only Fleet's own files start with a dot. There are no capital letters, because macOS usually treats `A` and `a` as the same file. A file holds at most 1 MiB. Objects and releases differ: a package holds at most 64 MiB, and its files keep the names from the lock file.

Commands that only read do not make the folder.

## What you can rely on

- **`replace` and `create` are all or nothing.** They write and flush a temporary file and then rename it. A reader needs no lock and sees the complete old or the complete new value, also when the writer is killed.
- **`create` never overwrites**, also when two processes try at the same moment.
- **Success means flushed.** The file, its name and all folders that Fleet made above it were flushed first. On macOS this uses `F_FULLFSYNC` where the disk supports it.
- **An error means old or new, never a mix.** It is the old value, except after `not-durable`: then the new value is there but may not survive a loss of power. Stop then: some systems report a failed flush only once, so a second one that works proves nothing about the first.
- **A lock ends with its process.** `try_lock` answers `busy` while another process holds it; `lock` waits.
- **Symbolic links inside the state folder are not followed.**

## Packages

`import_package` or `store_object` stores contents, `build_release` makes a package folder from them, and `verify_release` checks it. Building and `remove_staging` need the lock `store`.

- **Only verified contents are stored.** Digest and size are checked while the contents are written to a temporary file. A source file that changes while it is read is refused, unless what was read is exactly what was pinned.
- **What is stored is checked again at every use.** An object with other contents, or a link in its place, is reported as damaged and replaced when the right contents are stored again. `read_object` gives out bytes before the check is finished: discard them unless it returns `Ok`.
- **A release is complete or not there.** It is built and flushed in `staging` and then moved in one step. Its files are copies with mode 0444, or 0555 if executable, and its folders have mode 0555.
- **A release is never repaired or overwritten.** Any other file, type, content or mode is reported as `modified-release`.
- **What Fleet cannot read is left alone.** A folder or object without read permission gives `internal` each time, and so does storing an object where a folder is. Somebody has to look at it.
- **An interrupted build can simply run again.** The system refuses to move a read-only folder, so the release folder itself becomes read-only just after the move. If Fleet is killed in between, its mode is still 0700. `verify_release` reports that, and the next `build_release` finishes it.

Read-only prevents accidents, such as a program that writes a cache next to a skill. The user can still change a release, so check it before relying on it. Whether a source file is executable is not compared; the lock file decides.

## Runs

Every run has a journal: one file per record, numbered from 1. `Journal::start` writes the first one, `Journal::resume` continues after an interruption, and `read_run` needs no lock. Writing needs the lock `store`.

- **A step is announced before it is taken.** `append` returns `Ok` when the record is durable. After an error, do not take the step. After `not-durable`, stop: another process can continue, because `resume` first flushes what is there.
- **An announcement alone proves nothing.** After an intent without `done`, only the target can tell whether the change happened. `History` reports exactly that.
- **One run at a time.** While a run is unfinished, starting another gives `unsettled-run` with the ID of the first. A run that was started before gives `run-exists`. When two processes start the same run, one of them wins.
- **Only possible stories are accepted.** Changes are made in order and undone in reverse. If an undo meets something of the user, it stays without `done`, the earlier changes can still be undone, and the run cannot become `rolled-back`. A run says once, when it is `prepared`, how many changes it has and which runs made the links that they replace. It is not `committed` while a change is not done, and not `rolled-back` while one still is. This holds for writing and for reading.
- **A damaged journal is an error, not a guess.** The error names the file and the first record that is missing, damaged, impossible or of another run, and gives what the records before it say. Such a run counts as unfinished. [What to do then](recovery.md#damaged-files).
- **The last record settles a run.** Fleet then removes `open.json`. If that is interrupted, the next start replaces it. If the name of an unfinished run is missing, `resume` puts it back; if another unfinished run is open, `resume` refuses.

A record says which paths a run left alone. It holds up to 64 KiB of them and counts the rest.

## What you cannot rely on

- **Loss of power is not tested.** The tests kill the process at every step. That proves that a killed process leaves the old or the new value. A test on Linux also checks the order of all flushes. What a disk keeps when the power goes is up to the disk.
- **A reader can be ahead of the disk.** If a writer is killed just before it flushes a name, the value is visible and nobody flushes it afterwards. `read`, `list` and `already-exists` therefore do not prove that a value is durable. Call `flush` on its folder before acting on it elsewhere. If the system hid that an earlier flush failed, this cannot find out.
- **Locks only stop code that takes them.** `replace` does not check for a lock.
- **An older Fleet locks measurements in another way**, with one lock for all computers, and keeps no history. If it measures a target at the same time as this one, one of the two measurements can get lost. What only the older one measured is never in the history.
- **Fleet 0.3.0 and before keep no averages.** They add to the same history of the day, which did not change, and never read, change or remove the file with averages. So both versions can be used in turn and neither undoes what the other stored. What only the older one measured is in no average. If it pairs with another computer under the same name, it leaves the old averages behind. A newer Fleet sees that they say more than the history does, does not show them, and starts them again. It can only miss that if the new history already has values at least as high in every step that the old averages have.
- **Fleet 0.4.0 and before keep no reasons for gaps.** They leave that file alone too, also after a new pairing. The reasons say which pairing they are of, and a newer Fleet only shows those of the pairing that there is now, for a step of the history in which an attempt failed. It drops the others at the next failure. A Fleet between 0.4.0 and 0.5.0 that already asks another computer for its history, but knows no reasons, refuses an answer with reasons and keeps the measurement.
- **Other programs of the same user can change everything here.** Permissions keep out other users, not the user. Access rules beyond the mode (ACLs) are not checked, and a folder can inherit them from the one above it.
- **Network drives and exFAT are not supported.** Renaming and locking can work differently there.
- **A umask that takes away your own rights** can make a folder unusable if Fleet is killed while making it. A normal umask cannot.

## Test an interruption

Call `crash::point("...")` before and after each step that changes something durable. With the feature `crash-test`, `FLEET_CRASH_AT=3` kills the process at the third point it reaches. `FLEET_PAUSE_AT=3` waits there for a line of input, so that a test can do what a user might do. `FLEET_FAIL_AT=3` lets the third flush fail instead, and `3-` also all later ones. `FLEET_NO_FLUSH=1` skips the waiting for the disk in tests that are not about it. With `FLEET_DAYS_LATER=3` Fleet thinks that it is three days later, because nobody can make a file that did not change today. The tests count up until the work finishes, so they include a new point by themselves. A release build refuses the feature.

This needs [cargo-nextest](https://nexte.st/docs/installation/pre-built-binaries/), which does not come with Cargo:

```sh
cargo nextest run --features crash-test
```
