# The snapshots of a Mac

```sh
fleet snapshots
fleet snapshots --target laptop
fleet snapshots delete 00000000-0000-4000-8000-0000000000A1
fleet snapshots free 20GB --dry-run
```

```text
"Example HD" on "/"
  00000000-0000-4000-8000-0000000000B1  macOS update  "com.apple.os.update-0123ABCD"
"Data" on "/System/Volumes/Data"
  00000000-0000-4000-8000-0000000000A2  Time Machine, macOS may remove it by itself  2026-01-05 15:30:40
  00000000-0000-4000-8000-0000000000A1  Time Machine, macOS may remove it by itself  2026-01-05 14:30:12
```

A snapshot holds a volume as it was at one moment. Time Machine makes them on the disk of the Mac itself, also when the backup disk is away, and they can take much room. `fleet snapshots` shows all of them for each volume. [`delete` and `free`](#remove-snapshots) remove them.

Showing them reads everything at this moment and changes nothing. With `--target` it asks [a paired computer](pairing.md) over SSH. It keeps to [the rules for every command that looks](readers.md). Snapshots of APFS are only on a Mac, so on Linux there is nothing to read: the source is `absent`, with `not-installed`.

## Which volumes

All APFS volumes that are mounted, except for those below `/System/` that only macOS itself uses. `/System/Volumes/Data` has your files, so that one is there. If two volumes have the same UUID, such as a disk and an exact copy of it, also if one of them is not mounted, `diskutil` may not know which one Fleet asks about. They can then be `failed`, or both show the snapshots of one of them. Fleet removes nothing from either. Take one of the two away and look again.

macOS does not tell what is on a volume that is not mounted, such as a disk that is locked, so Fleet does not show it at all. That is also so if only a snapshot of it is mounted.

## JSON

`--json` prints a `fleet.snapshots` document with `now_ms` and one source, `volumes`. Each volume in it has a source of its own, `snapshots`:

| Field of a volume | Meaning |
|---|---|
| `uuid` | What tells it apart from every other volume, also after a restart |
| `name`, `mount_point` | They can hold any character |
| `device` | Such as `disk3s5`. After a restart it can be another one |
| `snapshots` | The newest of Time Machine first, and then all others by name. If this volume cannot be read it is `failed`, and the others are still there |

| Field of a snapshot | Meaning |
|---|---|
| `uuid`, `name` | As macOS knows it. No other snapshot has this UUID |
| `kind` | `time-machine`: a local snapshot of Time Machine. `macos-update`: macOS made it for an update, and can be running from it. `other`: of another program, or a backup on the disk of Time Machine itself. Only the name tells this |
| `moment` | What the name of a snapshot of Time Machine says, such as `2026-01-05 14:30:12`, or `null`. The name has no time zone. It is mostly the time that the clock of that Mac showed then |
| `is_purgeable` | Whether macOS may remove it by itself when it needs the room. `null` if macOS does not say it |

The exit code is 1 if the list of the volumes or one of the volumes is `failed`.

## Remove snapshots

**Nothing brings a snapshot back.** Fleet shows exactly what it is about, and you have to type `yes`. An agent can [pass on your yes](operations.md#pass-on-a-yes). `--dry-run` shows the same and removes nothing. The plan with its question and code in one document comes from [`--review --json`](operations.md#in-one-document). A paired computer has to be paired with [`--allow-changes`](pairing.md#what-the-target-allows).

Both are [an operation](operations.md): planned, looked at again, written down, done and read back. Fleet only removes local snapshots of Time Machine. macOS can need the one of an update to start, and one of another program is for that program.

### Exactly these: `delete`

`fleet snapshots delete UUID...` removes the snapshots that you name by their whole UUID, on any mounted volume of that computer. If one of them is wrong, nothing is removed at all.

- **The plan is about the UUID of the volume and the UUID of the snapshot.** Directly before removing it Fleet looks again. If the volume is another one, or at another place, or if another snapshot has the name now, the step is `blocked`, with `outdated-plan`. A snapshot that is gone already is `already`.
- **One that is mounted stays**, because somebody can be getting files back from it. Fleet refuses it with `not-permitted`.
- **`done` means that the whole list of that volume could be read, and the snapshot is not in it.** What the program said is not enough. If the volume is not mounted any more, or a part of its list cannot be read, it is `unknown`, and `fleet reconcile RUN` looks again.

### Let macOS choose: `free`

`fleet snapshots free SIZE` asks macOS to make that much room, such as `500MB`, `20GB` or `20GiB`. A size without a unit is refused. It is about the volume with your files, `/System/Volumes/Data`, or `/` on a Mac that has none.

- **macOS itself chooses which snapshots go**, how many, and whether any go at all. The plan names all that can go, and you say yes to losing every one of them.
- If there is a snapshot of Time Machine by then that the plan does not name, the step is `blocked`, with `outdated-plan`. If there are fewer than in the plan, it goes on.
- **`done` means that macOS ended it without an error and that the list could be read afterwards.** Nobody can check whether macOS did as much as you asked, so Fleet does not say so. The answer has what `tmutil` said, and how many of the planned snapshots were gone when Fleet looked: some, all or none. macOS can still be removing more then, so look again with `fleet snapshots`.
- If macOS ended it with an error, or Fleet did not see how it ended, it is only `done` if all of them are gone. If some are, the step is `failed` or `unknown`, and the answer names them. An operation that failed like that is `partly` done.
- If the list could not be read right afterwards, the step is `unknown`. `fleet reconcile RUN` reads it again, and still knows that macOS ended it without an error.

### If it does not work

Fleet never asks for a password and has no more rights than you. If macOS refuses it, the step is `failed`. The error has what macOS said, and the command that somebody with the rights of root can give.

Each step gets 5 minutes. After that, or if Fleet is stopped, macOS can go on. The step is then `unknown`. `fleet reconcile RUN` looks again, and says `failed` if it is still not done after 10 minutes.

### The answer as JSON

The answer is a `fleet.proposal` or a `fleet.operation-report`, with the same exit codes as [stopping a container](services.md#json). A step of `free` can have two fields more:

| Field | Meaning |
|---|---|
| `gone` | The UUIDs of the snapshots in the plan that were not there any more when Fleet looked. Left out if there were none |
| `said` | What `tmutil` said, its errors first, at most 300 characters. It can be empty, and it can have any character, so make it safe before you show it. Left out if it did not end without an error, or if nobody saw how it ended |

### What you cannot rely on

- **That it gives room.** See [below](#nobody-can-tell-how-large-one-is).
- **That what is gone went because of this.** macOS also removes snapshots by itself, after about a day or when it needs the room. So `gone` can have one that went by itself, and `fleet reconcile` can later say `done` for a step that macOS refused.
- **That nothing is made between the last look and `free`.** Time Machine can make a new snapshot in that moment, and macOS can choose that one too. With `delete` it is always about this one UUID.

## Nobody can tell how large one is

macOS gives no size, so Fleet shows none and does not estimate it. Snapshots share what they hold with each other and with the volume. Removing one only frees what nothing else holds any more, and how much that is depends on what goes before it.

## Where it comes from

Fleet starts `/usr/sbin/diskutil`, with `list -plist` for the volumes and `apfs listSnapshots -plist` for each of them. That needs no password and no Full Disk Access. To remove one it starts `diskutil apfs deleteSnapshot DEVICE -uuid UUID -wait`, and to make room `/usr/bin/tmutil thinlocalsnapshots PLACE BYTES 4`. The 4 is the highest urgency that `tmutil` has.

Each question gets 5 seconds, and after 20 seconds no new one is asked. A volume that got no answer is `failed`, with `timed-out`.
