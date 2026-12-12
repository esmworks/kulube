# kulube

Runs each container in a Linux virtual machine of its own, on macOS, Windows and Linux. A container shares no
kernel, files or processes with the host or with the other containers; it has its own network card behind NAT. On
macOS it reaches another container only through a network the two share (on Windows the machines are on one NAT
network and can reach each other's addresses). That makes it a place for code you do not trust,
such as what an AI agent writes, and it is small enough to ship inside another program, which then needs no
container engine installed.

It speaks docker. The `kulube` command takes docker's verbs (`run [-d] [-it] [--rm] [-p]`, `create`, `start`,
`stop`, `rm`, `ps`, `logs [-f]`, `exec [-it]`, `cp`, `wait`, `attach`, `inspect`, `images`, `tag`, `rmi`,
`build`, `volume`), and `kulube serve` answers docker's Engine API on a local socket, so the `docker` command line and
compose work with it, with the differences listed below.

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

## With docker's tools

```sh
kulube serve &
export DOCKER_HOST="unix://$HOME/Library/Application Support/kulube/docker.sock"
docker run --rm alpine:3.20 echo hello
docker compose up
```

The socket is `docker.sock` in the data folder (below), or the path given with `--socket`; only its owner may use
it. What differs from docker:

- **Builds** go through the classic builder: `DOCKER_BUILDKIT=0 docker build .`. BuildKit, which `docker build`
  and `docker buildx` use by default, is not served.
- **Volumes** are named volumes only, each a disk of its own. A folder of the host (`-v /path:/in/container`) is
  refused, since sharing the host's files is what the machines are kept from.
- **Networks.** A container on a named network (compose makes one per project) gets an address in 10.89.0.0/16,
  and the containers on the same network reach it by its name, its aliases (compose's service names) or that
  address. TCP only for now: no UDP between containers, and no IPv6. As with docker, the default `bridge` network
  gives no names. Through kulube, containers that share no network cannot reach each other; on Windows their
network cards still can (see above).
- **The internet** of a container can be switched off while it keeps its networks and its peers: made with the
  label `kulube.internet=off`, or switched at any time with `POST /containers/{id}/internet` and `{"On": false}`.
  The host takes its network card off, so nothing in the container can switch it back. A container only on
  `--internal` networks has no internet either. Not on Windows yet, where such a container does not start.
- **Stats** (`docker stats`) are the guest's: the memory its processes use and its CPUs' time.
- **Snapshots** are kulube's own: `GET` and `POST /containers/{id}/snapshots` (`{"Name": "..."}`) list and take a
  copy of a container's root disk, running or not, `POST /containers/{id}/snapshots/{name}/restore` puts a stopped
  container back to one, and `DELETE` removes one. Its volumes are not in it. On Windows the container must be
  stopped to take one.
- **Size.** A machine's memory and CPUs are fixed while it runs: `docker update --memory --cpus` keeps a new size
  for its next start and says so. CPUs are whole ones, rounded up. kulube does not start a container again by
  itself, so `--restart` policies other than `no` are refused.
- **Default size.** A container made without `--memory` or `--cpus` gets the size kept in `defaults.json` in the
  data folder, 2 GB and 2 CPUs until changed in the desktop app's settings or with `GET` and `POST
  /kulube/defaults` (`{"Memory": bytes, "NanoCpus": n}`).
- **Windows.** Whether the docker command line there reaches the socket (it expects a named pipe) has not been
  tried.

## What a container costs

Measured on an Apple M3 Pro with 18 GB, with `alpine:3.20`:

| | |
| --- | --- |
| `docker run --rm alpine true`, from the command to its exit | 0.84 s |
| `docker run -d` until `docker exec` answers | 0.43 to 0.61 s |
| memory of an idle container: its virtual machine and its machine process | about 125 MB and 17 MB |
| TCP between two containers on a network | about 110 MB/s |

A machine is given 2 GB unless told otherwise (`--memory`, or the default size above), and gives what its guest does not use back to the host
after a while; the figures above are after that.

## Parts

- `apps/kulube`: the program. It pulls images, builds them from a Dockerfile, keeps machines with their disks, and
  runs one background process per running machine (`kulube machine-process NAME`) that holds its virtual machine.
- `crates/agent`: the first process of every machine, a static Linux binary. It mounts the machine's disks, starts
  the image's command, runs what the host asks over vsock, keeps the machine's IP, trims its disks and reports its
  memory. It also answers, with its own TCP stack, the packets the guest sends to other containers' addresses.
- `crates/protocol`: what the two say to each other.
- `apps/desktop`: the desktop app (`kulube-desktop`), a workspace of its own. It talks to the program only through
  docker's Engine API, and starts a server when none answers.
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
Inside an app (`Kulube.app/Contents/MacOS/kulube`) it also looks for the agent and the kernel in
`Contents/Resources`.

The data folder is `KULUBE_HOME`, else `~/Library/Application Support/kulube` on macOS, `$XDG_DATA_HOME/kulube`
(`~/.local/share/kulube`) on Linux and `%LOCALAPPDATA%\kulube` on Windows.

## Releases

`scripts/package.sh [PLATFORM]` builds `dist/kulube-VERSION-PLATFORM.tar.gz` (a `.zip` for Windows): the program,
the agent and the kernel side by side, the kernel's configuration, and the licenses of everything in them
(`scripts/licenses.py`). The platforms are `macos-arm64` (the default), `linux-amd64`, `linux-arm64` and
`windows-amd64`; for all but macOS, `KULUBE_PROGRAM` names the program built on that system. On macOS it signs ad hoc
unless `KULUBE_SIGN_IDENTITY` names a Developer ID; Gatekeeper stops a downloaded program that is not signed with a
Developer ID and notarized.

`scripts/desktop.sh` builds the desktop app, `dist/Kulube.app`, and `dist/Kulube-VERSION-macos-arm64.zip`: the app
with the program in `Contents/MacOS` and the agent, the kernel and the licenses in `Contents/Resources`. It signs ad
hoc, so the app opens only on the Mac that built it, unless `KULUBE_SIGN_IDENTITY` names a Developer ID; with
`KULUBE_NOTARY_PROFILE` (a `notarytool` keychain profile) as well, it is notarized and stapled. `KULUBE_BUNDLE_ID`
sets the bundle identifier.

`scripts/npm.sh` makes the npm packages from those unpacked archives in `dist/npm`: one per platform, and `kulube`,
which runs the one npm installed. Publish the platform packages first (`npm publish --access public` in each folder),
then `kulube`.

An archive is installed by unpacking it into `bin` in the data folder (`bin/kulube`, `bin/kulube.exe` on Windows),
where programs that use kulube in place of docker look for it when it is not on `PATH`.

## License

MIT License. The kernel is under the GNU GPL version 2, and its configuration under the Apache License 2.0; see `NOTICE`.

Docker is a trademark of Docker, Inc. kulube is not affiliated with or endorsed by Docker, Inc.
