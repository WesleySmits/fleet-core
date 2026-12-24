---
name: fleet
description: Keep the skills and general instructions (CLAUDE.md, AGENTS.md, GEMINI.md) of all AI tools the same, on every computer of one person, with the program `fleet`. Use when the user wants to share, add, change, remove or put back a skill or a general instruction, wants another computer to have them, or asks why a skill is missing somewhere.
---

# Fleet

Fleet keeps one copy of every skill and general instruction in `~/.config/fleet` and places links to it in the folder of every AI tool. `fleet.toml` in that folder says what goes where. If `FLEET_CONFIG` is set, the folder is where that file is.

## Always

- **Change the copy in `~/.config/fleet`, never what a tool has.** That is a link to a file that you cannot write.
- **A yes is up to the user.** A command that needs one changes nothing without it, prints a list and ends with `--yes CODE`. Show the user the whole list. Only if they say yes to it, run the same command again with that code. Never pass on a yes that they did not give.
- **Read the answer.** `refused` means that nothing changed there, and it says why. Tell the user. Do not delete or move a file that is in the way without asking.
- Add `--json` to read an answer with a program. `fleet --help` has every command.

## What to run

| The user wants | Do |
|---|---|
| To begin, or to share a new skill that one tool has | `fleet share`. It finds the skills and instructions of all tools and asks for one yes |
| To make a new skill for every tool | Make `~/.config/fleet/skills/NAME/SKILL.md`, name it as `"OWNER/NAME"` in the profile in `fleet.toml`, run `fleet sync`. `OWNER` is at the top of that file |
| To change a skill | Edit it in `~/.config/fleet/skills/NAME`, run `fleet sync` |
| To change a general instruction | Edit the file in `~/.config/fleet` that `parts` names for that tool in `fleet.toml`, run `fleet sync` |
| To take a skill away | Take it out of the profiles in `fleet.toml`, run `fleet remove OWNER/NAME` |
| To see first what would change | `fleet sync --dry-run` |
| To undo it | `fleet rollback ID`, with the ID at the end of the answer. The configuration stays, so change that too, or the next `fleet sync` does it again |
| To add another computer | `fleet add NAME`, with what they type after `ssh` |
| To know whether the configuration is right | `fleet config check` |

`fleet sync` asks nothing: the configuration is the permission. It also brings the other computers in `fleet.toml` up to date.

## Take care

- A skill can hold a script or a password. Before `~/.config/fleet` goes to Git or to anybody else, look for passwords in it, and ask the user.
- A name has lowercase letters, digits and single hyphens. A skill has no links and no `.git` in it.
- The same name with different files in two tools: `fleet share` leaves both alone. Show the user the difference and let them choose.
- Never use `sudo` for Fleet.
- A tool that is running can have read the old text already. It has the new one in a new session.
