//! Where kulube finds its kernel and agent, and where it keeps what it makes.

use anyhow::{Result, bail};
use std::path::PathBuf;

/// Where kulube keeps its blobs, base disks and images.
pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("KULUBE_HOME") {
        return PathBuf::from(dir);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/kulube")
}

/// The Linux kernel machines boot: `KULUBE_KERNEL`, else `kulube-kernel` beside this program (as a release archive
/// unpacks), else `kernel/Image` under the home.
pub fn kernel() -> Result<PathBuf> {
    let beside = std::env::current_exe().ok().map(|exe| exe.with_file_name("kulube-kernel")).filter(|p| p.is_file());
    let path =
        std::env::var_os("KULUBE_KERNEL").map(PathBuf::from).or(beside).unwrap_or_else(|| home().join("kernel/Image"));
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
