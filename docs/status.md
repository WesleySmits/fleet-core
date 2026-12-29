# Status

```sh
fleet status [--target ID [--config PATH]] [--refresh] [--json]
fleet status --history [--target ID [--config PATH]] [--json]
fleet status --all [--config PATH] [--refresh] [--json]
```

`fleet status` shows how much of the processor, memory and disk of this computer is in use, and how old each number is. It shows the last stored measurement. It measures nothing, writes nothing and uses no network.

`fleet status --refresh` measures first, which takes about a second. It needs no configuration.

## Another computer

With `--target` it does the same for a computer in [the configuration](configuration.md) that is [paired](pairing.md) with this one:

- `fleet status --target laptop --refresh` connects over SSH and lets that computer measure itself. Only this computer stores the answer. It takes at most 5 seconds, also if the other computer is off or says nothing.
- `fleet status --target laptop` shows the stored answer and its age. It makes no connection, so it also works while the other computer is off, and after the pairing has ended.

The time of a value is the moment on this computer just before it connected. So a value can be a little younger than it seems, but never older, whatever the clock over there says.

If the other computer cannot be reached or gives no answer, that is a failed measurement, see below. Without a pairing nothing is asked or stored: `not-paired`, exit code 4.

A target with `transport = "local"` has to be this computer, and shows the same as without `--target`.

## All computers at once

`fleet status --all --refresh` measures this computer and all targets of [the configuration](configuration.md) at the same time. It takes at most 5 seconds, however many of them are off. With many computers, several of these commands at the same time can take longer, because all answers wait for the same disk:

```
desk (this computer)
  CPU     12.3%                                  ·······▂▂▃▃▂▆▁▁▂▂█▃▂▁▁▁▂
  Memory  14.2 of 16.0 GiB (88.7%)               ·······▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇█
  Disk    180.4 of 228.2 GiB (79.0%)             ·······▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇
  measured 0 s ago
laptop
  CPU     5.0%                              OLD  ▁▁▁▁▁··········▂▂▂▂xxxxx
  Memory  4.0 of 16.0 GiB (25.0%)           OLD  ▃▃▃▃▃··········▃▃▃▃xxxxx
  Disk    100.0 of 400.0 GiB (25.0%)        OLD  ▃▃▃▃▃··········▃▃▃▃xxxxx
  measured 5 h ago. The last attempt, 4 s ago, failed: laptop gave no answer within 4.5 s
Last 24 hours, the highest of each: ▁ 0%, █ 100%, · nobody measured, x no value.
```

