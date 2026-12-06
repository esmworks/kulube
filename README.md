# kulube

Runs Linux machines on a Mac with Apple silicon, through the macOS Virtualization framework, and takes the docker
commands a program already gives (`run -d`, `exec [-i]`, `inspect`, `stop`, `start`, `rm`, `volume rm`, `build`,
`image inspect`, `rmi`, `version`), so the program can use it in place of docker. Each machine is a virtual machine of
its own, made from an image's files; nothing of the Mac is shared with it but the network, through NAT.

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

The program must be signed with the virtualization entitlement, or macOS refuses to make a machine. It looks for the
agent beside itself (or at `KULUBE_AGENT`) and for the kernel at `KULUBE_KERNEL`, beside itself as `kulube-kernel`, or
at `~/Library/Application Support/kulube/kernel/Image`; `kulube version` fails and says which is missing.

## Releases

`scripts/package.sh` builds `dist/kulube-VERSION-macos-arm64.tar.gz`: the program, the agent and the kernel side by
side, the kernel's configuration, and the licenses of everything in them (`scripts/licenses.py`). It signs ad hoc
unless `KULUBE_SIGN_IDENTITY` names a Developer ID; Gatekeeper stops a downloaded program that is not signed with
a Developer ID and notarized.

## License

Apache License 2.0. The kernel is under the GNU GPL version 2; see `NOTICE`.
