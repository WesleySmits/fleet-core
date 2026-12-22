# Pairing

Pairing lets one computer, the **controller**, ask another one, the **target**, how it is. Without a pairing [the worker](worker.md) on the target tells nobody more than its version, platform and clock.

**Fleet can only do the half of the target so far:** make an offer, accept the code from another Fleet program, and take the pairing back. There is no command yet that uses the code on the controller.

## Offer

On the target, in a terminal:

```sh
fleet pair offer --target laptop --owner alice --product codex=/home/example/.codex/skills
```

Fleet shows what the controller may do from then on and asks for a `yes`. Then it shows a code of 20 letters and digits, which works for ten minutes. A skills folder behind a symbolic link is offered under its real path.

## What the target allows

Without asking on the target again, the controller may:

- measure processor, memory and disk use
- read what earlier runs did, see [`fleet inspect`](apply.md)
- carry out plans that the owner approves on the controller, only in the folders of the offer. **Fleet cannot do this yet.** The question already names it, because a pairing that you make now will cover it. Leave out `--product` if you do not want that

A target has one controller. A new pairing replaces the old one. A pairing belongs to one user on the target.

## Take it back

On the **target**:

```sh
fleet pair revoke
```

This removes the pairing and an open offer, also if they are damaged. A conversation that is going on gets no further answers either, also not to a question from before. Only an answer that is being sent at that moment can still arrive.

The name and owner that the target got stay there in `identity.json`, as after a first plan.

## What is stored

| File | Contents |
|---|---|
| `offer.json` | The open offer with its code. Gone after a right code, five wrong ones or `revoke`. An expired one stays until the next offer or `revoke`, and is refused, as long as the clock is not set back |
| `pairing.json` | The controller, a secret, the user and the folders |

Only you can read these files (mode 0600). Fleet opens no port and installs no service.

## What each check protects against

| Check | Protects against |
|---|---|
| The code has 100 random bits and is not sent | Somebody who records the conversation, or a target that is not the one with the offer |
| A code works once, for ten minutes, and dies after five wrong tries. Each wrong try is stored before the answer | Guessing, and a code that is found later |
| An offer from the future is refused | A clock that was set back to before the offer, which would let the code live longer than ten minutes. If the clock goes back to a moment within the ten minutes, the code works until they are over |
| Both sides prove in every conversation that they have the secret, each with a new random value | A recorded conversation that somebody plays again |
| The proof of the target covers its random ID, platform and clock | Another installation of Fleet under the same name, and changed answers about these |
| The target compares the user | A copy of the state folder under another account |

## What you cannot rely on

- **Pairing does not limit who can log in.** Whoever can work as you on the target can do everything there that you can, also without Fleet. Pairing decides what *Fleet* does for whom.
- **Other programs under your account can read the secret**, on both computers, and a backup of the state folder holds it too. If you do not trust one of these any more, run `fleet pair revoke`.
- **Fleet does not encrypt.** That is up to the connection. The proofs do not cover the answers that follow them.
- **The name of the controller is only a label.** The target shows it to people.
- **A lost answer to the code leaves the outcome open.** Make a new offer. That replaces whatever the target did.

## The conversation

The messages are those of [the worker](worker.md). `HMAC(key, label, document)` is an HMAC-SHA256 over four lines, each ending with a new line: the label, the random value of the controller, that of the target, and [the digest of the document](contracts.md#json-documents): `sha256:` and 64 lowercase hexadecimal digits. The key is the text of the code without `-`, or the 64 digits of the secret. Each label is used for one direction and purpose.

**To pair:**

1. The controller sends `hello`, and the target answers `welcome` with its random value.
2. The controller sends `pair`: its name, its own random value and `HMAC(code, "fleet 1 pairing: controller to target", agreement)`. The agreement is a `fleet.pair-agreement` with that name, and `null` for what the target is.
3. The target holds a lock, checks the offer and then the proof. A wrong proof takes one try away. A right one removes the offer and stores the pairing.
4. The target answers `paired`: what it is, and `HMAC(code, "fleet 1 pairing: target to controller", agreement)`. This agreement holds the same name and what the target is.
5. The controller checks the proof before it believes any of that.

Both calculate the secret as `HMAC(code, "fleet 1 pairing: shared secret", agreement)` with the second agreement. It is never sent.

**Each time after that:**

1. The controller sends `hello` with the ID of the pairing and a new random value.
2. The target answers `welcome` with its own random value, and `HMAC(secret, "fleet 1 session: target to controller", session)`. The session is a `fleet.session` with the pairing, the name and random ID of the target, its platform and its clock.
3. The controller checks that proof first, and then whether this is the same installation. Only then it sends `authenticate` with `HMAC(secret, "fleet 1 session: controller to target", session)`.
4. The target checks it. From now on it answers `observe` and `inspect`, and looks before the work and again before the answer whether the pairing is still there.

Each side forgets its random value with the conversation. A second attempt needs a new conversation.
