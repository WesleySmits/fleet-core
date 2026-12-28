# What runs on a computer

```sh
fleet processes
fleet processes --by memory
fleet processes --all --target laptop
```

```text
    PID  User               CPU      Memory  Name                 Started
   4711  alice           101.5%   256.0 MiB  Example Helper       5 min ago
    612  root              0.3%    13.8 MiB  exampled             68 days ago

513 more use less of the processor. --all shows them, --by cpu or memory sorts them.
```

This shows the 20 processes that use most of the processor, or with `--by memory` of the memory. `--all` shows every one. It reads everything at this moment, changes nothing and stores nothing. With `--target` it asks [a paired computer](pairing.md). It keeps to [the rules for every command that looks](readers.md).

**The arguments and the environment of a process are never shown**, because they can hold passwords and keys. Fleet does not ask for them either. The name is the one that the system keeps, not the one that a process gives itself in its arguments. A program can still change this name, and the system cuts it off after about 15 characters.

## JSON

`--json` prints a `fleet.processes` document with `now_ms` and one source, `processes`. It always has all processes, the busiest first. `processes_left_out` says how many did not fit, which only happens with thousands. These use the processor least, so `--by memory` can miss one then.

| Field | Meaning |
|---|---|
| `pid`, `parent` | The number of the process, and of the one that started it. A number is used again later, so it only means this process together with `started_at_ms` |
| `uid`, `user` | The user that it runs for. `user` is `null` if the computer has no name for that number |
| `name` | See above |
| `cpu_permille` | How much of the processor it used lately, in thousandths of one core. So 2000 is two whole cores. On macOS this is an average of the last minute, on Linux of the half second in which Fleet looked. `null` for one that just began |
| `memory_bytes` | On macOS, the physical footprint shown by `top` under MEM, including compressed memory, rounded to the displayed unit. On Linux, resident memory, including shared pages. The sum need not equal system memory in use |
| `started_at_ms` | On macOS in whole seconds. It is `null` if it is not known |

On macOS, Fleet keeps the resident size from `ps` for processes missing from the `top` sample. If the entire sample is unavailable, the source is `partial`.

The exit code is 1 if the processes cannot be read at all. If Fleet sees only a part of them, such as on a Linux computer that hides those of other users, or if a name has a line break in it on macOS, the source is `partial`.