- Each computer appears as soon as it is known, so one that is off does not hold up the others. Its answer is also stored at that moment, and another `fleet status --all` can show it before this one has ended.
- **`OLD`** means that a value does not say how the computer is now: the last attempt failed, the value is more than 30 seconds old, or nobody can tell its age.
- Behind each value is [the last day](#the-last-day), one character for each hour with the highest value in it. The last one covers the past 45 to 60 minutes, because it ends in the current quarter of an hour. The scale is always from 0 to 100%, so computers can be compared. Here nobody measured `laptop` for ten hours, and in the last five it gave no answer.
- `error` is there for a computer that could not be asked, for example because it is not paired. The values from before are still shown if there are any.
- This computer is always the first, also if the configuration has no target for it. A target with `transport = "local"` that is another computer gets the error `wrong-target` and no numbers. As long as nothing on this computer says which target it is, the first one by name counts.
- With many computers each gets a little less than 4.5 seconds, because storing all outcomes takes time: 2.1 seconds with a hundred. The message tells the real number.
- An SSH server refuses some connections if more than ten begin at once, and those computers are then `not-reachable`. If you have that many behind one host, raise `MaxStartups` in the `sshd_config` there, for example to `100`.

Without `--refresh` it shows what is stored for all of them, by name, and makes no connection.

The exit code is 1 if you gave `--refresh` and at least one value of one computer was not measured now. A problem with only the history does not change it. Without `--refresh` it is 0, also if a computer has an `error`.

## What the numbers mean

| | Linux | macOS |
|---|---|---|
| **CPU** | Share of one second that the cores, all together, were not idle. Waiting for a disk counts as idle, time taken by other virtual machines as in use | The same: user, system and nice time against idle time |
| **Memory** | `MemTotal` minus `MemAvailable` | App memory (internal minus purgeable pages), wired memory and compressed memory, which is close to "Memory Used" in Activity Monitor |
| **Disk** | The volume that holds the home folder (`HOME`): its size minus what is free to this user | The same. Space that macOS could free by itself counts as in use. All volumes that share a disk count together |

Limits on a container are not looked at. macOS sometimes repeats numbers that are up to a second old.

## When a measurement fails

The old value stays, with its own time. Fleet says that it is old, and when and why the last attempt failed. The other values are not affected. The next success removes the failure from the values, and [the last day](#why-values-are-missing) keeps why it was.

`--refresh` ends with exit code 1 if the last attempt failed for at least one value, and prints everything it knows. If the result cannot be stored, for example because the disk is full, it prints only that error. Without `--refresh` the exit code is 0, because showing what is stored worked.

## The last day

Every `--refresh` that stores a measurement also adds it to the history of that computer, whichever command or program asked for it. Fleet starts nothing by itself, unless you ask for that with [`fleet monitor start`](monitor.md). **So there are only values from moments at which somebody or something ran a refresh**, and a day without one is an empty day.

The history is one day in 96 steps of 15 minutes. They start at whole quarters of an hour in UTC, and the last one is the current one. Each step keeps:

- the highest value measured in it for processor, memory and disk, as a part of the whole. A short peak stays visible, and a quiet moment after it does not hide it
- whether an attempt in it failed for at least one value

A measurement counts at the time that it was made, also if it is stored later. What is older than a day is dropped, and so is what lies in the future after the clock was set back. The size does not grow with the number of refreshes. What this leaves out is in [the averages](#averages-and-the-last-hour).

A new [pairing](pairing.md) under the same name starts an empty history.

`fleet status --all` shows the history. Without `--all` or `--history` it is not even read. If `--refresh` cannot add to it, the values are stored and shown all the same, and the text says so. If the values themselves could not be stored safely, Fleet tells only that, and the history can lack this measurement.

## Averages and the last hour

```
$ fleet status --history --target laptop
Target: laptop
Last hour
  CPU     average 12.3% of 118, highest 80.1% 3 min ago
  Memory  average 71.0% of 118, highest 74.9% 41 min ago
  Disk    average 79.0% of 118, highest 79.0% 59 min ago
Last 24 hours
  CPU     average 9.8% of 1204, highest 97.2% 5 h ago
  Memory  average 69.5% of 1204, highest 88.7% 6 h ago
  Disk    average 78.8% of 1204, highest 79.0% 59 min ago
An average is of the measurements that were made, not of all the time.
```

`fleet status --history` shows one computer in more detail: this one, or another one with `--target`. Like `fleet status` it shows what is stored, measures nothing and makes no connection. So it cannot be used with `--refresh` or `--all`.

Every `--refresh` also keeps, for the same 96 steps of 15 minutes and for the last 60 minutes in steps of one minute:

- **the sum and the number of the values**, which give the average over any number of steps
- **the first moment of the highest value**

**An average is of the measurements that were made.** Each one weighs the same, however long it was until the next. If somebody measured ten times in one busy minute and once in the quiet hour after it, the average is close to that of the busy minute.

Each measurement counts once, in whatever order they are stored. For that Fleet remembers the last 64. One that is stored after 64 newer ones is in no average, because Fleet can no longer tell whether it was counted before. It can still be the highest.

An average is unknown for a step that was only measured by a Fleet that did not keep this yet. It is never taken from the highest value. If a newer and an older Fleet both add to one computer, the older one adds only to the highest values and the failures of the day. So the average is that of the other measurements, and if the older one measured the highest value, its moment is unknown. The last hour lacks what it measured. The same is true for one measurement if a refresh is interrupted between storing the day and the averages, and for a moment during each refresh.

If the clock was set back, the averages of the current step start again, because what was measured at a later time cannot be taken out of a sum.

## Why values are missing

`fleet status --history` also says why there are gaps in the last day, as far as anything proves it:

```
Failed measurements
  CPU, memory, disk, first 5 h ago, last 3 h ago: no connection with laptop
laptop slept 6 h in all between 11 h ago and 4 h ago.
```

- **A failure stays known after the next success.** For each quarter of an hour, Fleet keeps every kind of error with the first and the last time, which of the three values it was about, and the last message. Values that failed for different reasons have a failure each. There can have been a success in between. The text puts equal ones together.
- **An empty step without a failure was not measured.** Fleet does not guess why: nobody asked, the computer was off, or it slept.
- **It only says that a computer slept if that computer counted it itself.** The system counts how long it slept since it started. At each measurement of its own that is stored, Fleet compares this with the one before. So it knows how long the computer slept between these two, but not exactly when, and it counts from one minute. It says nothing about a time before the first measurement or in which the computer started again. It also leaves out what cannot be right because somebody set the clock, and what the clock here has not reached yet. A virtual machine does not count it when the computer below it sleeps.
- **What another computer counted and what failed there** comes with [what it measured itself](#what-another-computer-measured-itself). So why `laptop` could not be reached for an hour is known after `laptop` measured itself again and told that. What failed there has a list of its own, because it is something else than a failed attempt from here.
- **It has a most size.** Fleet keeps the newest 200 failures and 200 times of sleep, with messages of at most 300 characters. If a step has `failed` and there is no reason, an older Fleet measured it, it was one of more than 200, a file of that day was damaged and started again, storing was interrupted, or that computer is no longer paired.

## What another computer measured itself

A computer that is [measured by itself](monitor.md), or on which somebody runs `--refresh`, has a last day of its own. This computer asks for it along with a measurement, over the same connection, so it can fill in what it missed while it could not reach the other one. There is nothing to turn on.

`--all` and `--history --target` show both together. `--history` says so in a line of its own:

```
This includes what laptop measured itself, as it told 2 min ago.
```

- **It is asked at most once in 5 minutes,** also if several refreshes run at the same time or the answer did not come. The answer is always the whole last day with its averages, so nothing is lost in between, but what it measured since is not shown yet. If the two find each other again within those 5 minutes, the gap stays until a `--refresh` after them. Nothing older than a day comes.
- **Nothing counts twice.** The answer is kept apart from what was measured from here, and the next one replaces it as a whole. When the other computer answers a `--refresh`, it does not add that measurement to its own history.
- **A gap stays a gap.** If neither measured, such as while the other one slept, that part is empty.
- **An average is of the measurements of both.** A quarter of an hour in which both measured has the measurements of both.
- **The time is that of the clock there.** If the two clocks are more than a minute apart, the answer is refused, because it would end up at the wrong time. With less, a moment can be up to a minute later than the clock here.
- **It belongs to one [pairing](pairing.md).** After a new one under the same name, nothing of the old one is shown. Nothing of it is shown either while the file of the pairing is not there.

The measurement itself is stored before this question, so whatever goes wrong with it changes nothing about that. What was told before stays, and `--history` says why there is nothing newer. A Fleet before 0.5.0 on the other computer does not know the question. `--all` does not mention that: it just has less in its history. Only if the question or the answer could not be stored safely, that is its `history_error`.

## When the stored file cannot be used

- **Damaged:** `fleet status`, with or without `--target`, reports an error with exit code 3 and shows no numbers. `--refresh` replaces the file and says once that the old values are gone.
- **Written by a newer version of Fleet:** both report `unsupported-version` with exit code 3 and leave the file alone.

The history has a file of its own with the same two rules, but it never keeps the values from being shown. `--refresh` replaces a damaged one and says once that it starts again. It leaves one of a newer version alone. The averages have a third file with the same rules, and [the reasons for gaps](#why-values-are-missing) a fourth. If one of these three files cannot be used, `fleet status --history` reports an error. If the averages do not belong to the history, because it was damaged or an older Fleet began a new one after a new pairing, they start again too. If only the values are damaged, the text shows no history either, but the JSON has it.

With `--all` this is the `error` of that one computer, or its `history_error`, and the others are shown as always.

## Clocks and simultaneous measurements

Several refreshes may run at the same time. The newest attempt wins, whichever finishes last. On this computer, one that starts while another one measures waits for it and shows what that one measured.

If the clock was set back after a measurement, its age is unknown, and Fleet says so. Once the clock has passed the old time again, Fleet can no longer see this, unless the last attempt failed at a time before that of the value. A new measurement always replaces a value whose time lies in the future.

## JSON

A `fleet.status` document has `now_ms`, `lost` (why old values are gone, or `null`), and `cpu`, `memory` and `disk`. Each of these three has:

- `reading.last_good`: `value` and `measured_at_ms`, or `null` if there never was a value. The value for `cpu` is a whole number from 0 to 10000, in steps of 0.01%. The others have `used_bytes` and `total_bytes`.
- `reading.failure`: `error` and `failed_at_ms`, or `null` if the last attempt worked.
- `age_ms`: the age of `last_good`, or `null` if there is none or it is unknown.

A `fleet.overview` document, from `--all`, has one `now_ms` and a list `computers`. Each of these has:

- `target`: its name, or `null` for this computer if the configuration has none. `is_here` is `true` for this computer only, and `is_local` for a target with `transport = "local"`.
- `error`: why it could not be asked, or why what is stored about it cannot be used, or `null`. A computer that was asked and gave no answer has a `failure` at each value instead.
- `lost`, `cpu`, `memory` and `disk` as above. Each of the three also has `is_current`, which is `true` if the value says how the computer is now. A value that is there and not current is `OLD` in the text.
- `history`: the last day. If nobody ever measured, it is a day without values.
- `history_error`: what is wrong with the history, or `null`. It says nothing about the values. With an `error` it can be `null` although the history lacks this measurement.

A `history` has:

- `start_ms`, when the first step starts, and `step_ms`, how long each takes. There are 96, and `now_ms` is in the last one.
- `cpu`, `memory` and `disk`: the highest share in each step, from 0 to 10000 in steps of 0.01%, or `null` if there is none.
- `failed`: for each step, `true` if an attempt gave no value for at least one of the three. So `null` with `false` means that nobody measured, and `null` with `true` that somebody tried.

A `fleet.status-history` document, from `--history`, has:

- `now_ms`, and `since_ms`: the first measurement that the averages, moments and minutes know of, or `null` if there is none. What was measured before it is only in the highest values and `failed` of `day`.
- `day`, 96 steps of 15 minutes, and `hour`, 60 steps of a minute. Both have `start_ms`, `step_ms` and `failed`, like a `history`, and `now_ms` is in the last step.
- `cpu`, `memory` and `disk` in each of these, with four lists that have one value for each step:
  - `highest`: the highest share, or `null`. In `day` it is the same as in the `history` of `fleet.overview`.
  - `highest_at_ms`: the first moment of it, or `null` if there is none or nobody knows.
  - `sum`: all shares that count for the average, added up.
  - `count`: how many those are. If it is 0, the average is unknown.
- `from_there`: what of all this [the other computer measured itself](#what-another-computer-measured-itself), or `null` for this computer, for one that was not asked yet, and if what it told belongs to another pairing than the one of now, or there is none. If the file with it cannot be read, it is there with that `error`. Added in version 1.1 of the document, in Fleet 0.5.0.
  - `read_ms`: when it told that last, on the clock of this computer, or `null` if it never did.
  - `since_ms`: the first of its measurements that the averages know of, or the start of the last day if that one was earlier. `null` if there is none.
  - `error`: why the last question gave nothing newer, or `null`. While the first question is still under way, or if it was interrupted, `read_ms` is `null` too.
  - `failures`: why its own attempts failed, in the same form as below.
- `failures`: why attempts from this computer gave no value in [the last day](#why-values-are-missing), from old to new. Each has `first_ms` and `last_ms`, which are in the same step of `day`, `cpu`, `memory` and `disk`, which are `true` if at least one of these attempts did not measure it, and the `error` of the last one. Added in version 1.2 of the document, in Fleet 0.5.0, together with those in `from_there` and with `slept`.
- `slept`: when the computer slept, from old to new. It slept `slept_ms` in all at some time between `from_ms` and `until_ms`. The first can be from before the last day. An empty list does not prove that it was awake.

[Build a program on Fleet](client.md) says what each combination means. A document has room for 1 MiB. If a hundred computers have such long errors that they do not fit, every message is cut to 300 characters and ends with `…`.
