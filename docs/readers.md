# Commands that look

`fleet computer` looks at what is on a computer. It changes nothing there. These rules are for it and for every command like it, and a new one has to keep them.

## What could not be read

A document has one or more sources, such as the processes or Docker. Each one stands alone: if one fails, the others are still there. A source has:

| Field | Meaning |
|---|---|
| `state` | `complete`, `partial`, `absent` or `failed`. [What each one means](client.md#show-what-is-on-a-computer) |
| `read_at_ms` | Just before the reading began |
| `data` | What there is, or `null` if the state is `absent` or `failed` |
| `problems` | Why it is not `complete`: an `error` with a `code` and `message`, and `count`, how often it happened. At most 20 different ones |

- **An empty list means that there is nothing.** If Fleet may not read something, or a program does not answer, the state says so.
- **A list that was cut off is `partial`**, and the document says how much is missing.
- **A value that is not known is `null`.** Fleet does not guess, and does not show 0.

The exit code is 1 if a source is `failed`, and 0 if it is `partial` or `absent`. If the question as a whole has no answer, there is a `fleet.error` instead.

## Now, or stored

A command that is quick reads everything now and stores nothing. A command that needs long, such as one that reads a whole disk, stores its last result on the computer that it is about. Without `--refresh` it shows that result with its time. The page of each command says which kind it is.

## Another computer

With `--target ID` the same question goes to [a paired computer](pairing.md), and its worker answers with the same code. The document is the same, also its clock: `now_ms` and all other times are from the computer that was asked. Nothing of the answer is stored here. If there is no answer, the error is `not-reachable`. Fleet does not show an old answer in its place.

**The pairing is enough to look.** It lets a controller see what its owner can see there, and that was already so, because it can log in as that user. To change something, a controller needs an approval for exactly one plan, see [the worker](worker.md#what-a-controller-can-change).

A question that takes longer says in between how far it is. So a slow disk is not taken for a broken connection, and if you stop the command, the other computer stops too.

## What Fleet leaves out

Some things can hold a secret, such as the arguments of a process. Fleet leaves those out, and the page of the command says so.

Names of files, processes and projects can hold any character. In text Fleet writes control characters out, so that they cannot change your terminal. In JSON you get them as they are.

## Programs that Fleet starts

Most things are read from the operating system directly. Where that is not possible, Fleet starts a program:

- The list is fixed in the code, with the full path of each program. Neither a request, a configuration nor `PATH` can choose another one.
- It gets no input, only the variables that it needs, a limit for the time and one for how much it may print. After either limit it is stopped, and the source says so.
- If it is not on this computer, the source is `absent`.

At this moment no command needs one.
