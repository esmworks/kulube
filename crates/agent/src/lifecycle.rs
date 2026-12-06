//! The machine's own process and the machine's end: the image's command runs as the main process, and the machine
//! shuts down when it ends or when the host asks.

use crate::reaper;
use kulube_protocol::Exec;
use std::io;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Whether a main process has been started; a machine has one.
static STARTED: Mutex<bool> = Mutex::new(false);

/// Whether the machine has been shut down. The main process ending and a stop from the host can both ask for it at
/// once; the second waits for the first and then finds the work done.
static SHUT_DOWN: Mutex<bool> = Mutex::new(false);

/// Starts the image's command with the console as its output. When it ends, the machine shuts down and powers off.
pub fn start_main(exec: &Exec) -> io::Result<()> {
    let mut started = STARTED.lock().unwrap_or_else(|p| p.into_inner());
    if *started {
        return Err(io::Error::other("the machine's process is started already"));
    }
    let mut command = crate::exec::command(exec)?;
    command.stdin(Stdio::null()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    let program = exec.argv.join(" ");
    let (_child, exited) =
        reaper::spawn(&mut command).map_err(|e| io::Error::new(e.kind(), format!("{program}: {e}")))?;
    *started = true;
    std::thread::spawn(move || {
        let status = exited.recv().unwrap_or(0);
        println!("kulube-agent: {program} ended with {}; the machine stops", reaper::exit_code(status));
        if let Err(e) = shutdown(Duration::from_secs(10)) {
            eprintln!("kulube-agent: the disk was not left clean: {e}");
        }
        unsafe { libc::reboot(libc::RB_POWER_OFF) };
    });
    Ok(())
}

/// Asks every process to end, kills those still there after `grace`, writes everything out and leaves the root
/// read-only, so that cutting the power after it loses nothing and leaves a clean file system.
pub fn shutdown(grace: Duration) -> io::Result<()> {
    let mut done = SHUT_DOWN.lock().unwrap_or_else(|p| p.into_inner());
    if *done {
        return Ok(());
    }
    *done = true;
    unsafe { libc::kill(-1, libc::SIGTERM) };
    wait_until_alone(grace);
    unsafe { libc::kill(-1, libc::SIGKILL) };
    wait_until_alone(Duration::from_millis(500));
    unsafe { libc::sync() };
    crate::trim::all();
    for target in ["/dev/shm", "/dev/pts", "/etc/resolv.conf", "/etc/hosts", "/etc/hostname"] {
        let target = std::ffi::CString::new(target)?;
        unsafe { libc::umount2(target.as_ptr(), libc::MNT_DETACH) };
    }
    for volume in crate::linux::volumes() {
        let target = std::ffi::CString::new(volume)?;
        let _ = crate::linux::mount("none", target.to_str().unwrap_or("/"), "", libc::MS_REMOUNT | libc::MS_RDONLY, "");
    }
    let root = crate::linux::mount("none", "/", "", libc::MS_REMOUNT | libc::MS_RDONLY, "");
    unsafe { libc::sync() };
    root
}

/// Waits until no process but the agent and the kernel's own is left, or `limit` has passed.
fn wait_until_alone(limit: Duration) {
    let began = Instant::now();
    while others_left() && began.elapsed() < limit {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn others_left() -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.filter_map(|e| e.ok()).filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()).any(|pid| {
        if pid <= 2 {
            return false;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let after_name = stat.rsplit_once(')').map(|(_, rest)| rest).unwrap_or("");
        let mut fields = after_name.split_whitespace();
        let state = fields.next().unwrap_or("Z");
        let parent: u32 = fields.next().and_then(|p| p.parse().ok()).unwrap_or(2);
        parent != 2 && state != "Z"
    })
}
