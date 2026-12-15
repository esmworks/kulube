# Building kulube

## Parts

| Part | What it is |
| --- | --- |
| `apps/kulube` | The program. It pulls images, builds them from a Dockerfile, keeps machines with their disks, and runs one background process per running machine (`kulube machine-process NAME`) that holds its virtual machine. |
| `crates/agent` | The first process of every machine, a static Linux binary. It mounts the machine's disks, starts the image's command, runs what the host asks over vsock, keeps the machine's IP, trims its disks and reports its memory. It also answers, with its own TCP stack, the packets the guest sends to other containers' addresses. |
| `crates/protocol` | What the two say to each other. |
| `apps/desktop` | The desktop app (`kulube-desktop`), a workspace of its own. It talks to the program only through docker's Engine API, and starts a server when none answers. |
| `kernel/` | The Linux kernel the machines boot, built in a kulube machine (see its README). |

## Building

On macOS:

```sh
cargo build -p kulube
cargo build --release -p kulube-agent --target aarch64-unknown-linux-musl
cp target/aarch64-unknown-linux-musl/release/kulube-agent target/debug/
codesign -s - -f --entitlements apps/kulube/sign/kulube.entitlements target/debug/kulube
```

On macOS the program must be signed with the virtualization entitlement, or macOS refuses to make a machine.

On Windows and Linux:

- build the program there (`cargo build --release -p kulube`; on Windows with the MSVC toolchain);
- build the agent for x86_64 with `--target x86_64-unknown-linux-musl` from any host.

### Where the program looks for the agent and the kernel

| Part | Looked for |
| --- | --- |
| The agent | Beside the program, or at `KULUBE_AGENT` |
| The kernel | At `KULUBE_KERNEL`, beside the program as `kulube-kernel`, or as `kernel/Image` (`kernel/bzImage` on x86_64) in its data folder |

`kulube version` fails and says which is missing. Inside an app (`Kulube.app/Contents/MacOS/kulube`) it also looks for
the agent and the kernel in `Contents/Resources`.

The data folder is listed in the [README](../README.md#the-data-folder).

## Releases

### The archives

`scripts/package.sh [PLATFORM]` builds `dist/kulube-VERSION-PLATFORM.tar.gz` (a `.zip` for Windows): the program,
the agent and the kernel side by side, the kernel's configuration, and the licenses of everything in them
(`scripts/licenses.py`).

- The platforms are `macos-arm64` (the default), `linux-amd64`, `linux-arm64` and `windows-amd64`; for all but macOS,
  `KULUBE_PROGRAM` names the program built on that system.
- On macOS it signs ad hoc unless `KULUBE_SIGN_IDENTITY` names a Developer ID; Gatekeeper stops a downloaded program
  that is not signed with a Developer ID and notarized.

An archive is installed by unpacking it into `bin` in the data folder (`bin/kulube`, `bin/kulube.exe` on Windows),
where programs that use kulube in place of docker look for it when it is not on `PATH`.

### The desktop app

`scripts/desktop.sh` builds the desktop app, `dist/Kulube.app`, and `dist/Kulube-VERSION-macos-arm64.zip`: the app
with the program in `Contents/MacOS` and the agent, the kernel and the licenses in `Contents/Resources`.

| Setting | Effect |
| --- | --- |
| none | Signed ad hoc, so the app opens only on the Mac that built it |
| `KULUBE_SIGN_IDENTITY` | Signed with that Developer ID |
| `KULUBE_NOTARY_PROFILE` as well (a `notarytool` keychain profile) | Notarized and stapled |
| `KULUBE_BUNDLE_ID` | Sets the bundle identifier |

### The npm packages

`scripts/npm.sh` makes the npm packages from those unpacked archives in `dist/npm`: one per platform, and `kulube`,
which runs the one npm installed. Publish the platform packages first (`npm publish --access public` in each folder),
then `kulube`.
