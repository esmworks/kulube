//! The kulube server the app talks to: the one already answering on kulube's socket, or one the app starts and
//! later stops. A server the app did not start is never stopped by it.

use crate::client::Client;
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// kulube's data folder, found as kulube finds it: `KULUBE_HOME`, else the system's place for an app's data.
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

#[cfg(windows)]
fn system_home() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_default().join("kulube")
}

#[cfg(unix)]
fn user_home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// The socket `kulube serve` listens on when not told another.
pub fn socket() -> PathBuf {
    home().join("docker.sock")
}

/// The kulube program to start a server with: `KULUBE_PROGRAM`, the one beside this app, the one in kulube's data
/// folder (where a release archive goes), or the first on `PATH` (where npm puts it).
pub fn program() -> Option<PathBuf> {
    let name = if cfg!(windows) { "kulube.exe" } else { "kulube" };
    let named = std::env::var_os("KULUBE_PROGRAM").map(PathBuf::from);
    let beside = std::env::current_exe().ok().map(|exe| exe.with_file_name(name));
    let installed = Some(home().join("bin").join(name));
    let on_path = std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join(name)).find(|p| p.is_file()));
    [named, beside, installed, on_path].into_iter().flatten().find(|p| p.is_file())
}

/// A server this app started, stopped when the app goes.
pub struct Started {
    child: Child,
}

impl Started {
    pub fn stop(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Reaches kulube's server, starting one when none answers and `may_start`. Returns the server it started, if it did.
pub fn connect(may_start: bool) -> Result<(Client, Option<Started>)> {
    let client = Client::new(socket());
    if client.answers() {
        return Ok((client, None));
    }
    if !may_start {
        bail!("no server answers on {}", client.socket().display());
    }
    let Some(program) = program() else {
        bail!("kulube is not installed: install it with npm install -g kulube, or name it with KULUBE_PROGRAM");
    };
    let child = Command::new(&program)
        .arg("serve")
        .arg("--socket")
        .arg(client.socket())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("{} did not start", program.display()))?;
    let mut started = Started { child };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if client.answers() {
            return Ok((client, Some(started)));
        }
        if let Ok(Some(status)) = started.child.try_wait() {
            bail!("kulube serve stopped at once ({status})");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    started.stop();
    bail!("kulube serve did not answer on {} within 5 seconds", client.socket().display())
}
