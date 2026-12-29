# Fleet Core

Fleet keeps the skills and general instructions of your AI tools the same, in Claude Code, Codex and Antigravity, and on all your Macs. It also shows what is on those computers and cleans up safely.

You write a skill once, and every tool on every computer has it. Whatever Fleet replaced, it can put back.

It is one program, used from a terminal or by your agent. There is no account, server or database, no open port, and nothing that keeps running. Only if you ask for it, the system [measures your computer every minute](docs/monitor.md).

## Begin

Install the [latest stable release](https://github.com/WesleySmits/fleet-core/releases/latest) on an Apple Silicon Mac (macOS 11 or later) or on x86-64 Linux (glibc 2.34 or later). Paste this block into Bash or Zsh.

```sh
installer=$(curl -fsSL https://github.com/WesleySmits/fleet-core/releases/latest/download/install.sh) &&
  sh -c "${installer:?Empty installer}" &&
  ~/.local/bin/fleet share
```

In a new terminal, run `command -v fleet`. Use the shorter `fleet` commands below only if it points to `~/.local/bin/fleet`. Otherwise, keep using the full path.

`fleet share` finds the AI tools on this computer and the skills and instructions that they have. It shows what it would do and changes nothing before your `yes`. Your own folders are kept, and `fleet rollback` puts them back. If your tools have different general instructions, each keeps its own until you choose one text.

Do this on one computer. The others come with [`fleet add`](#another-computer), which you run on this same one.

[What the installer does, how to check it and how to remove Fleet](docs/verify.md) · [More about `fleet share`](docs/share.md)

## Or let your agent do it

Give your agent this:

> Read https://raw.githubusercontent.com/WesleySmits/fleet-core/main/skills/fleet/SKILL.md and set up Fleet for me.

It shows you the same list and waits for your yes. After that every tool has the skill `fleet`, so you can just ask: "share this skill with all my computers", "undo that", "which worktrees can go?"

Fleet takes a yes from an agent only for exactly the list that it showed. It cannot check that you saw it. [How that works, and what it does not protect against](docs/operations.md#pass-on-a-yes).

## Every day

| You want to | Command |
|---|---|
| Share a new skill | `fleet share` |
| Change a skill or the instructions | Edit it in `~/.config/fleet`, then [`fleet sync`](docs/sync.md) |
| Do that in only some places | [`fleet sync --only COMPUTER/TOOL/OWNER/NAME`](docs/sync.md#only-some-of-it) |
| Take a skill away everywhere | Take it out of the profile in `~/.config/fleet/fleet.toml`, then [`fleet remove OWNER/NAME`](docs/sync.md#remove-a-skill) |
| Undo any of these | `fleet rollback ID`, with the ID from the answer. Put your file in `~/.config/fleet` back too, or the next `fleet sync` does it again |

## Another computer

```sh
fleet add alice@laptop.example.com
```

Give what you would type after `ssh`. After one `yes` that computer has Fleet and all your skills. If `ssh` does not work yet, Fleet says exactly what to do. [More about pairing](docs/pairing.md)

## See and clean up

These only look, here or on another computer with `--target laptop`:

| Command | Shows |
|---|---|
| [`fleet attention`](docs/attention.md), `--all` for every computer | What needs you, the worst first: full disks, failed services, conflicts, work that is not pushed |
| [`fleet status --all --refresh`](docs/status.md) | How busy and full all your computers are |
| [`fleet worktrees --refresh`](docs/worktrees.md) | Which old Git worktrees can go, and why the others have to stay |
| [`fleet disk --refresh`](docs/disk.md) | What takes the space, and what can be made again |
| [`fleet projects --refresh`](docs/projects.md) | Your Git projects, and which have work that is not pushed |
| [`fleet processes`](docs/processes.md), [`fleet services`](docs/services.md) | What runs |
| [`fleet tools`](docs/tools.md) | Which development tools of your list are missing or outdated |
| [`fleet inventory --target ID`](docs/inventory.md) | Whether the skills and instructions of a computer are as you want them |
| [`fleet snapshots`](docs/snapshots.md) | The snapshots of Time Machine that take space |

[`fleet monitor start`](docs/monitor.md) has the system measure this computer every minute, also while nothing of Fleet is open. `fleet monitor` shows whether it does, and `fleet monitor stop` ends it.

Fleet looks for projects and their worktrees in `~/Projects`. [Name other folders](docs/configuration.md#projects) in `fleet.toml`.

`worktrees remove`, `disk clean`, `snapshots delete` and `tools update` change something that cannot be undone. Each looks at everything again, shows exactly what goes, and asks first. [The rules for these](docs/operations.md)

`fleet help` has all commands.

## What it does not do

- It does not start, drive or watch agents.
- It does not manage MCP servers, settings or limits of AI tools, or the skills inside your repositories.
- Fleet does not update itself. [Run the installer again](docs/verify.md#install-it) to update it.
- **Mac first.** It needs Apple Silicon. The program also runs on Linux x86-64, and is tested on [Ubuntu 26.04 LTS](docs/verify.md#install-it). There it shares, looks, and removes build folders and worktrees, [only on ext4](docs/disk.md#on-linux). Snapshots are only for a Mac. No other Linux is tested, also not Omarchy. There is no Windows version.
- Fleet looks for no passwords in your skills. Look yourself before you share them or put `~/.config/fleet` in Git. `fleet share --without NAME` leaves a skill out.

## Contribute

Fleet is one Rust program. `cargo build --release` with Rust 1.99 makes `target/release/fleet`, and `ci/package.sh` packs it for another computer.

Read [the contracts](docs/contracts.md) first, and [how Fleet stores its state](docs/storage.md) before you change a file.

```sh
cargo fmt --check && cargo clippy --all-targets && cargo test --features crash-test
ci/scan.sh && ci/deps.sh && ci/quality.sh
```

On Linux, use `cargo nextest run --features crash-test` for the tests, with [cargo-nextest](https://nexte.st/docs/installation/pre-built-binaries/) installed, because one of them needs the computer for itself. They need ext4, and `sudo` without a password.

GitHub checks a pull request to `main` on Linux only. `ci/macos.sh` runs all tests on a Mac.

`ci/quality.sh` refuses unused code, functions of more than 100 lines, and functions that are written twice. The first time it installs `cargo-dupes` in the `target` folder.

`ci/scan.sh` reads the whole Git history and refuses home folders, email addresses, keys and private network addresses. Use `example` names in code, tests and commits.

[Fixed limits](docs/limits.md) say how fast and how small Fleet has to stay, and `cargo bench --bench limits` measures them on your computer.

## License

[MIT](LICENSE)
