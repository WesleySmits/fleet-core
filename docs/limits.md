# Limits

Fleet has to stay fast and small, also with many skills. These limits are fixed in [`benches/limits.rs`](../benches/limits.rs). A change that breaks one fails its check.

| Row | What it means for you | Limit |
|---|---|---|
| B1 | `fleet status` shows the stored measurement at once | 95 of 100 runs within 75 ms |
| B2 | `fleet plan` for one skill, with 134 pinned packages, does not make you wait. The skills folder stays as it is | half of the runs within 102 ms, 95% within 200 ms |
| B3 | Repeating something that is done costs little, and no link, release or record is written again | 95% within 250 ms |
| B4 | One skill of 5 KiB goes to a second computer over one connection | 95% within 2 s, always at most 128 KiB up and down together, and exactly one connection |
| B5 | `fleet status --all --refresh` shows all your computers soon, also if one of them says nothing | 95% within 2.5 s if all answer. With a silent one: the others always within 2.5 s, and all of it always within 5 s |
| B7 | `fleet status`, `fleet plan` and `fleet projects` with the largest list need little memory, and no process of Fleet stays behind | always at most 64 MiB |
| B8 | `fleet status --all` shows 101 computers with a full day of history at once, also while one of them does not answer to somebody else | 95% within 150 ms |
| B8 | `fleet projects` shows a stored result of the largest size at once, also while somebody else looks and waits for a project that gives no answer | 95% within 150 ms |
| recovery | After a crash, `fleet reconcile` settles the run quickly | 95% within 1 s |

## Measure it yourself

```sh
cargo build --locked --release
FLEET_PROGRAM=target/release/fleet cargo bench --locked --profile dev --bench limits
```

Put `-- B1 recovery` after the second command to measure only these rows. The second command alone, as `cargo bench --bench limits`, also works, but it puts a slightly different program in `target/release`, so do not ship that one. `FLEET_PROGRAM` can be any program.

It takes about three minutes after the build and needs `ssh`, `sshd` and `/usr/bin/time` (on Linux the package `time`). Everything happens in temporary folders with invented skills. Your own skills, state and SSH settings are not used, and nothing listens for other computers.

The exit code is 1 if a limit is broken, and the last lines name it with the measured and the allowed value. A wrong answer also counts as broken, however fast it was. If you stop it with Ctrl-C, its temporary folders stay behind: at most some 25 MB with invented skills and throwaway keys, which nothing uses any more.

## What is measured

A time is from the start of the program to its end, with only the variables that Fleet needs. One run goes first and does not count. Then there are 100 runs, or 30 for B4 and `B5.fresh`, or 10 with a silent computer.

- **B2** plans a skill that requires another one. Neither is installed yet. A plan looks whether the files of a package are there. It does not read what is in them, because `fleet apply` does that.
- **B3** has three rows. `B3.run` gives `fleet apply RUN` again for a run that was finished before. That only reads its journal and plan. `B3.select` is the more common case: `fleet apply --target … --select …` while everything is right already. That reads the configuration and checks every file of the skill that is installed. `B3.large` does the same for a package of 6.5 MB.
- **B4** is a whole `fleet apply --target … --select …`: connect, plan, ask, send and install. The `yes` comes at once, so the time to read the plan is not in it. Every run brings a new version that replaces the one before. The skills folder there also holds an instruction file and a link of somebody else, and both have to stay as they are. The bytes include everything that `ssh` adds. Pairing is not in it.
- **B5** has this computer and another one behind `ssh`, both of which measure for a full second. `B5.fresh` is the whole command. For the other two rows there is a third computer that accepts the connection and never says anything. `B5.healthy` is the time until another process, which only reads what is stored, has the new values of the two that work. `B5.silent` is the time until the command has given up the third one and ended. The limits of these two are for every run, because 10 are too few for "95 of 100".
- **B8** has two rows. `B8.status` shows what is stored about this computer and 100 others, which is the most that a configuration can have. A fifth of them had failures. In the meantime a `--refresh` in another process waits for a computer that accepts the connection and says nothing. Every value and every step of every history is compared with what was stored. Only for the computer that does not answer, the failures are not compared, neither those of the values nor the steps in which one happened, because that `--refresh` adds its own. `B8.projects` shows one project with as many checkouts as fit in one document, and as many preferences as there can be. In the meantime a `--refresh` waits for a Git that gives no answer. The whole answer is compared with what was stored.
- **recovery** kills `fleet apply` from outside, later and later after the `yes`. Only runs that `fleet inspect` calls unfinished count, at least 30. Afterwards both links have to be there and lead to the right release, or neither. Everything else in the skills folder and all other records of owners have to be as they were. The last column says in which state the runs were when they were killed.

## What it does not say

- **Your computer.** A slow disk, a virus scanner or other work can make every number higher.
- **Your network.** Both sides of B4 and B5 are on one computer. A real connection adds its own delay to every question and answer.
- **The first time.** Only repeated runs count, when the system has the files in memory already.
- **Many computers.** B5 has three. A test has a hundred, of which 98 are silent, and only proves that they do not wait for each other. On the Mac below, `fleet status --all --refresh` took at most 4.3 seconds with these, two at the same time 5.6 and three 6.7, because all of them wait for the same disk.
- **Large packages on their way.** B4 sends 5 KiB. No limit says how long an installation of 6.5 MB takes, or how much memory `fleet apply` needs.
- **A loss of power.** The recovery row kills the program, not the computer.
- **Every moment of a crash.** The kills come at random steps, and most hit the early ones. The tests cover each step, without measuring time.

## Measured

Apple M1 with 8 cores, macOS, 22 December 2026, with nothing else to do than a normal desktop (load 2.9). The second pair comes from the Linux runner of the check, with 2 cores. B5 and B8 are from a day later (load 4.0 and 9.5), and were not measured on Linux yet. `B8.projects` is from the same Mac while it was very busy with other work (load 19.4); `B8.status` took 52.5 and 87.0 ms then. `B7.projects` is from an Apple M3 Pro (load 3.9), where `B8.projects` with all preferences took 16.5 and 18.0 ms.

| Row | Mac: median | 95% within | Linux: median | 95% within |
|---|---|---|---|---|
| B1 | 2.7 ms | 3.5 ms | 0.9 ms | 0.9 ms |
| B2 | 27.5 ms | 30.6 ms | 9.8 ms | 10.3 ms |
| B3.run | 5.5 ms | 6.3 ms | 1.7 ms | 1.7 ms |
| B3.select | 15.5 ms | 16.7 ms | 9.1 ms | 9.4 ms |
| B3.large | 26.6 ms | 30.4 ms | 20.1 ms | 20.7 ms |
| B4.time | 297.5 ms | 336.1 ms | 264.2 ms | 266.3 ms |
| B4.bytes | 18.7 KiB | 18.7 KiB | 18.2 KiB | 18.2 KiB |
| B4.connections | 1 | 1 | 1 | 1 |
| B5.fresh | 1115 ms | 1215 ms | | |
| B5.healthy | 1115 ms | 1265 ms | | |
| B5.silent | 4527 ms | 4568 ms | | |
| B7.status | 2.5 MiB | 2.5 MiB | 3.9 MiB | 4.0 MiB |
| B7.plan | 6.0 MiB | 6.0 MiB | 5.4 MiB | 5.4 MiB |
| B7.projects | 19.7 MiB | 25.0 MiB | | |
| B8.status | 23.9 ms | 26.1 ms | | |
| B8.projects | 42.1 ms | 69.9 ms | | |
| recovery | 42.4 ms | 83.8 ms | 4.1 ms | 7.4 ms |
