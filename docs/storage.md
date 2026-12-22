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
| `runs/a/000001.json` and the like | Data. Names use `a-z`, `0-9`, `-`, `_` and `.`, and do not start with a dot |
| `.lock-<name>` | Locks. Never delete them while Fleet runs: two processes could then hold the same lock |
| `.tmp-<process>-<number>` | A write that was interrupted. Never read as data. Safe to delete while Fleet does not run |

There are no capital letters, because macOS usually treats `A` and `a` as the same file. A file holds at most 1 MiB.

Commands that only read do not make the folder.

## What you can rely on

- **`replace` and `create` are all or nothing.** They write and flush a temporary file and then rename it. A reader needs no lock and sees the complete old or the complete new value, also when the writer is killed.
- **`create` never overwrites**, also when two processes try at the same moment.
- **Success means flushed.** The file, its name and all folders that Fleet made above it were flushed first. On macOS this uses `F_FULLFSYNC` where the disk supports it.
- **An error means old or new, never a mix.** It is the old value, except after `not-durable`: then the new value is there but may not survive a loss of power.
- **A lock ends with its process.** `try_lock` answers `busy` while another process holds it; `lock` waits.
- **Symbolic links inside the state folder are not followed.**

## What you cannot rely on

- **Loss of power is not tested.** The tests kill the process at every step. That proves that a killed process leaves the old or the new value. A test on Linux also checks the order of all flushes. What a disk keeps when the power goes is up to the disk.
- **A reader can be ahead of the disk.** If a writer is killed just before it flushes a name, the value is visible and nobody flushes it afterwards. `read`, `list` and `already-exists` therefore do not prove that a value is durable. Call `flush` on its folder before acting on it elsewhere.
- **Locks only stop code that takes them.** `replace` does not check for a lock.
- **Other programs of the same user can change everything here.** Permissions keep out other users, not the user. Access rules beyond the mode (ACLs) are not checked, and a folder can inherit them from the one above it.
- **Network drives and exFAT are not supported.** Renaming and locking can work differently there.
- **A umask that takes away your own rights** can make a folder unusable if Fleet is killed while making it. A normal umask cannot.

## Test an interruption

Call `crash::point("...")` before and after each step that changes something durable. With the feature `crash-test`, `FLEET_CRASH_AT=3` kills the process at the third point it reaches. The tests count up until the work finishes, so they include a new point by themselves. A release build refuses the feature.

```sh
cargo test --features crash-test
```
