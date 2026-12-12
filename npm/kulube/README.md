# kulube

Runs each container in a Linux virtual machine of its own, on macOS, Windows and Linux. A container shares no kernel,
files or processes with the host or with the other containers, which makes it a place for code you do not trust,
such as what an AI agent writes. It takes docker's commands (`run`, `exec`, `ps`, `logs`, `cp`, `build`, ...), and
`kulube serve` serves docker's Engine API, so docker's own command line and compose can drive it.

```sh
npm install -g kulube
kulube run --rm alpine:3.20 uname -a
```

This package holds only a small starter; npm installs the program for this computer with it
(`@kulube/darwin-arm64`, `@kulube/linux-x64`, `@kulube/linux-arm64` or `@kulube/win32-x64`): the program, the agent
each machine starts with, and the Linux kernel the machines boot.

What each system needs (the virtualization entitlement on macOS, Hyper-V's Virtual Machine Platform and an
administrator or a member of Hyper-V Administrators on Windows, QEMU and KVM on Linux) is in the
[README](https://github.com/esmworks/kulube#readme).

MIT License. The kernel is under the GNU GPL version 2 and its configuration under the Apache License 2.0; its source
and configuration are named in each release.
