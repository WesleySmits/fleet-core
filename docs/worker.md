# The worker

```sh
fleet worker
```

`fleet worker` answers requests from another Fleet program. It reads them from standard input and writes one answer for each to standard output, until the input ends. You do not start it by hand: another program does, usually over SSH, and speaks the format below.

There are five requests. None of them holds a command, an option or a path:

| Request | Answer |
|---|---|
| `hello` | `welcome`: the version, platform and clock of this Fleet, and a new random value. Always the first request. It can name a pairing |
| `pair` | `paired`: what this computer says about itself. Only if the other side knows the code of an open offer |
| `authenticate` | `authenticated`: the other side proved that it is the paired controller |
| `observe` | `status`: measures processor, memory and disk use, [like `fleet status --refresh`](status.md), but stores nothing. This takes about a second |
| `inspect` | `run-report`: what [`fleet inspect`](apply.md) says about one run. It needs the whole ID |

`observe` and `inspect` work only after `authenticate`, and only while [the pairing](pairing.md) is there. Without them the worker tells its version, platform and clock, and nothing else. A `hello` with a known pairing also gets the name and random ID of this computer.

The worker starts no other program, opens no port and uses no network. Only `pair` changes something: it uses up an offer and stores the pairing, or counts a wrong code. Without an offer it changes nothing. The other requests change no file and hold no lock, and none makes the state folder. When it ends, nothing else stays behind.

**This is not a wall around the computer.** Whoever can start the worker is logged in as you, and can read the same without it.

## Messages

A message is one byte `J`, the length of the document as four bytes with the highest first, and then the document. It has at most 1 MiB (1,048,576 bytes). A length above that is refused before anything is read or set aside for it. The byte `B` is meant for the contents of files. No request uses it yet, so it is refused.

The documents follow [the contracts](contracts.md#json-documents). Requests are `fleet.request` and answers `fleet.reply`. This is a whole conversation, without the first five bytes of each message:

```json
{"data":{"hello":{"program":"0.1.0","protocol":{"major":1,"minor":0},"session":{"nonce":"<64 digits>","pairing":"<32 digits>"}}},"schema":"fleet.request","version":{"major":1,"minor":0}}
{"data":{"welcome":{"now_ms":1767225600000,"nonce":"<64 digits>","paired":{"proof":"<64 digits>","target":{"id":"laptop","instance":"<32 digits>"}},"platform":"macos-arm64","program":"0.1.0","protocol":{"major":1,"minor":0}}},"schema":"fleet.reply","version":{"major":1,"minor":0}}
{"data":{"authenticate":{"proof":"<64 digits>"}},"schema":"fleet.request","version":{"major":1,"minor":0}}
{"data":"authenticated","schema":"fleet.reply","version":{"major":1,"minor":0}}
{"data":"observe","schema":"fleet.request","version":{"major":1,"minor":0}}
{"data":{"status":{...}},"schema":"fleet.reply","version":{"major":1,"minor":0}}
{"data":{"inspect":{"run":"65e814b7c0de4a5f9b1d2e3f40516273"}},"schema":"fleet.request","version":{"major":1,"minor":0}}
{"data":{"run-report":{...}},"schema":"fleet.reply","version":{"major":1,"minor":0}}
```

- All these digits are lowercase hexadecimal. [How the proofs are made](pairing.md#the-conversation).
- `session` is `null` if the controller is not paired yet, and `paired` is `null` if the worker does not know the pairing.
- `pair` has `controller`, `nonce` and `proof`. `paired` has `enrolment`, the fields of a `fleet.enrolment`, and `proof`.
- `status` holds the fields of a `fleet.status` document and `run-report` those of a `fleet.run-report`.
- `program` is the version of the program that speaks. It is only shown to people.
- Any request can get `{"error":{"code":"...","message":"..."}}` instead, with the fields of a `fleet.error`.
- Answers come in the order of the requests. You may send the next request before you have the answer, but keep reading meanwhile: if nobody reads the answers, the worker stops reading too, and both sides wait forever.
- An answer does not say which request it is about. If one is missing or not what you asked for, end the conversation and start a new one.
- `protocol` is about the conversation as a whole, and its `major` has to be the same on both sides. A new request, field or error code gives the document that it is in a higher `minor`. A program that does not know it answers `unsupported-version`. Then update the older of the two programs.

## What is refused

**The conversation goes on** after a message that arrived whole but is not a valid request: an unknown request, an unknown or repeated field, a wrong value, text that is not JSON, or an empty message. The same is true for anything before `hello`, for a second `hello`, for a request that needs a pairing, and for an answer that would not fit in one message. Each gets an `error`.

`pair` and `authenticate` can each be tried once in a conversation, right or wrong. After that only a new conversation helps.

**The conversation ends** with one `error` and exit code 3 if nobody can tell where the next message begins: a wrong first byte, a length above the limit, or an input that stops in the middle of a message. It also ends if `hello` has another `major`.

| Exit code | Meaning |
|---|---|
| 0 | The input ended between two messages, or nobody reads the answers any more |
| 1 | Reading or writing failed in another way |
| 2 | There were arguments. The worker takes none, also not `--json` |
| 3 | The conversation was broken off, see above. Or neither `HOME` nor `FLEET_HOME` is set |

Only messages go to standard output. The reason for exit codes 1 to 3 is on standard error.

## The side that asks

`fleet::worker::Client` holds the same conversation from the other side, over any two streams. It has the same limits and trusts the worker as little. `connect` says hello to a worker that is not paired yet, and `open` returns only after both sides have proved who they are. It stops with an error if something else than a worker answers, such as the text of a login script, or if the answer is about another run. After an answer that is missing or wrong, it refuses to go on.

## What you cannot rely on

- **How long it takes.** Neither side has a time limit of its own. The client waits as long as the stream stays open and nothing comes. Whoever makes the connection has to end it, as Fleet does [over SSH](pairing.md#when-it-does-not-work).
- **Secrecy and origin.** The messages are not encrypted, and the proofs do not cover the answers that follow them. That is up to the connection.
- **An answer that did not come.** If the connection breaks, ask again. That is safe, because no request except `pair` changes anything. After a lost answer to `pair`, make a new offer.
