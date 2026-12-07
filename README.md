# kulube

Runs Linux machines on macOS, Windows and Linux, and takes the docker commands a program already gives (`run -d`,
`exec [-i]`, `inspect`, `stop`, `start`, `rm`, `volume rm`, `build`, `image inspect`, `rmi`, `version`), so the
program can use it in place of docker. Each machine is a virtual machine of its own, made from an image's files;
nothing of the host is shared with it but the network, through NAT.

| Host | Hypervisor | Needs |
| --- | --- | --- |
| macOS on Apple silicon | Virtualization framework | the program signed with the virtualization entitlement |
| Windows 10 or 11, x64 | Host Compute Service (Hyper-V) | the Virtual Machine Platform feature on; an administrator or a member of Hyper-V Administrators |
| Linux, x86_64 or arm64 | KVM through QEMU | QEMU (`qemu-system-x86` or `qemu-system-arm`), access to `/dev/kvm` and `/dev/vhost-vsock` |

The guest is the same everywhere: the agent and a kernel built for the host's processor (`Image` for arm64,
`bzImage` for x86_64), with virtio devices on macOS and Linux and Hyper-V's on Windows.

- **Windows.** Turn the feature on once with `Enable-WindowsOptionalFeature -Online -FeatureName
  VirtualMachinePlatform` (it needs a restart). Machines get their network from a NAT network kulube makes
  (`kulube`, 172.29.208.0/24); disks are VHDX files, and a machine's disk is a differencing disk on its image's, so
  an image's disk stays while a machine made from it does. A machine's IP may change when it starts again.
  `KULUBE_NESTED=1` gives the machines made after it the processor's virtualization extensions, so that they can
  run machines of their own.
- **Linux.** Add the user to the group of `/dev/kvm` (usually `kvm`) and load `vhost_vsock` if `/dev/vhost-vsock`
  is missing; `kulube version` says which is wanting. `KULUBE_QEMU` names another QEMU program. Disks are sparse raw
  files, copied with reflinks where the file system has them (Btrfs, XFS).

## Installing

```sh
npm install -g kulube
kulube run-once alpine:3.20 uname -a
```

npm installs the program for this computer (`@kulube/darwin-arm64`, `@kulube/linux-x64`, `@kulube/linux-arm64` or
`@kulube/win32-x64`) with the agent and the kernel beside it. The same files are in each
[release](https://github.com/esmworks/kulube/releases) as an archive; put the files of its folder in `bin` in the data folder (below).
macOS stops a downloaded archive's program, which is signed ad hoc and not notarized, until `xattr -d
com.apple.quarantine kulube` is run on it; a program npm installed carries no such mark.

## Parts

- `apps/kulube`: the program. It pulls images, builds them from a Dockerfile, keeps machines with their disks, and
  runs one background process per running machine (`kulube machine-process NAME`) that holds its virtual machine.
- `crates/agent`: the first process of every machine, a static Linux binary. It mounts the machine's disks, starts
  the image's command, runs what the host asks over vsock, keeps the machine's IP, trims its disks and reports its
  memory.
- `crates/protocol`: what the two say to each other.
- `kernel/`: the Linux kernel the machines boot, built in a kulube machine (see its README).

## Building

```sh
cargo build -p kulube
cargo build --release -p kulube-agent --target aarch64-unknown-linux-musl
cp target/aarch64-unknown-linux-musl/release/kulube-agent target/debug/
codesign -s - -f --entitlements apps/kulube/sign/kulube.entitlements target/debug/kulube
```

On macOS the program must be signed with the virtualization entitlement, or macOS refuses to make a machine. On
Windows and Linux build the program there (`cargo build --release -p kulube`; on Windows with the MSVC toolchain),
and the agent for x86_64 with `--target x86_64-unknown-linux-musl` from any host. The program looks for the agent
beside itself (or at `KULUBE_AGENT`) and for the kernel at `KULUBE_KERNEL`, beside itself as `kulube-kernel`, or as
`kernel/Image` (`kernel/bzImage` on x86_64) in its data folder; `kulube version` fails and says which is missing.

The data folder is `KULUBE_HOME`, else `~/Library/Application Support/kulube` on macOS, `$XDG_DATA_HOME/kulube`
(`~/.local/share/kulube`) on Linux and `%LOCALAPPDATA%\kulube` on Windows.

## Releases

`scripts/package.sh [PLATFORM]` builds `dist/kulube-VERSION-PLATFORM.tar.gz` (a `.zip` for Windows): the program,
the agent and the kernel side by side, the kernel's configuration, and the licenses of everything in them
(`scripts/licenses.py`). The platforms are `macos-arm64` (the default), `linux-amd64`, `linux-arm64` and
`windows-amd64`; for all but macOS, `KULUBE_PROGRAM` names the program built on that system. On macOS it signs ad hoc
unless `KULUBE_SIGN_IDENTITY` names a Developer ID; Gatekeeper stops a downloaded program that is not signed with a
Developer ID and notarized.

`scripts/npm.sh` makes the npm packages from those unpacked archives in `dist/npm`: one per platform, and `kulube`,
which runs the one npm installed. Publish the platform packages first (`npm publish --access public` in each folder),
then `kulube`.

An archive is installed by unpacking it into `bin` in the data folder (`bin/kulube`, `bin/kulube.exe` on Windows),
where programs that use kulube in place of docker look for it when it is not on `PATH`.

## License

Apache License 2.0. The kernel is under the GNU GPL version 2; see `NOTICE`.
