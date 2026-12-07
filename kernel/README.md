# kulube's kernel

Every machine boots the same Linux kernel: `Image` on arm64 (macOS and arm64 Linux), `bzImage` on x86_64 (Windows
and x86_64 Linux). kulube looks for it at `KULUBE_KERNEL`, beside itself as `kulube-kernel`, or under its data
folder at `kernel/Image` (`kernel/bzImage`).

```sh
KULUBE=kulube kernel/make.sh ~/Library/Application\ Support/kulube/kernel/Image
KARCH=x86_64 kernel/make.sh            # writes kernel/bzImage
```

The x86_64 kernel is built in the same arm64 machine with Debian's cross compiler. Its configuration
(`config-x86_64`) also takes `fragment-x86_64`, the settings that must hold, and the build stops if `make
olddefconfig` drops one: the Hyper-V drivers (VMBus, storage, network, sockets, balloon), the serial console
Windows reads, and KVM with vhost-vsock, so that a machine can run kulube's Linux machines of its own. On Hyper-V,
`initcall_blacklist=virtio_vsock_init` keeps the virtio vsock driver from taking the guest's one vsock transport.

`make.sh` makes a Debian machine with kulube (`kulube-kernel-build`, 6 CPUs and 4 GB), sends it `config` and
`build.sh`, and copies the built kernel out. `build.sh` downloads the kernel.org release it names, checks its
SHA-256, builds `Image` with `config`, and leaves `config` as `make olddefconfig` completed it, which `make.sh`
copies back here; a change of version shows in the diff of `config`. The machine and its volume (which keeps the
download) stay for the next build; remove them with `kulube rm -f kulube-kernel-build` and
`kulube volume rm kulube-kernel-build`.

Every driver the machines need is built in, so there are no modules. The configuration covers what the
machines use: virtio block, network, console, vsock, entropy and memory balloon devices, ext4, overlay and cgroup2.

The kernel is under the GNU GPL version 2; distributing `Image` means offering its source, which is the release
`build.sh` names with `config`.
