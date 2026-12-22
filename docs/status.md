# Status

```sh
fleet status [--refresh] [--json]
```

`fleet status` shows how much of the processor, memory and disk of this computer is in use, and how old each number is. It shows the last stored measurement. It measures nothing, writes nothing and uses no network.

`fleet status --refresh` measures first, which takes about a second. It needs no configuration.

## What the numbers mean

| | Linux | macOS |
|---|---|---|
| **CPU** | Share of one second that the cores, all together, were not idle. Waiting for a disk counts as idle, time taken by other virtual machines as in use | The same: user, system and nice time against idle time |
| **Memory** | `MemTotal` minus `MemAvailable` | App memory (internal minus purgeable pages), wired memory and compressed memory, which is close to "Memory Used" in Activity Monitor |
| **Disk** | The volume that holds the home folder (`HOME`): its size minus what is free to this user | The same. Space that macOS could free by itself counts as in use. All volumes that share a disk count together |

Limits on a container are not looked at. macOS sometimes repeats numbers that are up to a second old.

## When a measurement fails

The old value stays, with its own time. Fleet says that it is old, and when and why the last attempt failed. The other values are not affected. The next success removes the failure.

`--refresh` ends with exit code 1 if the last attempt failed for at least one value, and prints everything it knows. If the result cannot be stored, for example because the disk is full, it prints only that error. Without `--refresh` the exit code is 0, because showing what is stored worked.

## When the stored file cannot be used

- **Damaged:** `fleet status` reports an error with exit code 3 and shows no numbers. `--refresh` replaces the file and says once that the old values are gone.
- **Written by a newer version of Fleet:** both report `unsupported-version` with exit code 3 and leave the file alone.

## Clocks and simultaneous measurements

Several refreshes may run at the same time. The newest attempt wins, whichever finishes last.

If the clock was set back after a measurement, its age is unknown, and Fleet says so. Once the clock has passed the old time again, Fleet can no longer see this, unless the last attempt failed at a time before that of the value. A new measurement always replaces a value whose time lies in the future.

## JSON

A `fleet.status` document has `now_ms`, `lost` (why old values are gone, or `null`), and `cpu`, `memory` and `disk`. Each of these three has:

- `reading.last_good`: `value` and `measured_at_ms`, or `null` if there never was a value. The value for `cpu` is a whole number from 0 to 10000, in steps of 0.01%. The others have `used_bytes` and `total_bytes`.
- `reading.failure`: `error` and `failed_at_ms`, or `null` if the last attempt worked.
- `age_ms`: the age of `last_good`, or `null` if there is none or it is unknown.
