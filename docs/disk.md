# Where the disk space goes

```sh
fleet disk --refresh
fleet disk
fleet disk --refresh --path ~/Code --path /Applications
fleet disk --target laptop --refresh
```

```text
   112.4 GiB free of 460.4 GiB  /
   803.9 GiB free of 1.8 TiB  /Volumes/Example

Scanned 2 hours ago, in 95 s
   212.8 GiB  /Users/example
    96.1 GiB    Library
    41.0 GiB      Developer
    ...
     8.3 GiB    (the rest)

Together 212.8 GiB in 2210431 files and 310722 folders
Of that, 9.1 GiB can belong to a clone too
```

`--refresh` scans, which can take minutes. It shows how far it is, and Ctrl-C stops it. Without `--refresh` you see the last result at once, with its age. The disks at the top are always from this moment. `fleet disk` deletes nothing, and it opens no file.

With `--target` [a paired computer](pairing.md) scans itself and keeps the result. If you stop the command, the scan there stops within a few seconds.

## What is scanned

- **Without `--path`: your home folder.** If `Projects` in it is a link to another place, that place too. If nobody can read what is behind that link, such as on a disk that is not connected now, the link is in `unread` with the reason, and the scan is `partial`. That result still takes the place of the last one, because a result is always of one moment. So connect the disk before you scan, or look for the line that not everything could be read.
- **With `--path`: these folders.** Each choice of folders has its own stored result. Fleet keeps the last five, and always the one of the home folder.
- **It follows no links** below the folders where it begins. The link itself counts, and what it leads to does not.
- **It stays on one disk.** Where another one begins, the path is in `mount_points`, and nothing on it counts. Name it with `--path` to scan it.
- **Nothing counts twice**, also if you name a folder and another one inside it.

## What the numbers mean

| Field of a `total` | Meaning |
|---|---|
| `disk_bytes` | The blocks that the files take. This is what `du` shows, and what the text shows. A file with holes or a compressed file takes less than its length |
| `apparent_bytes` | How long the files say they are |
| `shared_bytes` | The part of `disk_bytes` that is not only of these files, on macOS. See below. `null` if the disk does not tell, as on Linux |
| `files`, `folders` | Everything that is not a folder, and the folders with the first one itself |
| `is_at_least` | Something in it could not be read, so there is more. The text shows `≥` |

- **A file with more names (a hard link) counts once.** Which of its folders gets it can differ from scan to scan, so the size of one folder can too. The sum is the same.
- **A clone counts in full.** On macOS a copy often takes no space until one of the two changes. Both still count, so the sum of the files can be more than the disk has in use. `shared_bytes` says how much of it is like that. **If you delete everything in a folder, at least `disk_bytes` minus `shared_bytes` becomes free**, except for files that also have a name somewhere else, and except for what a snapshot still holds.
- **A file that is only in the cloud takes no space.** `cloud` counts these with the length that they will have. Fleet never downloads one, and does not look into a folder that is only in the cloud.

### Why this is not what the disk has in use

`volumes` has what the system says: `total_bytes`, `free_bytes`, and `used_bytes`, which is the one minus the other. That can differ much from a scan, and both are right:

- The disks of one Mac share their free space, so `used_bytes` of `/` is what all of them use together, also the system and its swap space.
- Snapshots, such as those of Time Machine, hold files that were deleted.
- macOS can free some space by itself when it is needed, which Finder already counts as free. Fleet does not know how much that is, and does not count it.
- A clone counts for each copy in a scan, and once on the disk.
- You may not be able to read everything.

Disks that the system hides from people are not in the list, such as the one with the swap space of macOS.

## What could not be read

Fleet never asks for more rights. A folder that it may not read is in `unread`, the scan is `partial`, and everything above that folder is `is_at_least`.

macOS asks for permission when a program reads some folders, such as `Documents`, `Desktop` and `Downloads` and the data of other apps, and also before it reads an external disk or one of the network. A scan would show one such question after the other, also on a computer that nobody looks at. So without full disk access Fleet leaves these out and lists them, unless you name one with `--path`. It does the same with `Projects` if that is on another disk than your home folder, whatever kind of disk that is. To see everything, give full disk access to the program in which you run Fleet, in System Settings. For `--target`, that is a setting of remote login on the other computer.

## JSON

`--json` prints a `fleet.disk` document with `now_ms`, the source `volumes`, and `scan`: a source, or `null` if these folders were never scanned. [What a source is](readers.md#what-could-not-be-read). `read_at_ms` of `scan` is when it began.

| Field of `scan.data` | Meaning |
|---|---|
| `took_ms` | How long it took |
| `all` | Everything together |
| `cloud` | `files`, `folders` and `apparent_bytes` of what is only in the cloud |
| `roots` | The folders where it began, with the whole path as `name` |
| `largest_files` | The 20 that take most. `changed_at_ms` is when the contents changed |
| `mount_points`, `unread` | The first 20 `paths` of the alphabet, and how many `others` there are |

Each root has a `total`, and in `largest` its 10 largest folders, which have the same fields, three levels deep. `rest_disk_bytes` is everything else in it: files, and smaller folders. So the `disk_bytes` of `largest` plus `rest_disk_bytes` are exactly those of `total`. A folder with less than 0.5% of everything is always in the rest.

A name that is not valid text has `�` in it.

## What to know

- **While it scans, things change.** A file that comes or goes at that moment can count or not.
- **Leaving out what macOS would ask about was only tried with a stand-in**, on a computer with full disk access. Nobody saw yet that no question appears on one without.
- **A scan that is stopped or fails stores nothing**, and the last result stays. If only storing fails, for example because the disk is full, you still see the result, with the problem.
- **A damaged result is replaced by the next scan**, which says so. One that a newer Fleet stored is never replaced or removed, and then the new result is shown but not stored.
- **One scan at a time.** Another one gets `busy`. You can read the last result in the meantime.
- **It works with four threads.** On a Mac with 8 cores that was about three times as fast as one. A lower priority at the disk is not used, because a scan then took 5 to 20 times as long whenever something else used the disk.
- **It keeps no list of files.** It remembers the numbers of files with more than one name, at most 900,000 for each disk. With more than that some can count twice, and the scan says so.
- **Folders more than 1000 levels deep** are not read, and are in `unread`.
