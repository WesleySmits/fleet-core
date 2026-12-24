# Services and Docker

```sh
fleet services
fleet services --all
fleet services --target laptop
```

```text
Docker                                   State           Details
web                                      running         example/web:1  127.0.0.1:8080
db                                       running         example/db:1
Not shown: 3 more do not run. --all shows them.

Services of this user                    State           Details
com.example.sync                         running         process 561
com.example.nightly                      failed          ended with 3
Not shown: 188 of the system run, 12 apps that are open, and 240 others do not run. --all shows them.
```

This shows what works in the background, on this computer or on [a paired one](pairing.md). It reads everything at this moment, changes nothing and stores nothing. It keeps to [the rules for every command that looks](readers.md).

Without `--all` you see what runs or went wrong and does not belong to the operating system. The rest is counted. `--json` always has everything.

## Where it comes from

| Source | What it is |
|---|---|
| `docker` | All containers of the Docker that `docker` uses for you |
| `user` | What `launchd` or `systemd` runs for the user who is asked |
| `system` | What `launchd` or `systemd` runs for the computer itself |

- **On macOS `user` has the services of the session with a screen, and those that run for the user without one.** What needs a screen is only there while that user is logged in on it. On Linux it is `absent` if the user has no session of `systemd`.
- **Docker that is installed and does not answer is `failed`**, with `not-reachable`. It was maybe not started. If there is no `docker`, or it is set to use another computer, the source is `absent`.
- `launchd` and `systemd` tell only what was loaded. A service that somebody turned off is not in the list.
- **Fleet does not ask for arguments, environment or paths**, because those can hold secrets.

## Services in JSON

`--json` prints a `fleet.services` document with `now_ms` and the three sources. `system` and `user` have `services`, and `services_left_out` with how many did not fit:

| Field | Meaning |
|---|---|
| `name` | As `launchd` or `systemd` calls it, without `.service` |
| `state` | `running`, `failed` (it does not run, and it ended with an error the last time, also if it is started again after a while) or `idle` (it does not run, and nothing says that this is wrong) |
| `origin` | `system` if it is a part of the operating system, `app` for a program with windows on macOS, or `other`. It goes by the name, so it is only a help to find your own |
| `pid` | The main process, or `null` |
| `last_exit` | How it ended the last time, or `null` if it never did, or nobody knows. Below zero is a signal |

`docker` has `containers` and `containers_left_out`:

| Field | Meaning |
|---|---|
| `id`, `name`, `image` | The whole ID, and what the container and its image are called |
| `is_running` | Also `true` for one that is paused |
| `status` | The word of Docker, such as `running`, `paused`, `restarting` or `exited` |
| `restart` | When Docker starts it again by itself: `no`, `always`, `unless-stopped` or `on-failure` |
| `ports` | What can be reached from outside it: `port` on the computer, `inside` for the one in the container, such as `80/tcp`, and `is_local`, which is `true` if only that computer itself can reach it |

The exit code is 1 if a source is `failed`.

# Stop a Docker container

```console
fleet services stop web
fleet services stop web db --target laptop
fleet services stop web --dry-run
```

This stops exactly the containers that you name, on this computer or on [a paired one](pairing.md). That one has to be paired with [`--allow-changes`](pairing.md#what-the-target-allows). A name is a whole name, or at least the first 12 characters of an ID. If one of the names is wrong, nothing is stopped at all.

Naming a container is the permission to stop it, because `docker start` starts it again. The command that does that is in the answer. **One kind asks more of you:** a container that was started with `--rm` is removed by Docker as soon as it stops, with everything in it and in its volumes without a name. Fleet then shows exactly what it is and that it cannot be undone, and you have to type `yes`. An agent can [pass on your yes](operations.md#pass-on-a-yes).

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
