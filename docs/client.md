# Build a program on Fleet

For programs that show or use what Fleet knows, such as a desktop app. Start `fleet` with `--json`, read one document, and look at its fields. Everything on this page is a promise, see [the contracts](contracts.md). [Examples of the documents](../tests/client) are part of the tests, so a change of an existing field does not go unnoticed.

## Commands

| Command | Document | How long |
|---|---|---|
| `fleet version --json` | `fleet.version` | At once |
| `fleet config check --json` | `fleet.config-check` | At once |
| `fleet status --all --json` | `fleet.overview`: what is stored about all computers | At once, without a connection |
| `fleet status --all --refresh --json` | `fleet.overview`, after measuring all of them | At least a second, at most 5 |
| `fleet status --target ID --refresh --json` | [`fleet.status`](status.md#json), after measuring one | At least a second, at most 5 |

The configuration comes from `--config PATH`, or else from `FLEET_CONFIG` or [the usual place](configuration.md). None of these commands asks a question or reads its input. An app that was not started from a terminal has to pass on `HOME`, and `SSH_AUTH_SOCK` if the keys are in an agent.

## Read the answer

There is exactly one document on standard output, also after an error. In this order:

1. **`version.major`** has to be one that you know. If not, stop and say so.
2. **`schema`** says what you got. Instead of the document in the table it can be:
   - `fleet.config-check` with exit code 3: there is no configuration, or it is wrong. `problems` says what, with a `code` for each. A missing file is `missing-file`.
   - `fleet.error`: the command failed as a whole. It has a `code`.
3. **Ignore fields that you do not know.** They can be new.
4. **Treat an unknown error code as an error**, and show its `message`. Never read anything out of a `message` or out of the output without `--json`: those are for people and can change.

No document at all means that Fleet was stopped or could not start.

| Exit code | With `status` |
|---|---|
| 0 | Without `--refresh`: this is what is stored. With `--refresh`: everything was measured now |
| 1 | With `--refresh`: at least one value was not measured now. The document is complete and says which. With a `fleet.error` document: Fleet or the system failed |
| 2 to 6 | See [the table of all commands](contracts.md#errors) |

## Show a computer

`computers` in `fleet.overview` has this computer first (`is_here`), and then all others by name. `target` is the name, or `null` if the configuration has none for this computer. Look at `error` first, and then at `cpu`, `memory` and `disk` one by one, because each can have its own story:

| What you see | What it means |
|---|---|
| `last_good` and `failure` are `null`, and so is `error` | Never measured |
| `last_good`, and `is_old` is `false` | This is how the computer is now |
| `is_old` is `true`, `failure` is `null` | The last measurement went well, but was too long ago. If `age_ms` is `null`, the clock was set back and nobody knows how long |
| `failure` is not `null` | The last attempt failed, at `failed_at_ms`. `last_good` is the value from before, or `null` if there never was one. A computer that is off has this at all three values |
| `failure` at one or two of the three | Only those could not be measured |
| `error` is `wrong-target` and there are no values | The configuration calls it `local`, but it is another computer than this one. It is never measured |
| `error` without `--refresh` | What is stored about it cannot be used. `unsupported-version`: a newer Fleet stored it, and nothing replaces it. Any other code: it is damaged, and the next `--refresh` replaces it |
| `error` with `--refresh` | It was not asked, or the answer could not be stored. `not-paired`: [pair with it](pairing.md) first. `wrong-target`, `foreign-owner` or `not-permitted`: the configuration changed since, so pair again. `busy`: somebody paired again at this moment, so ask again |
| `lost` is not `null` | The values from before were damaged and are gone. Only said once, by the refresh that replaced them |

With an `error` the values from before are still there if Fleet can read them. Without `--refresh` nobody looks at the pairing, so a computer that was never paired is just never measured.

- **Use `is_old`, not a rule of your own.** It is `true` if the last attempt failed, if the age is unknown, or if the value is more than 30 seconds old. It counts at `now_ms`. If you keep a document on the screen for longer, ask again.
- `now_ms` and all other times come from the clock of this computer, also for values of others.
- `cpu` is in steps of 0.01%, so 10000 is all of it. `memory` and `disk` are in bytes.

## Show the last day

Each computer in `fleet.overview` also has a `history`: [96 steps of 15 minutes](status.md#json) with the highest value in each. It only has values from moments at which somebody or something ran a `--refresh`, so an app that wants a full line has to ask regularly. For each step and each of `cpu`, `memory` and `disk`:

| Value | `failed` | What it means |
|---|---|---|
| a number | `false` | The highest that was measured |
| a number | `true` | The same, but at least one attempt in this step did not measure everything |
| `null` | `false` | Nobody measured |
| `null` | `true` | Somebody tried and got no value |

`history_error` says what is wrong with the history, and nothing about the values. It has no influence on the exit code:

| `history` | `history_error` | Meaning |
|---|---|---|
| a day | `null` | All is well. Only if there is an `error`, the history can lack this measurement, also when the value is shown |
| a day | an error | It is shown, but it was damaged and starts again, or it did not get this measurement or can still lose it. The message says which |
| `null` | an error | It cannot be used |
| `null` | `null` | Nothing can be told about this computer, and `error` says why |

If a computer is `null` at both, draw nothing. A step starts at `start_ms` plus its number times `step_ms`. Do not count on 96 steps or on 15 minutes: use `step_ms` and the length of the lists.

## Ask again

- **Fleet sends no notifications and measures nothing by itself.** Ask as often as you want to know.
- **Calls may overlap**, also with those of other programs and of a person. The newest measurement wins.
- **Show what works before the rest.** Every answer is stored as soon as it is there. While `--refresh` still waits for a computer that is off, `fleet status --all --json` in another process already has the new values of the others.
- If you stop a `--refresh` halfway, what was stored stays. `ssh` can then stay for up to 45 seconds with a computer that is silent.
