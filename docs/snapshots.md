# The snapshots of a Mac

```sh
fleet snapshots
fleet snapshots --target laptop
```

```text
"Example HD" on "/"
  00000000-0000-4000-8000-0000000000B1  macOS update  "com.apple.os.update-0123ABCD"
"Data" on "/System/Volumes/Data"
  00000000-0000-4000-8000-0000000000A2  Time Machine, macOS may remove it by itself  2026-01-05 15:30:40
  00000000-0000-4000-8000-0000000000A1  Time Machine, macOS may remove it by itself  2026-01-05 14:30:12
```

A snapshot holds a volume as it was at one moment. Time Machine makes them on the disk of the Mac itself, also when the backup disk is away, and they can take much room. This command shows all of them for each volume.

It reads everything at this moment and changes nothing. With `--target` it asks [a paired computer](pairing.md) over SSH. It keeps to [the rules for every command that looks](readers.md). Snapshots of APFS are only on a Mac, so on Linux there is nothing to read: the source is `absent`, with `not-installed`.

## Which volumes

All APFS volumes that are mounted, except for those below `/System/` that only macOS itself uses. `/System/Volumes/Data` has your files, so that one is there. macOS does not tell what is on a volume that is not mounted, such as a disk that is locked, so Fleet does not show it at all.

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

## Nobody can tell how large one is

macOS gives no size, so Fleet shows none and does not estimate it. Snapshots share what they hold with each other and with the volume. Removing one only frees what nothing else holds any more, and how much that is depends on what goes before it.

## Where it comes from

Fleet starts `/usr/sbin/diskutil`, with `list -plist` for the volumes and `apfs listSnapshots -plist` for each of them. That needs no password and no Full Disk Access. Each question gets 5 seconds, and after 20 seconds no new one is asked. A volume that got no answer is `failed`, with `timed-out`.
