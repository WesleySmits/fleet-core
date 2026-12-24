# Fleet Core

An open source control centre for developers to manage their computers, development environments and AI agents from one command line.

Fleet Core is in early development. Nothing here is ready for use yet.

## Install

There is no release yet. From the first one on, this line installs Fleet, and the same line brings it up to date:

```sh
curl -fsSL https://github.com/WesleySmits/fleet-core/releases/latest/download/install.sh | sh
```

It runs on Macs with Apple Silicon and on Linux x86-64. [What it does, how to check it and how to remove Fleet](docs/verify.md).

## Build

Fleet is one program without a runtime, service or account. You can also build it yourself, with Rust 1.99:

```sh
cargo build --release
target/release/fleet version
```

`ci/package.sh` packs the program for another computer.

## Configure

[The configuration](docs/configuration.md) says which skills go to which computer. Check the example:

```sh
target/release/fleet config check --config examples/local/fleet.toml
```

## Place your skills

Put a skill in the `skills` folder next to `fleet.toml` and name it there, or edit one that is there already. `fleet sync` then updates `fleet.lock` and makes every computer [as the configuration says](docs/sync.md). It asks nothing: what is in `fleet.toml` and those folders is the permission. `fleet rollback` with the ID that it gives puts the computers back as they were. `fleet remove` [takes one skill away again](docs/sync.md#remove-a-skill), everywhere at once.

```sh
target/release/fleet sync
```

`fleet sync` also places [general instructions for AI agents](docs/sync.md#general-instructions). You keep one text next to `fleet.toml`, with a part for one program or computer where you want that, and each program gets it under the name that it reads: `CLAUDE.md`, `AGENTS.md` or `GEMINI.md`.

## Look first, one skill at a time

`fleet plan` shows what would change to install a skill, and `fleet explain` says why a skill is or is not there. Neither changes a skills folder. `fleet apply` shows [the plan](docs/plan.md) again, asks for a `yes` and [carries it out](docs/apply.md). `fleet inspect` says what a run did and what is there now. [`fleet rollback`](docs/recovery.md) puts back what a run changed, and `fleet reconcile` finishes a run that was interrupted.

```sh
target/release/fleet plan --target desk --select skill:example/format-note
target/release/fleet explain desk skill:example/format-note
target/release/fleet apply 65e814b7
target/release/fleet inspect 65e814b7
target/release/fleet rollback 65e814b7
```

## Look at this computer

`fleet status --refresh` measures processor, memory and disk use. `fleet status` shows [the last measurement](docs/status.md) and how old it is.

```sh
target/release/fleet status --refresh
```

[`fleet processes`](docs/processes.md) shows which programs use the processor and the memory.

[`fleet services`](docs/services.md) shows the background services and Docker containers, and which of them failed. [`fleet services stop NAME`](docs/services.md#stop-a-docker-container) stops exactly the Docker containers that you name, here or on a paired computer, and reads back that they stopped. [`fleet snapshots delete` and `fleet snapshots free`](docs/snapshots.md#remove-snapshots) remove local snapshots of Time Machine, after you typed `yes`. [`fleet tools update`](docs/tools.md#update-them) lets Homebrew install and update the tools in your configuration, but nothing that a database or a service uses. [All changes like this](docs/operations.md) are planned, checked again and written down.

[`fleet computer`](docs/computer.md) says which computer this is, with its system, model, processor and memory. [`fleet snapshots`](docs/snapshots.md) shows the snapshots that Time Machine and others keep on the volumes of a Mac. [`fleet tools`](docs/tools.md) shows which of your development tools are missing, outdated or from somewhere else. These and [all other commands that look](docs/readers.md) change nothing, also work for a paired computer with `--target`, and say what they could not read.

[`fleet projects --refresh`](docs/projects.md) finds your Git projects with all their checkouts, and shows which have work that is not committed or pushed, or a T3 Code task that waits for you. `fleet projects` shows the last result at once. [`fleet projects park`, `hide`, `pin` and `prefer`](docs/projects.md#choose-what-you-see) say what you want to see of a project, and `fleet projects undo` takes the last one back.

[`fleet disk --refresh`](docs/disk.md) finds out what takes the space on your disks and what of it can be made or downloaded again, and `fleet disk` shows the last result. [`fleet disk clean PATH`](docs/disk.md#delete-some-of-it) deletes such a folder for good, on a Mac: it looks at every file again, shows what goes, and asks for a `yes`.

[`fleet worktrees --refresh`](docs/worktrees.md) says which old Git worktrees can go, how much space they take, and why the others have to stay. `fleet worktrees changes ID` shows what one of them has that is in no commit. [`fleet worktrees save ID`](docs/worktrees.md#move-them-to-a-backup) moves that to a backup, and `fleet worktrees restore BACKUP` puts it back without ever overwriting a file. [`fleet worktrees remove ID`](docs/worktrees.md#remove-one) removes one for good, on a Mac: it looks at everything in it again, shows what goes, and asks for a `yes`. The branch stays.

## Use a second computer

[Pair it](docs/pairing.md) once, and `fleet status --target laptop --refresh` measures that one over your own SSH connection. [`fleet worker`](docs/worker.md) is what answers there: a fixed list of questions, only for the computer that it is paired with.

`fleet status --all --refresh` shows [all your computers at once](docs/status.md#all-computers-at-once) within 5 seconds. One that is off is marked and does not hold up the others. [A program of your own](docs/client.md) can read the same as JSON.

```sh
target/release/fleet status --all --refresh
```

[Bring a skill to it](docs/remote.md) with one command. It shows the plan of the other computer, asks for a `yes`, sends what is lacking and says how it ended. After that, `fleet inspect` and `fleet rollback` find the right computer by themselves. The page also says what to do if the connection is lost halfway.

```sh
target/release/fleet apply --target laptop --select skill:example/format-note
```

## Contribute

Read [the contracts](docs/contracts.md) first, and [how Fleet stores its state](docs/storage.md) before you change a file.

```sh
cargo fmt --check && cargo clippy --all-targets && cargo test --features crash-test
ci/scan.sh && ci/deps.sh && ci/quality.sh
```

GitHub checks a pull request to `main` on Linux only. `ci/macos.sh` runs all tests on a Mac.

`ci/quality.sh` refuses unused code, functions of more than 100 lines, and functions that are written twice. The first time it installs `cargo-dupes` in the `target` folder.

`ci/scan.sh` reads the whole Git history and refuses home folders, email addresses, keys and private network addresses. Use `example` names in code, tests and commits.

[Fixed limits](docs/limits.md) say how fast and how small Fleet has to stay, and `cargo bench --bench limits` measures them on your computer.

## License

[MIT](LICENSE)
