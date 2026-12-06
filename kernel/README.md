# kulube's kernel

Every machine boots the same Linux kernel, `Image`. kulube looks for it at `KULUBE_KERNEL`, or at
`~/Library/Application Support/kulube/kernel/Image`.

```sh
KULUBE=kulube kernel/make.sh ~/Library/Application\ Support/kulube/kernel/Image
```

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
