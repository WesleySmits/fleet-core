# Check a Fleet file

Fleet comes as one file, such as `fleet-0.1.0-macos-arm64.tar.gz`, with a second file next to it: `SHA256SUMS`. That second file holds a checksum: a long number made from every byte of the first. If one byte is different, the number is different.

There is no download page yet. These files are made for tests.

## Which file

| File | Runs on |
| --- | --- |
| `macos-arm64` | A Mac with Apple Silicon and macOS 11.0 or later |
| `linux-x86_64` | A 64-bit Intel or AMD computer with Linux and glibc 2.34 or later, such as Ubuntu 22.04, Debian 12 or Red Hat Enterprise Linux 9 |

These numbers come from the program itself, which names the oldest system that it accepts. The files are tried on macOS 15 and Ubuntu 22.04, not on anything older. On Linux, `ldd --version` shows your glibc. Alpine Linux does not have it, so Fleet does not run there.

## Check it

Put both files in one folder, open a terminal in that folder, and type:

```sh
shasum -a 256 -c SHA256SUMS
```

If your Linux does not have `shasum`, use `sha256sum -c SHA256SUMS`. The answer must be the name of the file and `OK`. If it says `FAILED`, do not use the file. Throw it away and download both again.

Then unpack it and ask for the version. Use the name of your own file here, so on Linux `fleet-0.1.0-linux-x86_64`:

```sh
tar -xzf fleet-0.1.0-macos-arm64.tar.gz
fleet-0.1.0-macos-arm64/fleet version
```

Next to the program are its licence, the README, and `THIRD-PARTY-LICENSES` with the licences of all software that is part of it.

## What this proves, and what it does not

It proves that the file arrived whole: it is the same file that the checksum was made from.

It does **not** prove who made it. Somebody who can replace the file can replace the checksum next to it as well. Nothing is signed yet, so for now you trust the place that you got both files from.

You can check more if you know Rust. The same commit gives the same bytes in any folder, if the compiler, the linker and the system are the same too. You need Rust with its sources (`rustup component add rust-src`) and `jq`, and on Linux also `objdump` and `shasum`. This makes both files again, in a folder that must not exist yet:

```sh
ci/package.sh target/files
```

## What macOS does with it

Apple does not know this program: it is not signed with a developer account and not notarised, which means that Apple did not check it. A browser marks what it downloads, and the mark stays on the program when you unpack it. macOS then refuses to start it, and says that it cannot check whether it is free of malware. That is a message about a missing signature. It does not mean that something was found.

If the checksum is right and you trust the place that the file came from, you can allow this one program: open System Settings, go to Privacy & Security, and choose Open Anyway next to the message about `fleet`. Never turn this protection off for the whole computer.
