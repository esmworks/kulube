# kulube

Runs Linux machines on macOS, Windows and Linux, and takes the docker commands a program already gives (`run -d`,
`exec [-i]`, `inspect`, `stop`, `start`, `rm`, `volume rm`, `build`, `image inspect`, `rmi`, `version`), so the
program can use it in place of docker. Each machine is a virtual machine of its own.

```sh
npm install -g kulube
kulube run-once alpine:3.20 uname -a
```

This package holds only a small starter; npm installs the program for this computer with it
(`@kulube/darwin-arm64`, `@kulube/linux-x64`, `@kulube/linux-arm64` or `@kulube/win32-x64`): the program, the agent
each machine starts with, and the Linux kernel the machines boot.

What each system needs (the virtualization entitlement on macOS, Hyper-V's Virtual Machine Platform and an
administrator or a member of Hyper-V Administrators on Windows, QEMU and KVM on Linux) is in the
[README](https://github.com/esmworks/kulube#readme).

Apache License 2.0. The kernel is under the GNU GPL version 2; its source and configuration are named in each
release.
