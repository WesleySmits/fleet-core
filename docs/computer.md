# Which computer this is

```sh
fleet computer
fleet computer --target laptop
```

```text
Computer   desk.example
System     macOS 27.0 (26A428)
Kernel     Darwin 27.0.0
Started    3 days ago
Model      Example1,1
Processor  Example M1
Cores      8 (8 physical)
Memory     16.0 GiB
```

It reads everything at this moment and stores nothing. With `--target` it asks [a paired computer](pairing.md) over SSH. What Fleet cannot read shows as `unknown`, with the reason at the end. It keeps to [the rules for every command that looks](readers.md).

How busy the computer is, is in [`fleet status`](status.md).

## JSON

`--json` prints a `fleet.computer` document with `now_ms` and two sources, `system` and `hardware`:

| Field of `system.data` | Meaning |
|---|---|
| `host` | The name that the computer has on its network. It can differ from the name in `fleet.toml` |
| `platform` | As in [the configuration](configuration.md), such as `macos-arm64` |
| `name`, `build` | The operating system for people, such as `macOS 27.0`, and its exact build. On Linux `build` is always `null` |
| `kernel` | The kernel and its release |
| `started_at_ms` | When the computer started |

| Field of `hardware.data` | Meaning |
|---|---|
| `model`, `processor` | As the maker calls them |
| `physical_cores`, `logical_cores` | A core that runs two things at once counts as two logical ones |
| `memory_bytes` | All memory. Linux leaves out what it keeps for itself |

Any of these except `platform` and `kernel` can be `null`, and `problems` tells why. Only `build` on Linux has no problem with it. If nothing of the hardware can be read, that source is `failed`.
