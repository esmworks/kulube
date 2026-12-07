//! One Linux virtual machine, made with what the host system offers: the Virtualization framework on macOS, the Host
//! Compute Service on Windows, and KVM through QEMU on Linux. Each backend gives the same `Machine`, a `Stream` to its
//! agent, and what its guest needs to know of it: its kernel's settings and how it names its disks.

use std::path::Path;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{BOOT_ARGS, Machine, Stream, close_write, disk_name, sole_disk};

#[cfg(windows)]
mod hcs;
#[cfg(windows)]
mod hns;
#[cfg(windows)]
pub use hcs::{BOOT_ARGS, Machine, Stream, close_write, disk_name, sole_disk};

#[cfg(target_os = "linux")]
mod qemu;
#[cfg(target_os = "linux")]
pub use qemu::{BOOT_ARGS, Machine, Stream, close_write, disk_name, sole_disk};

pub struct Spec<'a> {
    pub kernel: &'a Path,
    pub initrd: &'a Path,
    pub command_line: &'a str,
    pub memory_mb: u64,
    pub cpus: usize,
    /// Disk images, in order: the first is `disk_name(0)` inside.
    pub disks: &'a [Disk<'a>],
    /// Whether the machine can reach the internet through the host (NAT; nothing reaches the machine from outside).
    pub network: bool,
    /// The network card's address, `xx:xx:xx:xx:xx:xx`; a random one when not given. A host whose DHCP server gives
    /// the same address the same IP lets a machine that keeps its card keep its IP.
    pub mac: Option<&'a str>,
}

pub struct Disk<'a> {
    pub path: &'a Path,
    pub read_only: bool,
}

/// The kernel command line of a machine with `disks` disks: what the backend's kernel needs, the log level, the disks the agent waits for
/// before it answers, and `rest`. A machine that has a network takes its address with `ip=dhcp` in `rest`.
pub fn command_line(disks: usize, rest: &str) -> String {
    format!("{BOOT_ARGS} loglevel=4 kulube.disks={disks} {rest}").trim_end().to_string()
}
