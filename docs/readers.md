# Commands that look

`fleet computer`, `fleet processes`, `fleet services`, `fleet projects`, `fleet disk`, `fleet snapshots`, `fleet tools` and `fleet inventory` look at what is on a computer. They change nothing there. These rules are for them and for every command like it, and a new one has to keep them.

## What could not be read

A document has one or more sources, such as the processes or Docker. Each one stands alone: if one fails, the others are still there. A source has:

| Field | Meaning |
|---|---|
| `state` | `complete`, `partial`, `absent` or `failed`. [What each one means](client.md#show-what-is-on-a-computer) |
| `read_at_ms` | Just before the reading began |
| `data` | What there is, or `null` if the state is `absent` or `failed` |
| `problems` | Why it is not `complete`: an `error` with a `code` and `message`, and `count`, how often it happened. After 20 different ones, the rest is counted together for each `code` |

- **An empty list means that there is nothing.** If Fleet may not read something, or a program does not answer, the state says so.
- **A list that was cut off is `partial`**, and the document says how much is missing. A document has a largest size, so this can happen on a computer with very much of something. The most important ones come first.
- **A value that is not known is `null`.** Fleet does not guess, and does not show 0.

The exit code is 1 if a source is `failed`, and 0 if it is `partial` or `absent`. If the question as a whole has no answer, there is a `fleet.error` instead.

## Now, or stored

A command that is quick reads everything now and stores nothing. A command that needs long, such as one that reads a whole disk, stores its last result on the computer that it is about. Without `--refresh` it shows that result with its time. The page of each command says which kind it is.

## Another computer

With `--target ID` the same question goes to [a paired computer](pairing.md), and its worker answers with the same code. The document is the same, also its clock: `now_ms` and all other times are from the computer that was asked. Nothing of the answer is stored here. If there is no answer, there is one `fleet.error`, and Fleet does not show an old answer in its place. Its code is mostly `not-reachable`. `not-paired` means that the pairing was taken back, `unsupported-version` that the two versions of Fleet differ too much.

**The pairing is enough to look.** It lets a controller see what its owner can see there, and that was already so, because it can log in as that user. To change something, a controller needs an approval for exactly one plan, see [the worker](worker.md#what-a-controller-can-change).

Connecting gets 30 seconds, and the answer 30 more. For a question that can take longer, such as reading a whole disk, those start again each time that the other computer says how far it is. So a slow disk is not taken for a broken connection, and there is no limit for all of it together. Commands for which this holds say so on their page.

If you stop the command, or take back the pairing, the other computer stops at the next moment that it wants to say how far it is. That is within ten seconds.

## What Fleet leaves out

Some things can hold a secret, such as the arguments of a process. Fleet leaves those out, and the page of the command says so.

Names of files, processes and projects can hold any character. In text Fleet writes control characters out, so that they cannot change your terminal. In JSON you get them as they are.

## Programs that Fleet starts

Most things are read from the operating system directly. Where that is not possible, Fleet starts a program:

- The list is fixed in the code, with the full path of each program. Neither a request, a configuration nor `PATH` can choose another one.
- It gets no input, only the variables that it needs, a limit for the time and one for how much it may print. After either limit it is stopped, and the source says so. What it started itself is stopped with it, unless that made itself independent.
- If it is not on this computer, the source is `absent`. If Fleet may not look whether it is there, that is a failure.
- If you stop Fleet with Ctrl-C in the middle, such a program can go on by itself until it is done.

These are the programs:

| Program | For |
|---|---|
| `/bin/ps`, only on macOS | [Processes](processes.md), [which programs use a worktree](worktrees.md#programs) and [which tools cannot be updated](tools.md#what-is-refused) |
| `/bin/launchctl`, or `systemctl` on Linux | [Services](services.md), and timers on Linux |
| `/bin/launchctl`, or `systemctl` and `loginctl` on Linux | [Measuring by itself](monitor.md) |
| `docker` | [Containers](services.md#if-docker-does-not-answer), and on a Mac [which of them mount a worktree](worktrees.md#programs) |
| `gh` in `/opt/homebrew/bin`, `/usr/local/bin` or `/usr/bin` | [What happened to a pull request](worktrees.md#what-github-knows-about-it), only if you ask for that. It uses the network and its own login |
| `/usr/bin/git` | [Projects](projects.md#how-it-asks-git) and [whether work is merged](worktrees.md#is-the-work-merged) |
| `/usr/bin/sqlite3` | [Tasks of the T3 Code app](projects.md#tasks-of-t3-code) |
| `/usr/sbin/lsof`, on a Mac | [Which programs use a worktree](worktrees.md#programs) |
| `/usr/bin/xcode-select`, on a Mac | Whether Git is there, without opening a window that offers to install it |
| `/usr/sbin/diskutil` | [The snapshots of a Mac](snapshots.md#where-it-comes-from), also to remove one |
| `/opt/homebrew/bin/brew` or `/usr/local/bin/brew` | [Development tools](tools.md#what-homebrew-knows), also to [update them](tools.md#update-them) |
| `/usr/bin/tmutil` | [Letting macOS remove snapshots](snapshots.md#let-macos-choose-free) |
