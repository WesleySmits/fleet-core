# Measure this computer by itself

```sh
fleet monitor [--json]
fleet monitor start [--json]
fleet monitor stop [--json]
fleet monitor once [--json]
```

[The history](status.md#the-last-day) only has values from moments at which something measured. After `fleet monitor start` the system measures this computer every minute, also while no app that uses Fleet is open or installed. It is off until you start it, and each computer has its own: run the command on that computer.

**Nothing keeps running.** `launchd` on a Mac, or `systemd` on Linux, starts `fleet monitor once`. That takes about a second: it measures the processor, memory and disk as `fleet status --refresh` does, stores the values in the same place, and ends. It uses no network, needs no configuration and no administrator, and other computers are not measured.

`fleet monitor` changes nothing. It shows whether it is on, which program the system starts and when this computer was measured last. The exit code is 1 if something is wrong.

## Sleep, and when you are logged out

It does not wake the computer or keep it awake. While the computer sleeps there are no measurements, so the history has a gap there, and Fleet never fills one with values that nobody measured. If the computer falls asleep during a measurement, nothing of that one is stored. Awake, two measurements can be a few seconds more than a minute apart, so now and then a minute of [the last hour](status.md) has none.

It works for your user:

- **On a Mac** while you are logged in on the screen, also if the screen is locked. After a restart it goes on when you log in. Start it in a terminal on that Mac: without a login on the screen macOS refuses, and Fleet says `not-reachable`.
- **On Linux** while you have a session of `systemd`. A computer without a screen often needs `loginctl enable-linger`, which lets your services run without a login. Fleet shows what is so, and does not change it.

## Other programs that measure

An app that shows live values can go on with `fleet status --refresh`. If anything measured this computer less than 40 seconds ago, `fleet monitor once` leaves that measurement out. If one starts while the other is busy, it waits and uses what that one measured, so nothing is measured twice.

## On your other computers

A paired computer that asks this one for a measurement also asks, at most once in 5 minutes, for [the last day that this one measured itself](status.md#what-another-computer-measured-itself). If that answer comes, it fills what this one measured in that day while the other was off or could not reach it.

## What it puts on the computer

| System | Files |
|---|---|
| macOS | `~/Library/LaunchAgents/fleet-core.monitor.plist` |
| Linux | `fleet-monitor.service` and `fleet-monitor.timer` in `~/.config/systemd/user`, and the link that `systemctl enable` makes for the timer. If your session of `systemd` has another `XDG_CONFIG_HOME`, it does not look there, so a start fails and leaves nothing |

macOS can show a message that a background item was added, and lists it in System Settings under Login Items. If you turn it off there, macOS does not start it, and Fleet cannot see that. The age of the last measurement shows it.

The last line of each file has the digest of what is above it. `start` and `stop` only touch files for which that is right. If another program made one of them, or somebody changed it, they say `not-managed` and leave everything as it is. The same goes for a job with one of these names that the system has from another file.

The files have the full path of the program that you ran `start` with. An update by [the installer](verify.md) keeps that path. If you move the program, `fleet monitor` says that it is gone, and another `start` with the new one solves it. What the system starts uses the same state folder as that `start`, whatever `FLEET_HOME` or `XDG_STATE_HOME` it has itself.

If a start fails, Fleet removes what it had made. If one was interrupted, the state is `incomplete`: `start` finishes it, and `stop` removes the rest. A temporary file whose name starts with `.tmp-` can stay in that folder, and nothing starts it. **Run `fleet monitor stop` before you delete the program.** What was measured stays.

## JSON

[`fleet.monitor`](../tests/client/monitor.json) is the answer to all but `once`:

| Field | Meaning |
|---|---|
| `state` | `on`, `off`, `incomplete`, `foreign` (something that Fleet did not make has its place) or `unknown` (the system does not say) |
| `every_ms` | The time between two measurements when it is on |
| `program` | What the system starts, or `null` |
| `needs_login` | Whether it stops when you log out. `null` if nobody can tell |
| `last_ms` | The last attempt to measure this computer, by whatever asked for it, or `null` |
| `problem` | An error if the state is not `on` or `off`, or if the program is gone |

`on` says that the system has the job, not that a measurement worked: look at `last_ms` for that.

[`fleet.monitor-run`](../tests/client/monitor-run.json) is the answer to `once`. `outcome` is `measured`, `recent` (left out, because of another one just before) or `slept`. A value that could not be measured is stored as a failure, and that is also `measured`. The exit code is 1 if `history_error` says that something is wrong with [the history](status.md#the-last-day).
