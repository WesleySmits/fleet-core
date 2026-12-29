# Install Fleet, check it and remove it

The installer downloads the [latest stable release](https://github.com/WesleySmits/fleet-core/releases/latest).

## Install it

Open a terminal, paste this line and press Enter:

```sh
curl -fsSL https://github.com/WesleySmits/fleet-core/releases/latest/download/install.sh | sh
```

```text
Downloading fleet-0.5.0-macos-arm64.tar.gz
Installed Fleet 0.5.0 at /Users/example/.local/bin/fleet
New windows find it, because of a line in /Users/example/.zshrc. In this window, type first: export PATH="$HOME/.local/bin:$PATH"
Type next: fleet share
```

**To update Fleet, paste the same line again.** After a successful installation, run `~/.local/bin/fleet share` to update the bundled skill. Repeat the `~/.local/bin/fleet add` command for each other computer to update Fleet there.

| Your computer | What it needs |
| --- | --- |
| Mac (`macos-arm64`) | Apple Silicon and macOS 11.0 or later |
| Linux (`linux-x86_64`) | A 64-bit Intel or AMD processor and glibc 2.34 or later, such as Ubuntu 22.04, Debian 12 or Red Hat Enterprise Linux 9 |

These numbers come from the program itself, which names the oldest system that it accepts. The files are tried on macOS 15 and on Ubuntu 22.04, 24.04 and 26.04, not on anything older. On Linux, `ldd --version` shows your glibc. Alpine Linux does not have it, so Fleet does not run there. On Windows it does not run either.

On the three versions of Ubuntu, GitHub installs the same file in an empty home folder and starts it. More is tried only on Ubuntu 26.04 LTS, with systemd 259 and OpenSSH 10.2. There, [a script](../ci/linux-trial.sh) uses the program of that file as you would:

- It shares a skill and general instructions, adds a second computer with `fleet add`, syncs, and undoes that.
- It has files of somebody else in the way, a computer that was not allowed to do something, and a connection that breaks in the middle.
- It looks with `fleet status`, `computer`, `processes`, `services` with its timers, `disk`, `projects` and `worktrees`, here and with `--target`.
- It deletes a folder with packages and a worktree on a disk with ext4, here and with `--target`, and is refused one that has to stay. Everything on that disk was made for this.

The second computer there is another user of the same one, reached with the real `ssh`. The tests of the program itself run on Ubuntu 24.04 and 26.04, also those that stop a deletion at every point or change something during it. No other Linux is tried, and no processor that is not Intel or AMD.

## What the installer does

1. It downloads the file for your system and `SHA256SUMS`, only over https, and compares [the checksum](#what-the-checksum-proves-and-what-it-does-not).
2. It takes only the program out of that file, and starts it once to see that it works here.
3. It puts the program at `~/.local/bin/fleet`, in one step: you have the old program or the new one, never half of one.
4. If typing `fleet` would not find it, it adds one line to the file that your shell reads for every new window: `.zshrc` for zsh, `.bashrc` for bash on Linux, and `.bash_profile`, `.bash_login` or `.profile` for bash on a Mac. The line ends with `# added by Fleet Core` and is added once.

If something is wrong, it says so and changes nothing, also after Ctrl-C. At most an empty folder `~/.local/bin` stays. It never uses `sudo`, and stops if you do. If it is killed or the computer goes off, a folder `~/.local/bin/.fleet-install.*` can stay behind. You can delete that.

- **Something else named `fleet` stays.** There are other programs with that name. If one is at `~/.local/bin/fleet`, the installer stops. If one is somewhere else and comes first, the installer says where, and does not touch your startup file.
- **A startup file that is a link stays as it is,** and so does one that cannot be written or found, or that of another shell. Then the installer says what you can do yourself.

To read it before you run it, download it first:

```sh
curl -fsSLO https://github.com/WesleySmits/fleet-core/releases/latest/download/install.sh
less install.sh
sh install.sh
```

With `curl ... | FLEET_INSTALL_NO_PATH=1 sh` it leaves your startup file alone.

## Without the installer

Download the file for your system and `SHA256SUMS` from [the releases](https://github.com/WesleySmits/fleet-core/releases) into one folder, open a terminal in that folder, and type:

```sh
shasum -a 256 --ignore-missing -c SHA256SUMS
```

If your Linux does not have `shasum`, use `sha256sum` without `-a 256`. The answer must be the name of the file and `OK`. If it says `FAILED`, do not use the file. Throw it away and download both again.

Then unpack it and ask for the version. Use the name of your own file here, so on Linux `fleet-0.5.0-linux-x86_64`:

```sh
tar -xzf fleet-0.5.0-macos-arm64.tar.gz
fleet-0.5.0-macos-arm64/fleet version
```

Next to the program are its licence, the README, and `THIRD-PARTY-LICENSES` with the licences of all software that is part of it. `sbom.cdx.json` is the same list of parts for a program that looks for known problems in them, in the format CycloneDX 1.6. Such a program often skips the standard library of Rust, which has only a name and a version there.

## What the checksum proves, and what it does not

A checksum is a long number made from every byte of a file. If one byte is different, the number is different. So it proves that the file arrived whole.

It does **not** prove who made it. Somebody who can replace the file can replace the checksum next to it as well, and the installer too. With the installer you trust GitHub, the connection to it, and who can make a release in this repository.

## Check where it comes from

GitHub signs a statement for each file of a release: which repository, tag and workflow made it. With [the GitHub command line](https://cli.github.com), after `gh auth login`, you can check that for a file that you downloaded. Give the version that you expect:

```sh
gh attestation verify fleet-0.5.0-macos-arm64.tar.gz \
  --repo WesleySmits/fleet-core \
  --signer-workflow WesleySmits/fleet-core/.github/workflows/release.yml \
  --source-ref refs/tags/v0.5.0
```

That works for `install.sh` and `SHA256SUMS` too, but not for the unpacked program. The installer does not do this check, because most people do not have `gh`.

It proves that the release workflow of this repository signed exactly these bytes, when it ran for that tag. Leave out the last two lines, and it also accepts what another workflow or branch signed, or an older release under a new name. It does not prove that the source is good: whoever may push a tag to this repository can have files signed like this.

You can check more if you know Rust. The same commit gives the same bytes in any folder, if the compiler, the linker and the system are the same too. You need Rust with its sources (`rustup component add rust-src`) and `jq`, and on Linux also `objdump` and `shasum`. This makes the file for your system again, in a folder that must not exist yet:

```sh
ci/package.sh target/files
```

## What macOS does with it

Apple does not know this program: it is not signed with a developer account and not notarised, which means that Apple did not check it.

**With the installer you get no warning.** macOS only stops a program with the mark of a download, and `curl` does not give that mark. So no warning does not mean that Apple checked the program. A Mac that somebody manages for you can have stricter rules.

**A browser does mark what it downloads,** and the mark stays on the program when you unpack it. macOS then refuses to start it, and says that it cannot check whether it is free of malware. That is a message about a missing signature. It does not mean that something was found. The easiest way out is the installer. If the checksum is right and you trust the place that the file came from, you can also allow this one program: open System Settings, go to Privacy & Security, and choose Open Anyway next to the message about `fleet`. Never turn this protection off for the whole computer.

## Remove Fleet

Do the first three while you still have the program:

1. If the system measures this computer, end that with [`fleet monitor stop`](monitor.md).
2. Skills that Fleet placed are links into its own folder. Take away the ones that you do not want to keep with [`fleet remove`](sync.md#remove-a-skill), and [general instructions](sync.md#general-instructions) with `fleet rollback`. Links that you leave lead to nothing after step 5.
3. If another computer controls this one, run [`fleet pair revoke`](pairing.md#take-it-back).
4. Delete the program: `rm ~/.local/bin/fleet`. Then delete the line that ends with `# added by Fleet Core` from your startup file. Leave it if you have other programs in `~/.local/bin`.
5. Delete [the state folder](storage.md#where), on a Mac `~/Library/Application Support/fleet`. After that nothing can be undone any more.

Your own texts in `~/.config/fleet` are not in there. Keep them, or delete them too.

## Make a release

This is for whoever maintains this repository.

1. Set `version` in `Cargo.toml` and let that go to `main`.
2. If there is a draft of the same version already, delete it first. Then push a tag with the same version, such as `v0.5.0`. [The workflow](../.github/workflows/release.yml) stops if they differ, if the tag moves in the meantime, or if its commit is not in `main`. Otherwise it builds both files, installs them on clean computers, has GitHub sign where they come from, and makes a draft.
3. Review the draft on GitHub and publish it. The workflow marks versions such as `v1.0.0-rc.1` as prereleases. The default installer skips them.

Keep immutable releases enabled under Settings → Releases. You can edit the draft until you publish it. After publication, GitHub locks the tag and release files.

After publishing, run `gh release verify` with the new tag, for example `gh release verify v0.5.0`. [Verify the build attestation](#check-where-it-comes-from) for each file using that same tag.

Test the installer on macOS and Linux without signing in to GitHub. For a stable release, use the [standard install command](#install-it) and check that `~/.local/bin/fleet version` reports the published version.

For a prerelease, download both the installer and its files from the exact tag. Replace the example tag below and check the reported version.

```sh
tag=v1.0.0-rc.1
release="https://github.com/WesleySmits/fleet-core/releases/download/$tag"
installer=$(curl -fsSL "$release/install.sh") &&
  FLEET_INSTALL_FROM="$release" sh -c "${installer:?Empty installer}" &&
  ~/.local/bin/fleet version
```
