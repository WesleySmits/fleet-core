# Contracts

What programs can rely on, and what every change to Fleet has to keep. To build a program that shows your computers, start with [Build a program on Fleet](client.md).

## JSON documents

With `--json` a command prints exactly one document on one line to standard output, also when it fails. Without `--json`, errors go to standard error. [`fleet worker`](worker.md) has no `--json`: its answers are such documents already, each with its length in front.

```json
{"data":{"platform":"macos-arm64","program":"0.5.0","protocol":1},"schema":"fleet.version","version":{"major":1,"minor":0}}
```

- **`major`** changes when an existing reader would misunderstand the document. Fleet refuses every major version it does not know.
- **`minor`** changes when a field is added. Readers of Fleet's output should ignore fields they do not know.
- **Fleet itself reads strictly.** It refuses documents over 1 MiB or 50,000 values, repeated keys, unknown fields, fractions, and anything it would have written differently. A misread field in a change request is worse than a refused one. A document with a newer minor version is read if it has nothing unknown in it, and is otherwise `unsupported-version`.
- **The same value gives the same bytes.** Keys are sorted and an absent value is `null`. A SHA-256 identifies a value. It is taken over schema, major version and data, written in the same way: `{"data":…,"major":1,"schema":"fleet.version"}`. It is written as `sha256:` and 64 lowercase hexadecimal digits, also where it is part of [a proof](pairing.md#the-conversation).
- **Times** are whole milliseconds since 1970 in fields that end in `_ms`.

## Errors

A failed command prints a `fleet.error` document with a stable `code` and a `message` for people. The exit code says what to do next.

A check that ran and found problems did not fail. It prints its own document, which lists the problems, and exits with 3. Read `schema` to see which of the two you got.

| Exit code | Meaning |
|---|---|
| 0 | Done, or nothing to do |
| 1 | Fleet or the operating system failed |
| 2 | The command line is wrong |
| 3 | The input is invalid and was not used |
| 4 | Not allowed: another owner or computer, no grant or an expired one, or no [pairing](pairing.md) |
| 5 | Conflict: something is in use, not as expected or not reachable, and was left alone |
| 6 | Nobody can tell how something ended. A run stopped before it was finished, or its outcome could not be printed: `fleet inspect` says how it went, and [`fleet reconcile`](recovery.md) finishes it. Or [the connection was lost](remote.md#when-the-connection-is-lost) after an approval or a code was sent: the message says what to do |
| 10 | Only `fleet attention`: it worked, and [found something](attention.md#exit-codes) |
| 11 | Only `fleet attention`: it worked and found nothing, but does not know everything |

### Did it begin, and can it be repeated

The code alone does not say this. `share` can find something in use before it wrote anything, and after. So since 0.5.0 a `fleet.error` also has `action`:

```json
{"data":{"action":{"began":"no","can_repeat":true},"code":"busy","message":"..."},"schema":"fleet.error","version":{"major":1,"minor":2}}
```

| Field | Meaning |
|---|---|
| `began` is `no` | Nothing was changed of what this command is for. What it stored to prepare that, such as a plan or a measurement, can be there |
| `began` is `yes` | Something was changed |
| `began` is `unknown` | Nobody can tell |
| `can_repeat` | Whether the same command can be run again without harm. What was done already then stays, or is replaced by the same, and the rest is done. `fleet add`, for example, makes a new pairing if the last one was only stored on one side. It does not mean that it will work: the reason can still be there |

- It is about this command. After `fleet apply RUN` or `fleet reconcile RUN`, `no` says nothing about what the run did before.
- After `outcome-unknown`, `can_repeat` is `false`, also for `fleet reconcile`. The message says how to find out.
- If the command changed something and that may not survive a loss of power, `can_repeat` is `false` too. The code is `not-durable` then. The same command would find the change and go on with it, and [a loss of power can still undo it](storage.md).
- A command that only looks or plans always says `no` and `true`, also if it could not store what it saw.
- **Without `action`, take it that nobody can tell.** That is so with a Fleet from before 0.5.0, and with [`fleet pair invite`](pairing.md#an-offer-without-a-person-at-the-target), because an older Fleet has to read that. An error inside another document or in [the conversation with a worker](worker.md) has only `code` and `message` too.

## Looking at a computer

Every command that shows what is on a computer keeps to [the same rules](readers.md): what could not be read is never shown as nothing, and a paired computer gives the same document as this one.

## Who may change what

| Type | Meaning |
|---|---|
| Owner | Who a resource belongs to |
| Actor | Who performs an action: a person or an agent |
| Target | The computer it happens on: a name plus a random ID for that installation |
| Resource | One thing of one owner on one target |
| Grant | Permission from the owner for one run of one exact plan, for at most 15 minutes |
| Run | One plan being carried out |

A grant names the run, plan digest, owner, target, actor and actions. If any of them differs from the request, Fleet refuses it.

The owner gives permission in one of three ways: by what is in `fleet.toml` and the folders of the skills and the parts of the instructions next to it, for [`fleet sync`](sync.md#the-configuration-is-the-permission); by typing `yes`, for `fleet apply`, or letting an agent [pass that on](operations.md#pass-on-a-yes); or by asking to undo something, for `fleet rollback`, or passing on a yes to its [review](sync.md#a-review-of-an-undo). So whoever can write there decides what is placed. Fleet reads it from a fixed place or from where you say, and never from the current folder.

Fleet accepts no grant in the name of an agent or of anyone but the owner. That is a rule inside Fleet, not a wall: a program that runs under your account can give the same commands and change the same files as you.

One run ID covers the plan, its execution, the evidence and what is needed to finish it. A rollback is a new run, and its plan names the run that it undoes. Asking again for the same run cannot cause a second change.

`apply`, `inspect`, `reconcile` and a rollback that was carried out all print a `fleet.run-report`. A rollback of one run that is refused or has nothing to do prints a `fleet.plan-answer`, like `plan`. `sync` and the rollback of a whole sync print a [`fleet.sync`](sync.md#for-programs), and `fleet rollback --review` a [`fleet.rollback-review`](sync.md#a-review-of-an-undo). `share` prints a [`fleet.share`](share.md#for-programs).

Something else than a skill is changed by [an operation](operations.md), which has its own plan, approval and journal. Naming exactly what to change is the permission if that can be made good again. For what is gone for good, the owner has to say yes to exactly that.

`src/model` makes these decisions. It never reads files, the network or the clock; callers pass in the time.
