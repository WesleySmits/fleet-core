# Pairing

Pairing lets one computer, the **controller**, ask another one, the **target**, how it is, and [bring skills to it](remote.md). You do it once. After that it works from the controller, over the SSH connection that you already have.

**The short way is one command on the controller, [`fleet add`](#add-a-computer).** The rest of this page is what it does, and how to do that by hand.

## Add a computer

```sh
fleet add alice@laptop.example.com
```

Give what you would type after `ssh`. Fleet looks what is there and changes nothing. Then it shows which computer it is, which skills and instructions come there and in which folders, the exact lines that come in your configuration, and what this computer may do there from then on. After one `yes` it:

1. puts Fleet there if it is missing or older than this one, see [below](#how-fleet-comes-there)
2. pairs both computers. Nobody sees or types a code
3. adds the target to the end of `fleet.toml`, and leaves every other byte of it alone. The new target gets [the profiles that this computer has](#which-skills-go-there), and the same [general instructions](configuration.md#general-instructions) for each tool that has them here
4. places the skills and instructions there, as `fleet sync --target laptop --same` does. What is there already is taken over only if it is [exactly the same](sync.md#take-over-what-is-exactly-the-same), an older version that Fleet placed is replaced, and anything else stays

An agent can [pass on your yes](operations.md#pass-on-a-yes) with `--yes CODE`. The code is for that computer, user and home folder, the program that comes there and the version that it replaces, the tools and folders, everything that it allows, and the skills and instructions that go there. If one of these changes, it is worth nothing.

**What you did not see does not go there.** The `yes` is for the files of each skill in the list, also of a skill that another one requires, and for the text of the instructions, as they were when Fleet made the list. If one of them changes before Fleet has written the configuration, it stops with `busy`. If Fleet is copied or paired, it also stops if another computer answers to that name after your `yes`, or if that computer started again (`wrong-target`). Until Fleet is done, no other `fleet sync` places anything. [`fleet.lock`](configuration.md) is updated for these skills and no others. After that, `fleet sync` brings later changes there without a question, as to every computer in the configuration.

| Option | For |
|---|---|
| `--name laptop` | Another name than the first part of the host. An address, such as `192.0.2.7`, always needs one |
| `--ssh-config FILE` | A route with its own SSH configuration. It comes in the configuration as `ssh_config` |
| `--config PATH` | [Another configuration](configuration.md#which-file-is-used) |

**Run it again whenever you like**, except [after two errors](#when-it-does-not-work). If it stopped halfway, it does what is left. If everything is right, it asks nothing and only syncs. If something is new, such as another tool there, general instructions that this computer has now, or a kind of change that this version of Fleet added, it asks once more. The list then has everything that is placed there, as the first time, and of the configuration and the rights only what is new. So this is also how you allow more to a computer that you paired by hand.

What it needs:

- a configuration on this computer, with or without a target for this computer itself
- `ssh` to that computer without a question. If that does not work yet, Fleet says [what to do](#if-ssh-does-not-get-in)

It finds these tools, by the folder in the home folder there. Products of this computer in the configuration count too, under the name and at the place that they have in it. Only a folder that `CLAUDE_CONFIG_DIR` or `CODEX_HOME` moved is about this computer alone: there, Fleet uses the place in this table.

| Tool | Is there if this exists | Skills | General instructions |
|---|---|---|---|
| `claude` | `~/.claude` | `~/.claude/skills` | `~/.claude/CLAUDE.md` |
| `codex` | `~/.codex` | `~/.agents/skills` | `~/.codex/AGENTS.md` |
| `antigravity` | `~/.gemini` | `~/.gemini/config/skills` | `~/.gemini/GEMINI.md` |

### Which skills go there

The new target gets the profiles that this computer has in the configuration, for all tools and for each tool. If this computer is not in it, or has no profile, the new target gets the only profile that there is. If there are more, Fleet does not guess. It asks nothing, changes nothing, and prints the lines to add with all profiles in them. Leave out what that computer does not get, put the rest in the file, and run the same command again.

### What it allows

The one `yes` allows everything under [what the target allows](#what-the-target-allows), with the instruction files of all these tools, also if your configuration has no instructions yet. What cannot be undone still asks each time. If that computer is paired with another controller, Fleet says so, and the new pairing ends that one.

The general instructions get the same `parts` as on this computer, under the name of the same tool. A part that is only about this computer goes along too, so take it out of the new target if you have one. If there is another text in that file there, it stays, and Fleet says so.

If the configuration is written in a way that Fleet cannot safely add to, it changes nothing and prints the lines on standard error. Put them in the file and run the same command again.

### How Fleet comes there

`fleet add` copies the program that runs here to `~/.local/bin/fleet` there. It needs no `sudo` and downloads nothing. The copy first gets another name in the same folder. Only if it arrived whole and starts there, it becomes `fleet`, in one step. So after a lost connection there is what was there before, or the new one. If something kills the copy halfway, a part can stay in that folder as `.fleet-add.` and six letters or digits. The next copy, an hour later or more, takes it away.

It does this only if both computers have the same system and processor. It never replaces a newer Fleet, something that is not Fleet, or a place that something else decides about, such as a symbolic link of a package manager. It does not put Fleet in a folder that other users there can write in, or below a home folder like that, because they could replace it. It looks at the permissions for that, and not at access lists (ACLs). If the configuration has another path for Fleet there, it puts nothing at either place. In each case it says what to do, and changes nothing.

It does not change the startup files of the shell there. To type `fleet` on that computer too, run [the installer](verify.md) there, or add `~/.local/bin` to `PATH`.

### If ssh does not get in

Fleet changes nothing about SSH: no settings, no keys, no list of known hosts. It asks for no password and trusts no host key that your `ssh` does not know. Instead it prints the steps on standard error, and after them you run the same command again.

| What is wrong | What you read |
|---|---|
| The name is not found, nothing answers, or the connection is closed | How to turn on Remote Login on the other Mac, for whom, and where it shows the name to use |
| It is reached and says nothing | How to see where it waits, before or after the login |
| The host key is not known here | How to see the fingerprint on the other computer itself, and the `ssh-copy-id` that shows it here. Type `yes` only if both are the same |
| No key of this computer is let in | The `ssh-copy-id` for this route, and `ssh-keygen` if there is no key yet |
| **The host key is another one than before** | That this can be another computer, and how to find out. Fleet gives no command that takes the old key away |

These steps are for a person in their own Terminal. `ssh` asks for the password, and Fleet never sees it. An agent cannot do them for you.

## Before you start

- `ssh laptop` works on the controller without a question, for example with a key in an agent. The same goes for every jump host on the way. Fleet asks for no password and confirms no unknown host. Log in once by hand first, so that you can check the host keys.
- The controller has OpenSSH 8.7 or later, see `ssh -V`. An older `ssh` does not know some of the options that Fleet gives it, and stops with an error. The target can have an older one.
- Fleet is installed on both computers. `fleet add` can do that for the target.
- [The configuration](configuration.md) on the controller has the target. `fleet add` writes this by itself:

```toml
[targets.laptop]
platform = "linux-x86_64"
transport = "ssh"
ssh = "laptop"                                # as in: ssh laptop
fleet = "/home/example/.local/bin/fleet"      # Fleet over there
profiles = ["work"]

[targets.laptop.products.codex]
skills = "/home/example/.codex/skills"
```

## Pair by hand

1. On the **target**, in a terminal:

   ```sh
   fleet pair offer --target laptop --owner alice --product codex=/home/example/.codex/skills
   ```

   Give the same name, owner and folders as the configuration has. If the controller may also place [general instructions](sync.md#general-instructions), name each file: `--instructions codex=/home/example/.codex/AGENTS.md`. Add `--allow-changes` if the controller may also make [other changes than skills](#what-the-target-allows) here. Fleet shows what the controller may do from then on and asks for a `yes`. Then it shows a code of 20 letters and digits.

2. On the **controller**, in a terminal, within ten minutes:

   ```sh
   fleet pair accept laptop
   ```

   Type the code. It stays hidden.

3. On the **controller**, whenever you like:

   ```sh
   fleet status --target laptop --refresh    # connects and measures, about a second plus the connection
   fleet status --target laptop              # shows the stored answer and its age, without a connection
   ```

If a skills folder on the target, or the folder of an instruction file, is behind a symbolic link, Fleet offers the real path. Use that path in the configuration.

## What the target allows

Without asking on the target again, the controller may:

- measure processor, memory and disk use, and [look at what is on the computer](readers.md)
- read what earlier runs did, see [`fleet inspect`](apply.md)
- carry out plans that the owner allows on the controller, with a `yes` or with [the configuration](sync.md#the-configuration-is-the-permission), only in the folders of the offer. With [`--take-over`](sync.md#take-over-links-that-something-else-made) such a plan can also replace a symbolic link there that Fleet did not make, and with that or [`--same`](sync.md#take-over-what-is-exactly-the-same) a folder or file that is exactly the same. That computer then keeps it. See [what a controller can change](worker.md#what-a-controller-can-change). Leave out `--product` if you do not want that; the configuration then has no products for this target either
- place general instructions in the same way, only in exactly the files of the offer. Without `--instructions` there are none

A folder with an instruction file is not a folder for skills: being allowed to place `~/.codex/AGENTS.md` allows no other file or link in `~/.codex`. The offer shows each file before you type `yes`. **A pairing from before this existed allows no instructions.** Skills still arrive, and each instruction file is refused with `not-permitted` and what to run. Run `fleet add laptop` on the controller, or offer again with everything that the pairing had, and `--instructions`.

**Other changes need a permission of their own.** With `--allow-changes` the controller may also:

- [stop the Docker containers](services.md#stop-a-docker-container) that somebody names there. One that was made to be removed when it stops is gone then
- [remove the local snapshots of Time Machine](snapshots.md#remove-snapshots) that somebody names there. They are gone then
- [let macOS remove such snapshots](snapshots.md#let-macos-choose-free) to make room. macOS chooses which ones, and they are gone then
- [delete the build folders and caches](disk.md#delete-some-of-it) that somebody names there, if Fleet on the target finds that they can be made or downloaded again. They are gone then. A Mac does this only on APFS, and Linux only on ext4
- [remove the Git worktrees](worktrees.md#remove-one) that somebody names there, if Fleet on the target finds that nothing in them is lost, or that GitHub proves [a squash merge](worktrees.md#work-that-was-merged-as-one-commit) or still has the commit of [a closed pull request](worktrees.md#work-of-a-closed-pull-request), or of [one that a merged one lists](worktrees.md#work-in-a-bigger-pull-request), and somebody chose that. The branches stay, and the worktrees are gone then. A Mac does this only on APFS, and Linux only on ext4
- [move the changes that no commit has from a worktree to a backup](worktrees.md#move-them-to-a-backup) on the target
- [put such a backup back](worktrees.md#put-a-backup-back). That never overwrites anything
- [let Homebrew install and update the development tools](tools.md#update-them) that somebody names there, with what those need. Fleet on the target refuses what a database or a service there uses. An old version cannot be put back

The offer names each kind before you type `yes`, and the pairing keeps that list. A pairing without it, also one from before this existed, refuses such a change with `not-permitted`. If a later version of Fleet can do something new, an old pairing does not allow it. To add or take away the permission, make a new offer and accept it.

A target has one controller. A new pairing replaces the old one. The controller then forgets what it measured under that name before. A pairing belongs to one user on the target.

## An offer without a person at the target

Whoever can log in on the target with a full SSH account can do everything there that its user can, also write the files of a pairing. So a question at the target protects nothing against somebody with that access. For that case there is a command that another Fleet starts over SSH, `fleet pair invite --json`. `fleet add` uses it. It is not in `fleet help`, because it is of no use to a person.

It reads one `fleet.pair-invitation` on one line of standard input: which computer it is for, the target, the owner, the folders, the instruction files, the other changes, and which pairing is there now. Then it makes the folders that do not exist, stores the same offer as `fleet pair offer`, and answers with one `fleet.pair-invited`. That has the code, and nothing else ever shows it. The pairing that was there keeps working until the code is used. If there is another one than the controller expects, there is no offer (`busy`).

Two computers can answer to one name. So the first thing that it compares is which computer this is: the random ID of the installation of Fleet, if it had one when the controller looked, and the ID that the system gives to the time since it started. A computer with a copy of the disk has the first one too, and not the second. If one of them differs, it changes nothing and says so (`wrong-target`). That also happens if the computer started again after the controller looked at it.

The answer with the code goes through the login shell on the target and the encrypted connection. A shell there that records what its commands print can record the code. It works once, and `fleet add` uses it right away.

**The worker cannot do this.** If you limit a key to `fleet worker`, with `command="…"` in `authorized_keys`, whoever has that key can use the pairing that you made and never give itself another one.

## Take it back

On the **target**:

```sh
fleet pair revoke
```

This removes the pairing and an open offer, also if they are damaged. A conversation that is going on gets no further answers either, also not to a question from before. Only an answer that is being sent at that moment can still arrive.

What stays on the controller is useless for a connection: `paired/laptop.json`, the last measurement in `status/targets/laptop.json` and [the last day](status.md#the-last-day) in `history/targets/laptop.json` with its averages in `averages/targets/laptop.json`, [why values are missing](status.md#why-values-are-missing) in `gaps/targets/laptop.json`, and what the target [measured itself](status.md#what-another-computer-measured-itself) in `theirs/targets/laptop.json`, all in [the state folder](storage.md). You can delete them. Without `paired/laptop.json`, Fleet still shows what was measured from here, but not why values are missing or what the target measured itself: after an older Fleet that could be about another computer. The name and owner that the target got stay there in `identity.json`, as after a first plan.

## What is stored

| Where | File | Contents |
|---|---|---|
| Target | `offer.json` | The open offer with its code. Gone after a right code, five wrong ones or `revoke`. An expired one stays until the next offer or `revoke`, and is refused, as long as the clock is not set back |
| Target | `pairing.json` | The controller, a secret, the user, the folders, the instruction files and the other changes that it allows |
| Controller | `paired/<target>.json` | What the target said about itself, and the same secret |

Only you can read these files (mode 0600). Fleet changes nothing in `~/.ssh`, opens no port and installs no service.

## What each check protects against

| Check | Protects against |
|---|---|
| `ssh` knows the host key and accepts yours | Another computer in the place of the target, and other people |
| The code has 100 random bits and is not sent | Somebody who records the conversation, or a target that is not the one with the offer |
| A code works once, for ten minutes, and dies after five wrong tries. Each wrong try is stored before the answer | Guessing, and a code that is found later |
| An offer from the future is refused | A clock that was set back to before the offer, which would let the code live longer than ten minutes. If the clock goes back to a moment within the ten minutes, the code works until they are over |
| The controller compares target, owner, platform, products and folders with its configuration before it stores anything | Pairing with the wrong computer, or for other folders than you meant |
| Both sides prove in every conversation that they have the secret, each with a new random value | A recorded conversation that somebody plays again |
| The proof of the target covers its random ID, platform and clock | Another installation of Fleet under the same name, and changed answers about these |
| The target compares the user | A copy of the state folder under another account |

## What you cannot rely on

- **Pairing does not limit SSH.** Whoever can log in as you on the target can do everything there that you can, also without Fleet. Pairing decides what *Fleet* does for whom.
- **Other programs under your account can read the secret**, on both computers, and a backup of the state folder holds it too. If you do not trust one of these any more, run `fleet pair revoke`.
- **Fleet does not encrypt.** SSH does. The proofs do not cover the answers that follow them.
- **Your SSH configuration still counts.** On the connection to the target, Fleet insists on a known host, no questions, no forwarding, no shared connection and no work in the background. The rest is as you set it, and that can still let an unknown key through:
  - A `KnownHostsCommand` of yours says itself which keys are known.
  - `NoHostAuthenticationForProxyCommand yes`, which the `ssh` of macOS has, skips the check of the host key behind a `ProxyCommand`.
  - A jump host (`ProxyJump`) gets a second `ssh`, and only your configuration decides how that one checks keys. With `StrictHostKeyChecking accept-new` or `no` it accepts an unknown jump host. If it wants to ask you something, the answer is no.
- **The name of the controller is only a label.** It is the name that this computer has as a target, or else its host name. The target shows it to people.
- **A lost connection leaves the outcome of `accept` open.** Fleet says `outcome-unknown` and stores nothing on the controller. A program must not repeat it by itself. Look at the target first, and then make a new offer or run `fleet add`. That replaces whatever the target did.
- **Fleet leaves no process behind when it ends by itself**, also after an error or its time limit. This does not hold for everything:
  - If Fleet is killed from outside, `ssh` sees the end of its input, and then the worker ends too. With a target that is silent, `ssh` gives up after about a minute.
  - A `ProxyCommand` of yours that goes on after its connection was closed is not stopped.
  - After a connection that breaks, a worker can stay on the target until the SSH server there notices. While it [looks at something](readers.md#another-computer), it goes on until it wants to say how far it is. Otherwise it does nothing in that time.
- **If you kill Fleet from outside while it waits for the code**, the terminal can stay without echo. Type `stty sane`. Ctrl-C puts it back.

## When it does not work

`fleet add` says in each message what is there at that moment, and that you can run the same command again. It does not say the second after `outcome-unknown`, because somebody has to look first, or after `not-durable`, because [a loss of power can still undo](storage.md) what it wrote. It ends with the exit code of [the sync](sync.md#for-programs) if it came that far. Some of its own answers:

| Code | Exit code | What to do |
|---|---|---|
| `not-installed` | 5 | Install Fleet there, with the command in the message |
| `unsupported-version` | 3 | Update the older of the two |
| `not-managed` | 5 | There is something else than Fleet at the place for it. It is never started or replaced |
| `name-conflict` | 3 | Choose another name with `--name`. The message says which computer has this one |
| `invalid-message` | 3 | The other side gives no usable answer, for example because the key may only run one command there. Or its shell prints a text before every command. Let its startup files do that only in a terminal |
| `busy` | 5 | A skill, the instructions, the configuration, or the pairing there changed after you saw the list. Look again |
| `wrong-target` | 4 | Another computer answers to that name than the one that you said yes to, or it started again since then. Look again |

By hand:

`fleet pair accept` stops after 30 seconds without a connection and proof, and after another 30 seconds without an answer to the code. `fleet status --target … --refresh` takes at most 5 seconds in total, whatever the other computer does: connecting, the proof and the measurement get 4.5 seconds together, and the rest is for ending `ssh`. If `ssh` said something, it is in the message.

| Code | Exit code | What to do |
|---|---|---|
| `not-reachable` | 5 | See whether `ssh laptop` works without a question |
| `invalid-message` | 3 | Something else than Fleet answered. Look at the path in `fleet`, and for a login script that prints a text |
| `no-offer` | 4 | There is no offer, it has expired, or it was used. Make a new one |
| `not-permitted` | 4 | The code is wrong, or the folders differ from the configuration. The message says which. An instruction file that differs is only refused by [`sync`](sync.md#general-instructions) |
| `not-paired` | 4 | Pair again. Somebody ran `revoke`, or paired the target with another controller |
| `wrong-target`, `foreign-owner` | 4 | The computer there is not the one in the configuration |
| `outcome-unknown` | 6 | Make a new offer |

**`--refresh` is different.** If it asked and got no values, it ends with exit code 1, like a measurement here that fails, whatever the table says about the code. So after a `revoke` on the target it reports `not-paired` and ends with 1. The old values stay, with their own time and the reason why there are no new ones.

It ends with the exit code of the table if it did not ask at all, because this computer has no pairing with that target or the configuration changed since. If you paired again while it was asking, it stores nothing and ends with `busy`, exit code 5. Ask again.

If `accept` finds that the target is not what the configuration says, or cannot store the pairing here, for example because something is in the way of the folder `status` or `history`, the target has already used up its offer. It then has a pairing that no controller can use. A new offer replaces it, and `fleet pair revoke` there removes it. After `not-durable` it is not certain whether this computer has the pairing too, and a loss of power can still take it away.

## The conversation

The messages are those of [the worker](worker.md). `HMAC(key, label, document)` is an HMAC-SHA256 over four lines, each ending with a new line: the label, the random value of the controller, that of the target, and [the digest of the document](contracts.md#json-documents): `sha256:` and 64 lowercase hexadecimal digits. The key is the text of the code without `-`, or the 64 digits of the secret. Each label is used for one direction and purpose.

**To pair:**

1. The controller sends `hello`, and the target answers `welcome` with its random value.
2. The controller sends `pair`: its name, its own random value and `HMAC(code, "fleet 1 pairing: controller to target", agreement)`. The agreement is a `fleet.pair-agreement` with that name, and `null` for what the target is.
3. The target holds a lock, checks the offer and then the proof. A wrong proof takes one try away. A right one removes the offer and stores the pairing.
4. The target answers `paired`: what it is, and `HMAC(code, "fleet 1 pairing: target to controller", agreement)`. This agreement holds the same name and what the target is.
5. The controller checks the proof, compares everything with its configuration, and only then stores it.

Both calculate the secret as `HMAC(code, "fleet 1 pairing: shared secret", agreement)` with the second agreement. It is never sent.

**Each time after that:**

1. The controller sends `hello` with the ID of the pairing and a new random value.
2. The target answers `welcome` with its own random value, and `HMAC(secret, "fleet 1 session: target to controller", session)`. The session is a `fleet.session` with the pairing, the name and random ID of the target, its platform and its clock.
3. The controller checks that proof first, and then whether this is the same installation. Only then it sends `authenticate` with `HMAC(secret, "fleet 1 session: controller to target", session)`.
4. The target checks it. From now on it answers `observe` and `inspect`, and looks before the work and again before the answer whether the pairing is still there.

Each side forgets its random value with the conversation. A second attempt needs a new conversation.
