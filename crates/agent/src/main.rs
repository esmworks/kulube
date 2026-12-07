//! The first process of a kulube virtual machine. The kernel starts it as PID 1: it mounts what Linux programs expect,
//! makes the machine's disk its root when it has one, and runs what the host asks for over vsock, which needs no
//! network inside the machine.

#[cfg(target_os = "linux")]
mod dhcp;
#[cfg(target_os = "linux")]
mod exec;
#[cfg(target_os = "linux")]
mod files;
#[cfg(target_os = "linux")]
mod forward;
#[cfg(target_os = "linux")]
mod lifecycle;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod memory;
#[cfg(target_os = "linux")]
mod peers;
#[cfg(target_os = "linux")]
mod pty;
#[cfg(target_os = "linux")]
mod reaper;
#[cfg(target_os = "linux")]
mod trim;
#[cfg(target_os = "linux")]
mod tun;

#[cfg(target_os = "linux")]
fn main() {
    linux::run()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("kulube-agent runs inside a kulube virtual machine, which is Linux.");
    std::process::exit(2);
}
