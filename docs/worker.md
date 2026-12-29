# The worker

```sh
fleet worker
```

`fleet worker` answers requests from another Fleet program. It reads them from standard input and writes one answer for each to standard output, until the input ends. You do not start it by hand: another program does, usually over SSH, and speaks the format below.

These are all the requests. None of them holds a command or an option, or says where something goes on this computer:

| Request | Answer |
|---|---|
| `hello` | `welcome`: the version, platform and clock of this Fleet, and a new random value. Always the first request. It can name a pairing |
| `pair` | `paired`: what this computer says about itself. Only if the other side knows the code of an open offer |
| `authenticate` | `authenticated`: the other side proved that it is the paired controller |
| `observe` | `status`: measures processor, memory and disk use, [like `fleet status --refresh`](status.md), but stores nothing. This takes about a second |
| `look` | `seen`: the answer to one [question about this computer](readers.md), like the command with the same name gives. `history` has no such command: it gives [what this computer measured itself](status.md#what-another-computer-measured-itself). Before it any number of `progress` can come |
| `inspect` | `run-report`: what [`fleet inspect`](apply.md) says about one run. It needs the whole ID |
| `propose` | `plan-answer`: the answer of [`fleet plan`](plan.md) for one skill. The request holds what a configuration and lock file would say about it. The plan is stored here |
| `propose-rollback` | `plan-answer`: the same for a plan that puts back what one run changed. Also stored here |
| `missing` | `missing`: the digests of the file contents that this computer lacks for one plan. Nothing for a run that is finished |
| `objects` | `stored`: takes those contents, which follow the request |
| `apply` | `ended`: carries out a stored plan for which the request brings the approval, like [`fleet apply`](apply.md). Says how the run ended, and whether that was `now` or `before` |
| `reconcile` | `ended`: finishes one run or puts everything back, like [`fleet reconcile`](recovery.md) |
| `propose-operation` | `proposed`: looks up what is asked for, such as stopping a container by its name, and stores a plan for [the operation](operations.md) here. Before it any number of `progress` can come |
| `operate` | `operation`: carries out that plan if the request brings an approval for it, and says how each step ended. Before it any number of `progress` can come |
| `inspect-operation` | `operation`: what is written down about it |
| `settle-operation` | `operation`: finds out how it ended if it was stopped halfway, or takes it back if it did not begin |

Everything after `authenticate` works only with it, and only while [the pairing](pairing.md) is there. Without that the worker tells its version, platform and clock, and nothing else. A `hello` with a known pairing also gets the name and random ID of this computer.

The worker opens no port and uses no network. It starts no other program, except for `look` and for operations: some need a program such as `docker`, and those that Fleet starts are [a fixed list](readers.md#programs-that-fleet-starts). A request can never name one. `observe`, `inspect` and `inspect-operation` change no file and hold no lock. `look` changes nothing that it looks at. `pair` uses up an offer and stores the pairing, or counts a wrong code; without an offer it changes nothing. No request makes the state folder. When the worker ends, nothing else stays behind.

## What a controller can change

`propose` and all requests after it in the table are for changes, except `inspect-operation`. The first six of them are about skills. The worker trusts nothing in them:

- **Where something goes** is only in the pairing. A request names a product, and the worker takes the folder that you offered for it. For general instructions that is the file that you offered, so the folder of that file with exactly that name: no other name there, no skill there, and no instructions in a skills folder. A run about another folder, for example one that you made on this computer yourself, is refused with `not-permitted`.
- **What is wanted** has to be one skill with everything it requires and nothing else, or the name of one skill to remove. It is checked like a lock file: paths, sizes, digests and names.
- **A link that Fleet did not make** is replaced only if the request asks to [take it over](sync.md#take-over-links-that-something-else-made), only in that folder and only where a skill of the request goes. A file or folder of yours stays, unless the request asks for that or for `same` and it [is exactly the same](sync.md#take-over-what-is-exactly-the-same) as what comes in its place. This computer compares it itself and keeps it.
- **Contents** are taken only if the plan of that run names them and they are not here yet. The plan says how large they are, at most 64 MiB for one package. They are stored only if their digest is right. Fleet starts nothing that is in a package.
- **An approval** has to be for exactly this run, plan, action, computer and owner, and may not have expired. Then the worker checks everything again that `fleet apply` checks, so a file of yours stays where it is.

A request for a change and [`fleet pair revoke`](pairing.md#take-it-back) wait for each other. So a run that was going on is finished when `revoke` returns, and nothing starts after it. The worker never makes `revoke` wait for the other computer.

**An operation** is what [the page about it](operations.md) says. A request can only name what it is about, such as a container, and this computer finds out what that is. The pairing has to [allow that kind of change](pairing.md#what-the-target-allows), which one for skills alone does not. The approval is for the digest of exactly that plan. For what cannot be undone it says that a person confirmed it, and the worker cannot check that. An operation can take minutes, so `revoke` does not wait for it: the step that is going on is finished, and no other one begins. The worker looks at the pairing right before it starts each step.

**If the connection breaks during a run, the worker still finishes that run**, or that operation, and then ends.

**This is not a wall around the computer.** Whoever can start the worker is logged in as you, and can read the same without it.

## Messages

A message is one byte `J`, the length of the document as four bytes with the highest first, and then the document. It has at most 1 MiB (1,048,576 bytes). A length above that is refused before anything is read or set aside for it.

Only `objects` is followed by something else: the contents of the files in its `list`, in that order. They come in parts, each with the byte `B`, the length in the same way, and the bytes. A part has at least one byte and at most 1 MiB, and belongs to one file. An empty file has no part. A `B` in any other place is refused.

The documents follow [the contracts](contracts.md#json-documents). Requests are `fleet.request` and answers `fleet.reply`. This is a whole conversation, without the first five bytes of each message:

```json
{"data":{"hello":{"program":"0.4.0","protocol":{"major":1,"minor":1},"session":{"nonce":"<64 digits>","pairing":"<32 digits>"}}},"schema":"fleet.request","version":{"major":1,"minor":5}}
{"data":{"welcome":{"now_ms":1767225600000,"nonce":"<64 digits>","paired":{"proof":"<64 digits>","target":{"id":"laptop","instance":"<32 digits>"}},"platform":"macos-arm64","program":"0.4.0","protocol":{"major":1,"minor":1}}},"schema":"fleet.reply","version":{"major":1,"minor":8}}
{"data":{"authenticate":{"proof":"<64 digits>"}},"schema":"fleet.request","version":{"major":1,"minor":5}}
{"data":"authenticated","schema":"fleet.reply","version":{"major":1,"minor":8}}
{"data":"observe","schema":"fleet.request","version":{"major":1,"minor":5}}
{"data":{"status":{...}},"schema":"fleet.reply","version":{"major":1,"minor":8}}
{"data":{"look":{"question":"computer"}},"schema":"fleet.request","version":{"major":1,"minor":5}}
{"data":{"seen":{"computer":{...}}},"schema":"fleet.reply","version":{"major":1,"minor":8}}
{"data":{"inspect":{"run":"65e814b7c0de4a5f9b1d2e3f40516273"}},"schema":"fleet.request","version":{"major":1,"minor":5}}
{"data":{"run-report":{...}},"schema":"fleet.reply","version":{"major":1,"minor":8}}
```

- All these digits are lowercase hexadecimal. [How the proofs are made](pairing.md#the-conversation).
- `session` is `null` if the controller is not paired yet, and `paired` is `null` if the worker does not know the pairing.
- `pair` has `controller`, `nonce` and `proof`. `paired` has `enrolment`, the fields of a `fleet.enrolment`, and `proof`.
- `propose` has `ask`, with `target`, `product`, `skill` and, only if they are `true`, `take_over`, `same` and `remove`, and `desired`, with `owner`, the digests `config` and `lock`, and `packages`, each like in a plan. `apply` has `run` and `grant`. `objects` has `run` and `list`. `propose-operation` has `wish`, for example `{"stop-containers":{"containers":["web"]}}`, `{"delete-snapshots":{"snapshots":["…"]}}` with whole UUIDs, `{"thin-snapshots":{"bytes":20000000000}}` or `{"update-tools":{"tools":[{"name":"gh","formula":"gh","command":"gh"}],"is_all":false}}`, and `operate` has `approval`, with `run`, the digest `operation`, `is_confirmed` and `given_at_ms`. The other requests for changes only have `run`.
- `plan-answer` holds the fields of a `fleet.plan-answer`, `missing` is a list of digests, and `ended` has `applied` and `report`. In a plan that a controller asked for, `sources` is `null`.
- `status` holds the fields of a `fleet.status` document and `run-report` those of a `fleet.run-report`. `proposed` holds those of a `fleet.proposal`, and `operation` those of a `fleet.operation-report`.
- `progress` has `items`, `bytes` and `at`, which is `null` or what the worker is looking at. It is only there to show, and it can hold any character. It comes at least every ten seconds while a question takes that long, so silence means that something is wrong. It belongs to the `look`, `propose-operation` or `operate` that is being answered, and that answer or an `error` still follows.
- `program` is the version of the program that speaks. It is only shown to people.
- Any request can get `{"error":{"code":"...","message":"..."}}` instead. This is the `code` and the `message` of a `fleet.error`, without its `action`.
- Answers come in the order of the requests. You may send the next request before you have the answer, but keep reading meanwhile: if nobody reads the answers, the worker stops reading too, and both sides wait forever.
- An answer does not say which request it is about. If one is missing or not what you asked for, end the conversation and start a new one.
- `protocol` is about the conversation as a whole, and its `major` has to be the same on both sides. A new request, field or error code gives the document that it is in a higher `minor`. A program that does not know it answers `unsupported-version`. Then update the older of the two programs. Its `minor` is 1 since Fleet 0.5.0. A worker with that says `damaged-plan` about an operation that began and of which the plan is gone. An older one says `unknown-run` for that too, so from that one `unknown-run` does not prove that an operation did not begin.

## What is refused

**The conversation goes on** after a message that arrived whole but is not a valid request: an unknown request, an unknown or repeated field, a wrong value, text that is not JSON, or an empty message. The same is true for anything before `hello`, for a second `hello`, for a request that needs a pairing, and for an answer that would not fit in one message. Each gets an `error`.

**The conversation ends, with exit code 0,** after an `error` on a request for a change. After that nobody can be sure what comes next, or what is on the disk. Ask in a new conversation.

`pair` and `authenticate` can each be tried once in a conversation, right or wrong. After that only a new conversation helps.

**The conversation ends** with one `error` and exit code 3 if nobody can tell where the next message begins: a wrong first byte, a length above the limit, or an input that stops in the middle of a message. It also ends if `hello` has another `major`.

| Exit code | Meaning |
|---|---|
| 0 | The input ended between two messages, a request for a change was refused or failed, or nobody reads the answers any more |
| 1 | Reading or writing failed in another way |
| 2 | There were arguments. The worker takes none, also not `--json` |
| 3 | The conversation was broken off, see above. Or neither `HOME` nor `FLEET_HOME` is set |

Only messages go to standard output. The reason for exit codes 1 to 3 is on standard error.

## The side that asks

`fleet::worker::Client` holds the same conversation from the other side, over any two streams. It has the same limits and trusts the worker as little. `connect` says hello to a worker that is not paired yet, and `open` returns only after both sides have proved who they are. It stops with an error if something else than a worker answers, such as the text of a login script, or if the answer is about another run. After an answer that is missing or wrong, it refuses to go on. If that was the answer to `apply`, `reconcile` or `operate`, the error is `outcome-unknown`. With any other error from these three, nothing was started.

It does not judge a plan. Whoever shows one for approval has to check first that it is what was asked for.

## What you cannot rely on

- **That it stops at once.** If you close the connection during a `look`, the worker notices it when it wants to say how far it is, and then stops.
- **How long it takes.** Neither side has a time limit of its own. The client waits as long as the stream stays open and nothing comes. Whoever makes the connection has to end it, as Fleet does [over SSH](pairing.md#when-it-does-not-work).
- **Secrecy and origin.** The messages are not encrypted, and the proofs do not cover the answers that follow them. That is up to the connection.
- **An answer that did not come.** If the connection breaks, ask again in a new conversation. `inspect` tells what a run did. It is also safe to repeat `apply` or `reconcile` for the same run: a run that is finished is not carried out twice, and you get its outcome. After a lost answer to `pair`, make a new offer.
