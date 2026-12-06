//! Where kulube finds its kernel and agent, and where it keeps what it makes.

use anyhow::{Result, bail};
use std::path::PathBuf;

/// Where kulube keeps its blobs, base disks and images: `KULUBE_HOME`, else the system's place for an application's
/// own data.
pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("KULUBE_HOME") {
        return PathBuf::from(dir);
    }
    system_home()
}

#[cfg(target_os = "macos")]
fn system_home() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/kulube")
}

#[cfg(target_os = "linux")]
fn system_home() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        Some(data) => PathBuf::from(data).join("kulube"),
        None => std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join(".local/share/kulube"),
    }
}

#[cfg(windows)]
fn system_home() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("kulube")
}

/// The Linux kernel machines boot: `KULUBE_KERNEL`, else `kulube-kernel` beside this program (as a release archive
/// unpacks), else `kernel/Image` (`kernel/bzImage` on x86_64) under the home.
pub fn kernel() -> Result<PathBuf> {
    let beside = std::env::current_exe().ok().map(|exe| exe.with_file_name("kulube-kernel")).filter(|p| p.is_file());
    let path =
        std::env::var_os("KULUBE_KERNEL").map(PathBuf::from).or(beside).unwrap_or_else(|| home().join("kernel").join(crate::arch::KERNEL));
    if !path.is_file() {
        bail!("no kernel at {} (set KULUBE_KERNEL)", path.display());
    }
    Ok(path)
}

/// The agent binary that becomes each machine's first process: `KULUBE_AGENT`, or `kulube-agent` beside this program.
pub fn agent() -> Result<PathBuf> {
    let path = match std::env::var_os("KULUBE_AGENT") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()?.with_file_name("kulube-agent"),
    };
    if !path.is_file() {
        bail!("no agent at {} (set KULUBE_AGENT)", path.display());
    }
    Ok(path)
}
