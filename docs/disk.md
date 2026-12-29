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

Can be made or downloaded again
     8.1 GiB  /Users/example/Code/app/target
              changed 3 weeks ago, build again, at least 8.1 GiB becomes free
```

`--refresh` scans, which can take minutes. It shows how far it is, and Ctrl-C stops it. Without `--refresh` you see the last result at once, with its age. The disks at the top are always from this moment. `fleet disk` itself deletes nothing, and it opens no file. [`fleet disk clean`](#delete-some-of-it) deletes the folders that you name.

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
- **A clone counts in full.** On macOS a copy often takes no space until one of the two changes. Both still count, so the sum of the files can be more than the disk has in use. `shared_bytes` says how much of it is like that. **If you delete everything in a folder, at least `disk_bytes` minus `shared_bytes` becomes free**, except for files that also have a name somewhere else. What a snapshot still holds becomes free later, when that is gone. `shared_bytes` does not count what only a snapshot holds: macOS says of each file whether it ever had a clone, and one that never had any counts as not shared.
- **A file that is only in the cloud takes no space.** `cloud` counts these with the length that they will have. Fleet never downloads one, and does not look into a folder that is only in the cloud.

### Why this is not what the disk has in use

`volumes` has what the system says: `total_bytes`, `free_bytes`, and `used_bytes`, which is the one minus the other. That can differ much from a scan, and both are right:

- The disks of one Mac share their free space, so `used_bytes` of `/` is what all of them use together, also the system and its swap space.
- Snapshots, such as those of Time Machine, hold files that were deleted.
- macOS can free some space by itself when it is needed, which Finder already counts as free. Fleet does not know how much that is, and does not count it.
- A clone counts for each copy in a scan, and once on the disk.
- You may not be able to read everything.

Disks that the system hides from people are not in the list, such as the one with the swap space of macOS.

## What can be made or downloaded again

The scan also lists folders that a program can make again. A name alone is never enough, because people and other programs use the same ones. Every sign in the table has to be there. Fleet looks only whether these files and folders are there, and opens none of them:

| `category` | Which folder | Signs | `way_back` |
|---|---|---|---|
| `rust-target` | `target` | `CACHEDIR.TAG` in it and `Cargo.toml` next to it | `rebuild` |
| `node-modules` | `node_modules` | `package.json` next to it. One of `.package-lock.json`, `.modules.yaml`, `.yarn-integrity` and `.yarn-state.yml` in it. A lock file of npm, pnpm, Yarn or Bun next to it; one in a folder above it can be of something else | `download` |
| `next-build` | `.next` | `BUILD_ID` or `build-manifest.json` in it. `package.json` and a folder `app`, `pages` or `src` next to it | `rebuild` |
| `xcode-derived-data` | `~/Library/Developer/Xcode/DerivedData` | `ModuleCache.noindex` in it | `rebuild` |
| `homebrew-cache` | `~/Library/Caches/Homebrew`, `~/.cache/Homebrew` | `api` and `downloads` in it | `download` |
| `npm-cache` | `~/.npm/_cacache` | `content-v2` and `index-v5` in it | `download` |
| `pnpm-store` | `~/Library/pnpm/store`, `~/.local/share/pnpm/store`, and `.pnpm-store` anywhere | The folder of a version in it, such as `v10`, with `files` in that | `download` |
| `yarn-cache` | `~/Library/Caches/Yarn`, `~/.cache/yarn` | The folder of a version in it, such as `v6` | `download` |
| `pip-cache` | `~/Library/Caches/pip`, `~/.cache/pip` | `http-v2` or `http` in it | `download` |
| `uv-cache` | `~/.cache/uv`, `~/Library/Caches/uv` | `CACHEDIR.TAG` and `archive-v0` in it | `download` |
| `cargo-registry` | `~/.cargo/registry` | `index` and `cache` in it | `download` |
| `go-build-cache` | `~/Library/Caches/go-build`, `~/.cache/go-build` | `README` and `00` in it, and no `fuzz`: nobody can build again what fuzzing found | `rebuild` |

**These are never a suggestion**, whatever signs they have:

- Anything in an app or another bundle, in the extensions of an editor such as `~/.vscode/extensions`, or in `Library/Application Support`. That is a part of what was installed.
- A folder with a repository of Git, Mercurial, Jujutsu or Subversion anywhere in it. An empty file `.git` is no repository.
- A folder with another disk mounted anywhere in it, with something in it that cannot be read, or with something that is only in the cloud: who deletes that here deletes it there too.
- A `target` with a folder `criterion` or `bundle` anywhere in it, and DerivedData with an `.xcresult` in it. Measurements of before, a signed installer and results of tests cannot be made again.

Except for the first, these are in `caches`, so that you do see how large they are.

The scan does not ask Git whether it keeps a file in such a folder, because that would take a question for each one. `fleet disk clean` does ask.

The rest of the table is in `suggestions`. **A suggestion is not a promise that you can do without.** Somebody can have put a file of their own in such a folder, or be offline when the download is needed. Look at `changed_at_ms`: what changed today is probably in use.

All other folders in `~/Library/Caches` and `~/.cache` are in `caches`, with the category `other-cache`. So is a place from the table without its signs, and `~/.yarn/berry/cache`, which has no sign of its own. So is a folder of Cargo, with any name, that has `CACHEDIR.TAG` and `.rustc_info.json` in it and no `Cargo.toml` next to it: it can be of a project that is gone. That is only to know. Some programs keep things there that they cannot get again.

- **A suggestion inside another one is not told.** Its size is in the outer one.
- **Its `total` is as if nothing else was scanned.** A file with a name in two suggestions is in both sizes. `linked_elsewhere_bytes` is the part with a name outside this one, so that stays if you delete only this one. With pnpm that is often almost everything.
- **A file that changes during the scan** and has two names in a suggestion counts there as it was at the first one.
- **`at_least_freed_bytes` leaves out everything that something else has too**: a file with another name outside, and the blocks of a clone. More can become free, for example if you delete both sides, or if the clone is in this folder too or is gone already. macOS does not tell which file has the other side, so Fleet does not guess: the text says how much `can belong to a clone too`. It is `null` if the disk does not tell what is shared, as on Linux.
- **A snapshot can hold on to all of it, or to nothing.** It holds only what was there when it was made, and `at_least_freed_bytes` is what becomes free when the snapshots are gone too. `snapshots` says how many there are of the disks that were scanned, or `null` if the system does not tell, or if one of those disks was left out. What they hold becomes free when they are gone. macOS removes those of Time Machine by itself, mostly within a day. [`fleet snapshots`](snapshots.md) shows and removes them.

What is not told: `dist`, `build` and other names that a project can also have in Git, the build cache of Docker, a cache that you moved to another place and packages that are gone from where they came from. Fleet cannot know either what you put by hand in `node_modules` or `target`.

## Delete some of it

```sh
fleet disk clean ~/Code/app/target --dry-run
fleet disk clean ~/Code/app/target ~/Code/site/node_modules
fleet disk clean /Users/example/Code/app/target --target laptop
```

**This cannot be undone.** The files do not go to the Trash. You see each folder with its real path, and what it is, its size, how much surely becomes free, its newest change and how to get it back. Then you have to type `yes`. No option leaves that out. An agent can only [pass on your yes](operations.md#pass-on-a-yes) to exactly this list. `--dry-run` shows the same and deletes nothing. The plan with its question and code in one document comes from [`--review --json`](operations.md#in-one-document).

It is an [operation](operations.md) with one step for each folder, at most 200. If one folder is refused, nothing is deleted at all. A [paired computer](pairing.md#what-the-target-allows) looks and deletes itself, and only if its owner allowed that.

**Only on a disk with APFS on a Mac, and only on one with ext4 on Linux.** Fleet refuses every other kind, for the plan too. [What is different on Linux](#on-linux).

### What it refuses

Fleet does not use the last scan for this. It looks at everything in the folder at that moment, once for the plan and again directly before it deletes. One of these is enough to leave the whole folder:

- **It is no suggestion** by [the rules above](#what-can-be-made-or-downloaded-again), or it is a part of one. A folder from `caches` is refused too.
- **It is a link**, or another disk begins there or in it. On Linux also if anything else is mounted there or in it, or if a part of it is mounted at another place too.
- **Git keeps something in it.** Fleet asks every repository around the folder. It also refuses if one of them cannot answer, and if there is one of Mercurial, Jujutsu or Subversion, because Fleet cannot ask those.
- **It is in use**: something in it changed or came there less than 10 minutes ago, or Cargo or another Fleet is busy in it. As long as Fleet is busy with it, Cargo waits.
- **Something in it cannot go**: it is locked, it belongs to another user, it has special access rights, or Fleet may not read or change it. Fleet finds that out before it deletes the first file.
- **Your home folder, the state or configuration of Fleet, or the program itself is in it.**
- **Something is not as it was in the plan**: another folder with that name, or any file that came, went or changed. Give the command again to see what is there now.
- It has more than 2,000,000 files and folders, or a path in it is longer than 1000 bytes.

### What happens during the deletion

- **Links are not followed.** A link in the folder goes, and what it leads to stays. A file that also has a name somewhere else stays there.
- **Everything is compared again directly before it goes.** If something is new or changed, or a folder was moved or replaced, Fleet stops there. The step is `failed`, and says how much it deleted and where it stopped. The same command can go on when nothing in the folder changed for 10 minutes. What is new is never deleted by force.
- **The files by which Fleet knows the folder go last.** So if Fleet is stopped, by Ctrl-C, a crash or a loss of power, the same command deletes the rest. Only at the very end so little can be left, such as an empty folder, that Fleet does not know it any more. It says so. Look at it, and delete it yourself.
- **If the connection to a paired computer is lost**, that computer goes on with what you approved. `fleet reconcile RUN` tells later how it ended.
- **It is `done` if that one folder is not on its disk any more**, wherever somebody moved it. If it was gone before Fleet began and something else has its path now, the step is `blocked`. If the disk is not connected, the step is `unknown`. Linux cannot always tell this: see [below](#on-linux).

`fleet disk` keeps showing the folder until the next `--refresh`, with `gone since then` behind it. The folders around it have `changed since then`. All sizes stay those of the scan, and Fleet does not subtract anything. If something is at that path again, it has `changed since then` too: [how that works](operations.md#lists-from-before-an-operation).

### What you cannot rely on

- **What Fleet cannot see is gone.** That is a file of your own that you put by hand in `node_modules` or `target` and that is in no repository, and a package that is no longer where it came from. Fleet cannot find these. Look at the folder first if you are not sure.
- **A repository that has its files somewhere else.** Fleet finds a repository by a `.git` in one of the folders around it. If you use Git with another folder for that, Fleet does not know. It refuses if the setting `core.worktree` of a repository around the folder leads somewhere else.
- **An edit that hides itself.** If a file has more than one name, Fleet sees a change by the time that somebody wrote in it. It misses one between the plan and the `yes` that puts the old time back.
- **There is a moment between the last look at a file and its deletion**, of some microseconds. Another program that puts a new file under the same name exactly then loses it.
- **Space that becomes free.** Fleet says "at least" only for what nothing else has. The plan names the rest apart, because files somewhere else can share that. If the disk has [snapshots](snapshots.md), what they hold becomes free only when those are gone. Fleet knows how many there are and not what each one holds, so the plan says that it can take until then, and not that it will. With a snapshot, a file that had a clone once counts as shared, also if only the snapshot has the rest. So the real number can be higher. Fleet does not measure afterwards how much it was, because other programs use the disk too.
- **Two folders that share files.** If you delete both in one command, the second one can be `blocked`, because a file in it changed when its other name went. Give the command again.

### On Linux

- **Only ext4.** That is what Ubuntu uses. On btrfs, XFS, ZFS, tmpfs, overlayfs, which containers use, and disks of the network Fleet deletes nothing. The same goes for an old ext4 disk that does not keep when a file was made.
- **Not where one folder has two paths.** With `mount --bind` a folder can be at another place too, and a program can work there. Fleet refuses if it sees that of the folder, of a part of it or of anything around it, also if the whole disk is mounted twice. It looks once more directly before the first file goes. It cannot see what is mounted only for another program, such as for a container. That does not stop it, and what it deletes is gone there too.
- **What came in the folder counts as new**, whatever time it has. If a file in it was copied or unpacked just now, or got other rights, the folder is left alone for 10 minutes. So it is if a file in it got or lost another name, as when pnpm installs the same package somewhere else. Moving or renaming the folder itself does not count, because nothing in it changes then. If a deletion stopped halfway, the folders around what went are new in this way too, so the same command has to wait.
- **After a crash at the very end it can be `unknown`.** On a Mac Fleet can look for the folder everywhere on its disk. Linux lets only root do that. So if Fleet was stopped after the folder went and before it wrote that down, or if somebody else moved or deleted it during the deletion, Fleet knows only that it is not at its path. It says so and never calls that `done`. Nothing else has to be done.
- **Space that becomes free.** ext4 has no snapshots and no clones, so `at_least_freed_bytes` is everything without another name outside.

With `--json` you get the same documents as for [stopping a container](services.md#json). A step is `{"clean-folder":{…}}` with `asked`, `path`, `category`, `way_back`, `files`, `folders`, `disk_bytes`, `at_least_freed_bytes`, `snapshots` and `changed_at_ms`, which mean the same as above. `volume` is the ID of the disk, and `contents` a digest of which files there are and when each one changed.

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
| `suggestions`, `caches` | The `largest` ones, at most 500 and 50. `others` is how many more there are, and `others_disk_bytes` how large those are. `at_least_freed_bytes` is for all of them together |
| `snapshots` | See [above](#what-can-be-made-or-downloaded-again) |
| `changes_since_scan` | Whether [Fleet changed something after the scan](operations.md#lists-from-before-an-operation). Left out by a Fleet from before version 1.1 of this document |

Each suggestion has a `category`, `path`, `total`, `linked_elsewhere_bytes`, `at_least_freed_bytes` and `way_back`. `device` and `inode` say which folder it was at the time of the scan; a disk can get another number when it is connected again, so never decide with these what to delete. Further, `changed_at_ms` is the newest change of anything in it, and `why` is a sentence for people.

Each root has a `total`, and in `largest` its 10 largest folders, which have the same fields, three levels deep. `rest_disk_bytes` is everything else in it: files, and smaller folders. So the `disk_bytes` of `largest` plus `rest_disk_bytes` are exactly those of `total`. A folder with less than 0.5% of everything is always in the rest.

A root, a folder, a suggestion, a cache or one of the `largest_files` that is not as it was any more has [`since_scan`](operations.md#lists-from-before-an-operation). It is left out if Fleet did nothing to it.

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
