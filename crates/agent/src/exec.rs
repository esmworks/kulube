//! One connection from the host: a process to run with its input and outputs carried as frames, or the shutdown.

use crate::reaper;
use kulube_protocol::{Exec, Request, frame, read_frame, read_request, write_frame};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long the outputs are still read after the process ended. A process it left behind may hold them open forever;
/// the exit is reported anyway once this has passed.
const DRAIN: Duration = Duration::from_secs(2);

pub fn handle(stream: File) -> io::Result<()> {
    let mut reader = stream.try_clone()?;
    let writer = Arc::new(Mutex::new(stream));
    let request = match read_request(&mut reader) {
        Ok(request) => request,
        // The host checks whether the agent is up by connecting and closing at once.
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
        Err(e) => return Err(e),
    };
    match request {
        Request::Exec(exec) => run(exec, reader, writer),
        Request::Start(exec) => {
            let started = crate::lifecycle::start_main(&exec);
            let mut w = writer.lock().unwrap();
            match started {
                Ok(()) => write_frame(&mut *w, frame::EXIT, &0i32.to_be_bytes()),
                Err(e) => write_frame(&mut *w, frame::FAILED, e.to_string().as_bytes()),
            }
        }
        Request::Memory { drop_caches } => {
            let report = crate::memory::report(drop_caches);
            let mut w = writer.lock().unwrap();
            match report {
                Ok(text) => {
                    write_frame(&mut *w, frame::STDOUT, &text)?;
                    write_frame(&mut *w, frame::EXIT, &0i32.to_be_bytes())
                }
                Err(e) => write_frame(&mut *w, frame::FAILED, e.to_string().as_bytes()),
            }
        }
        Request::Shutdown { grace_secs } => {
            let done = crate::lifecycle::shutdown(Duration::from_secs(grace_secs.into()));
            let mut w = writer.lock().unwrap();
            match done {
                Ok(()) => write_frame(&mut *w, frame::EXIT, &0i32.to_be_bytes()),
                Err(e) => write_frame(&mut *w, frame::FAILED, e.to_string().as_bytes()),
            }
        }
    }
}

/// The process `exec` describes: its arguments, exactly its environment, its folder, in a process group of its own so
/// that it can be ended with everything it starts.
pub fn command(exec: &Exec) -> io::Result<Command> {
    let Some(program) = exec.argv.first() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no command"));
    };
    let mut command = Command::new(program);
    command.args(&exec.argv[1..]).env_clear().current_dir(if exec.cwd.is_empty() { "/" } else { &exec.cwd });
    for pair in &exec.env {
        if let Some((name, value)) = pair.split_once('=') {
            command.env(name, value);
        }
    }
    command.process_group(0);
    Ok(command)
}

fn run(exec: Exec, mut reader: File, writer: Arc<Mutex<File>>) -> io::Result<()> {
    let program = exec.argv.first().cloned().unwrap_or_default();
    let mut command = match command(&exec) {
        Ok(command) => command,
        Err(e) => return write_frame(&mut *writer.lock().unwrap(), frame::FAILED, e.to_string().as_bytes()),
    };
    command
        .stdin(if exec.stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, exited) = match reaper::spawn(&mut command) {
        Ok(started) => started,
        Err(e) => {
            let message = format!("{program}: {e}");
            return write_frame(&mut *writer.lock().unwrap(), frame::FAILED, message.as_bytes());
        }
    };

    // The host's input, and its going away: when the connection closes before the process has ended, nobody can see
    // the process any more, so it is ended with everything it started.
    let group = child.id() as i32;
    let ended = Arc::new(AtomicBool::new(false));
    let mut input = child.stdin.take();
    let ended_seen = ended.clone();
    std::thread::spawn(move || {
        loop {
            match read_frame(&mut reader) {
                Ok(Some((frame::STDIN, payload))) => {
                    if input.as_mut().is_some_and(|i| i.write_all(&payload).is_err()) {
                        input = None;
                    }
                }
                Ok(Some((frame::STDIN_END, _))) => input = None,
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => {
                    // Once the process has ended its pid may belong to another process: kill only while it runs.
                    if !ended_seen.load(Ordering::SeqCst) {
                        unsafe { libc::kill(-group, libc::SIGKILL) };
                    }
                    return;
                }
            }
        }
    });

    let (drained_tx, drained) = channel::<()>();
    let mut pumps = 0;
    for (output, kind) in [
        (child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>), frame::STDOUT),
        (child.stderr.take().map(|o| Box::new(o) as Box<dyn Read + Send>), frame::STDERR),
    ] {
        let Some(mut output) = output else { continue };
        let writer = writer.clone();
        let drained_tx = drained_tx.clone();
        pumps += 1;
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(n) = output.read(&mut buf) {
                if n == 0 || write_frame(&mut *writer.lock().unwrap(), kind, &buf[..n]).is_err() {
                    break;
                }
            }
            let _ = drained_tx.send(());
        });
    }

    let status = exited.recv().map_err(|_| io::Error::other("the process's exit was lost"))?;
    ended.store(true, Ordering::SeqCst);
    let deadline = std::time::Instant::now() + DRAIN;
    for _ in 0..pumps {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if drained.recv_timeout(left).is_err() {
            break;
        }
    }
    let code = reaper::exit_code(status);
    write_frame(&mut *writer.lock().unwrap(), frame::EXIT, &code.to_be_bytes())
}
