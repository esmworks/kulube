//! Where kulube finds its kernel and agent, and where it keeps what it makes.

use anyhow::{Context, Result, bail};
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
    user_home().join("Library/Application Support/kulube")
}

#[cfg(target_os = "linux")]
fn system_home() -> PathBuf {
    match std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        Some(data) => PathBuf::from(data).join("kulube"),
        None => user_home().join(".local/share/kulube"),
    }
}

/// The user's home folder: `HOME`, else the one the user database gives, since a process started by a service or
/// through a machine's `exec` may have no `HOME`; a relative path would put kulube's data wherever it was started.
#[cfg(unix)]
fn user_home() -> PathBuf {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        return PathBuf::from(home);
    }
    let entry = unsafe { libc::getpwuid(libc::getuid()) };
    if !entry.is_null() {
        let dir = unsafe { std::ffi::CStr::from_ptr((*entry).pw_dir) };
        use std::os::unix::ffi::OsStrExt;
        return PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes()));
    }
    PathBuf::from("/")
}

#[cfg(windows)]
fn system_home() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("kulube")
}

/// A file that ships with this program: beside it, as a release archive unpacks, or in the `Resources` folder of the
/// app it is in (`Kulube.app/Contents/MacOS/kulube` finds `Contents/Resources`), where an app keeps what is not its
/// own code: the agent and the kernel are Linux's.
fn shipped(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let beside = exe.with_file_name(name);
    let in_app = exe.parent()?.parent()?.join("Resources").join(name);
    [beside, in_app].into_iter().find(|p| p.is_file())
}

/// The Linux kernel machines boot: `KULUBE_KERNEL`, else `kulube-kernel` shipped with this program, else
/// `kernel/Image` (`kernel/bzImage` on x86_64) under the home.
pub fn kernel() -> Result<PathBuf> {
    let beside = shipped("kulube-kernel");
    let path = std::env::var_os("KULUBE_KERNEL")
        .map(PathBuf::from)
        .or(beside)
        .unwrap_or_else(|| home().join("kernel").join(crate::arch::KERNEL));
    if !path.is_file() {
        bail!("no kernel at {} (set KULUBE_KERNEL)", path.display());
    }
    Ok(path)
}

/// The agent binary that becomes each machine's first process: `KULUBE_AGENT`, or `kulube-agent` shipped with this
/// program.
pub fn agent() -> Result<PathBuf> {
    let path = match std::env::var_os("KULUBE_AGENT") {
        Some(path) => PathBuf::from(path),
        None => shipped("kulube-agent").unwrap_or(std::env::current_exe()?.with_file_name("kulube-agent")),
    };
    if !path.is_file() {
        bail!("no agent at {} (set KULUBE_AGENT)", path.display());
    }
    Ok(path)
}

/// Holds kulube's lock until dropped, so that two callers naming images at once do not lose one another's tags: the
/// Engine API serves requests in parallel. It is not taken again while held: a second take in the same process waits
/// for ever.
pub fn lock() -> Result<std::fs::File> {
    std::fs::create_dir_all(home())?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home().join("lock"))
        .context("kulube's lock file cannot be opened")?;
    file.lock().context("kulube's lock cannot be taken")?;
    Ok(file)
}

/// A part for the names of files being written, different for every writer: the process and a count within it, so that
/// two writers of the same file, in one process or in two, never write over each other's half.
pub fn writer_tag() -> String {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!("{}-{}", std::process::id(), COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

/// Takes a lock of its own for `key`, so that one piece of work at a time is done for it across kulube's processes.
pub fn lock_for(key: &str) -> Result<std::fs::File> {
    use sha2::Digest;
    let folder = home().join("locks");
    std::fs::create_dir_all(&folder)?;
    let name: String = sha2::Sha256::digest(key.as_bytes()).iter().take(16).map(|b| format!("{b:02x}")).collect();
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join(name))
        .context("a lock file cannot be opened")?;
    file.lock().context("a lock cannot be taken")?;
    Ok(file)
}
