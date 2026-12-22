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
| `objects/<2 digits>/<62 digits>` | The contents of one file, under its SHA-256 |
| `releases/<tree digest>/` | A complete package folder, read-only |
| `staging/<run>/` | Work in progress of one run |
| `.lock-<name>` | Locks. Never delete them while Fleet runs: two processes could then hold the same lock |
| `.tmp-<process>-<number>` | A write that was interrupted. Never read as data. Safe to delete while Fleet does not run |

There are no capital letters, because macOS usually treats `A` and `a` as the same file. A file holds at most 1 MiB. Objects and releases differ: a package holds at most 64 MiB, and its files keep the names from the lock file.

Commands that only read do not make the folder.

## What you can rely on

- **`replace` and `create` are all or nothing.** They write and flush a temporary file and then rename it. A reader needs no lock and sees the complete old or the complete new value, also when the writer is killed.
- **`create` never overwrites**, also when two processes try at the same moment.
- **Success means flushed.** The file, its name and all folders that Fleet made above it were flushed first. On macOS this uses `F_FULLFSYNC` where the disk supports it.
- **An error means old or new, never a mix.** It is the old value, except after `not-durable`: then the new value is there but may not survive a loss of power.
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

## What you cannot rely on

- **Loss of power is not tested.** The tests kill the process at every step. That proves that a killed process leaves the old or the new value. A test on Linux also checks the order of all flushes. What a disk keeps when the power goes is up to the disk.
- **A reader can be ahead of the disk.** If a writer is killed just before it flushes a name, the value is visible and nobody flushes it afterwards. `read`, `list` and `already-exists` therefore do not prove that a value is durable. Call `flush` on its folder before acting on it elsewhere.
- **Locks only stop code that takes them.** `replace` does not check for a lock.
- **Other programs of the same user can change everything here.** Permissions keep out other users, not the user. Access rules beyond the mode (ACLs) are not checked, and a folder can inherit them from the one above it.
- **Network drives and exFAT are not supported.** Renaming and locking can work differently there.
- **A umask that takes away your own rights** can make a folder unusable if Fleet is killed while making it. A normal umask cannot.

## Test an interruption

Call `crash::point("...")` before and after each step that changes something durable. With the feature `crash-test`, `FLEET_CRASH_AT=3` kills the process at the third point it reaches. `FLEET_FAIL_AT=3` lets the third flush fail instead, and `3-` also all later ones. The tests count up until the work finishes, so they include a new point by themselves. A release build refuses the feature.

```sh
cargo test --features crash-test
```
