//! As PID 1 the agent inherits every orphaned process and must collect each one's exit, or they pile up as zombies.
//! One thread collects them all; a process the agent started itself has its exit handed to whoever waits for it.
//!
//! The standard library also collects one exit itself: that of a child whose program could not be started, while
//! `spawn` runs. So the collector first only looks at an exit (`WNOWAIT`), then takes the table's lock, which `spawn`
//! holds, and only then collects it; an exit the library took meanwhile is simply gone.

use std::collections::HashMap;
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};

/// The raw wait status of each started process, by pid.
static WAITING: OnceLock<Mutex<HashMap<i32, Sender<i32>>>> = OnceLock::new();

fn waiting() -> &'static Mutex<HashMap<i32, Sender<i32>>> {
    WAITING.get_or_init(Default::default)
}

pub fn start() {
    std::thread::spawn(|| {
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let looked = unsafe { libc::waitid(libc::P_ALL, 0, &mut info, libc::WEXITED | libc::WNOWAIT) };
            if looked != 0 {
                // No child at all right now: look again shortly.
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            let pid = unsafe { info.si_pid() };
            let mut table = table();
            let mut status = 0;
            if unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } != pid {
                continue;
            }
            if let Some(tx) = table.remove(&pid) {
                let _ = tx.send(status);
            }
        }
    });
}

/// The table, also after a thread panicked while holding it: a lost entry costs one waiter, a lost table every one.
fn table() -> std::sync::MutexGuard<'static, HashMap<i32, Sender<i32>>> {
    waiting().lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Starts `command`; the receiver gets its wait status once it has ended. The table stays locked from the start until
/// the pid is in it, so an exit that comes at once still finds its waiter.
pub fn spawn(command: &mut Command) -> std::io::Result<(Child, Receiver<i32>)> {
    let mut table = table();
    let child = command.spawn()?;
    let (tx, rx) = channel();
    table.insert(child.id() as i32, tx);
    Ok((child, rx))
}

/// The exit code a shell would report for a wait status.
pub fn exit_code(status: i32) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        255
    }
}
