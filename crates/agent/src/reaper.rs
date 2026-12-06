//! As PID 1 the agent inherits every orphaned process and must collect each one's exit, or they pile up as zombies.
//! One thread collects them all; a process the agent started itself has its exit handed to whoever waits for it. A
//! second collector (`Child::wait`) would race this one for the same exits, so the agent never waits on a child itself.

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
            let mut status = 0;
            let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
            if pid < 0 {
                // No child at all right now: look again shortly.
                std::thread::sleep(std::time::Duration::from_millis(20));
                continue;
            }
            if let Some(tx) = waiting().lock().unwrap().remove(&pid) {
                let _ = tx.send(status);
            }
        }
    });
}

/// Starts `command`; the receiver gets its wait status once it has ended. The table stays locked from the start until
/// the pid is in it, so an exit that comes at once still finds its waiter.
pub fn spawn(command: &mut Command) -> std::io::Result<(Child, Receiver<i32>)> {
    let mut table = waiting().lock().unwrap();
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
