# Stop a Docker container

```console
fleet services stop web
fleet services stop web db --target laptop
fleet services stop web --dry-run
```

This stops exactly the containers that you name, on this computer or on [a paired one](pairing.md). That one has to be paired with [`--allow-changes`](pairing.md#what-the-target-allows). A name is a whole name, or at least the first 12 characters of an ID. If one of the names is wrong, nothing is stopped at all.

Naming a container is the permission to stop it, because `docker start` starts it again. The command that does that is in the answer. **One kind asks more of you:** a container that was started with `--rm` is removed by Docker as soon as it stops, with everything in it and in its volumes without a name. Fleet then shows exactly what it is and that it cannot be undone, and you have to type `yes`. Without a terminal it is refused with `approval-required`.

`--dry-run` shows the same and stops nothing.

## What happens

It is [an operation](operations.md): planned, looked at again, written down, done and read back. For a container this means:

- **Fleet uses the Docker that `docker` uses for you**, from its current context, `DOCKER_HOST` or `DOCKER_CONTEXT`. For a paired computer it is the one that `docker` uses there in a login over SSH. The plan shows which one it is. It has to listen on this computer itself. A context for another computer is refused with `wrong-target`.
- **The plan is about the ID of the container and the ID of that Docker.** Directly before stopping it Fleet looks again. A container that was made again, renamed, or got another image or restart policy is `blocked`, with `outdated-plan`. So is every one if `docker` uses another Docker by then.
- **It gets the time that it asks for** when it was made, or else 10 seconds, and at most 10 minutes. After that Docker ends it by force.
- **`done` means that Docker says that it does not run any more.** That Docker answered without an error is not enough.
- If Fleet or the connection stops in the meantime, or Docker gives no answer, Docker goes on. The step is then `unknown`, and `fleet reconcile RUN` tells how it ended. If it still runs half a minute after its time, the step is `failed`, and `reconcile` still finds out if it stops later.

A container with the restart policy `always` starts again when Docker itself starts. The plan says so.

## If Docker does not answer

| Code | Meaning |
|---|---|
| `not-installed` | There is no `docker` in the places where Fleet looks |
| `not-reachable` | There is one, but no Docker answers. It may not have been started |
| `wrong-target` | `docker` is set to use a Docker on another computer |

Fleet starts `docker` itself, never through `PATH`: from `~/.docker/bin`, `~/.orbstack/bin`, `/usr/local/bin`, `/opt/homebrew/bin`, `/usr/bin` or Docker Desktop. It asks only for the fields that it shows. The environment and arguments of a container can hold secrets, and Fleet does not read them.

## JSON

The answer is one of these, and with `--dry-run` always the first:

- `fleet.proposal`: nothing was stopped. `operation` is the plan, or `null` if nothing of it is possible. `refused` has what is not possible, with `what` and `error`.
- `fleet.operation-report`: it was carried out. `outcome` is the whole in one word, `operation` the plan, and `course` has the `state` of each step, in the same order.

| Exit code | Meaning |
|---|---|
| 0 | Everything that was named is stopped. With `--dry-run`: it could be |
| 6 | It is not known yet of at least one. `fleet reconcile RUN` looks again |
| Other | At least one was not stopped, or nothing was done. The code of the first error decides, see [the table of all commands](contracts.md#errors) |

## What you cannot rely on

- **A socket on this computer can lead to another one**, for example if you forward it over SSH yourself. Fleet cannot see that. The name and image in the plan are then those of the other computer.
- **Something else can start it again.** Fleet tells Docker to stop it, and reads that back once. A program such as `docker compose` can start it, or make a new one, right after that.
- **There is a moment between the last look and the stop.** It is mostly a fraction of a second, longer if Docker is slow, and it is about this one ID, so it can never hit another container.
- **What the program inside does.** One that does not end by itself is ended by force, and can lose what it did not write yet. That is so with `docker stop` too.
