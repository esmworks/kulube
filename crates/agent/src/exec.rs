//! One connection from the host: a process to run with its input and outputs carried as frames, the machine's own
//! process, a connection to a port, or the shutdown.

use crate::reaper;
use kulube_protocol::{Exec, Request, frame, read_frame, read_request, write_frame};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long the outputs are still read after the process ended. A process it left behind may hold them open forever;
/// the exit is reported anyway once this has passed.
const DRAIN: Duration = Duration::from_secs(2);

pub type Writer = Arc<Mutex<File>>;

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
        Request::Start(exec) => crate::lifecycle::run_main(exec, reader, writer),
        Request::Connect { port } => crate::forward::connect(port, reader, writer),
        Request::Network { address, hosts } => crate::peers::network(address, hosts, reader, writer),
        Request::Answer { id, accept } => crate::peers::answer(id, accept, reader),
        Request::Inbound { from, port } => crate::peers::inbound(from, port, reader),
        Request::Stat { path } => crate::files::stat(&path, writer),
        Request::Archive { path } => crate::files::archive(&path, writer),
        Request::Extract { path } => crate::files::extract(&path, reader, writer),
        Request::Memory { drop_caches } => {
            let report = crate::memory::report(drop_caches);
            let mut w = writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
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
            let mut w = writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match done {
                Ok(()) => write_frame(&mut *w, frame::EXIT, &0i32.to_be_bytes()),
                Err(e) => write_frame(&mut *w, frame::FAILED, e.to_string().as_bytes()),
            }
        }
    }
}

/// A started process and the agent's ends of its input and outputs.
pub struct Started {
    pub child: Child,
    pub exited: Receiver<i32>,
    pub input: Option<Box<dyn Write + Send>>,
    pub outputs: Vec<(Box<dyn Read + Send>, u8)>,
    /// The agent's side of the process's terminal, when it has one.
    pub terminal: Option<File>,
}

/// Starts the process `exec` describes: its arguments, exactly its environment, its folder, in a process group of its
/// own (a session of its own with a terminal) so that it can be ended with everything it starts.
pub fn spawn(exec: &Exec) -> io::Result<Started> {
    let Some((program, args)) = exec.argv.split_first() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no command"));
    };
    let mut command = Command::new(program);
    command.args(args).env_clear().current_dir(if exec.cwd.is_empty() { "/" } else { &exec.cwd });
    for pair in &exec.env {
        if let Some((name, value)) = pair.split_once('=') {
            command.env(name, value);
        }
    }
    let named = |e: io::Error| io::Error::new(e.kind(), format!("{program}: {e}"));
    if exec.tty {
        let (master, slave) = crate::pty::open()?;
        if let Some((rows, cols)) = exec.size {
            crate::pty::resize(&master, rows, cols);
        }
        command
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        unsafe { command.pre_exec(crate::pty::take_as_controlling) };
        let (child, exited) = reaper::spawn(&mut command).map_err(named)?;
        // The process's side of the terminal must close here, or reading the agent's side never ends.
        drop(command);
        let input: Option<Box<dyn Write + Send>> = if exec.stdin { Some(Box::new(master.try_clone()?)) } else { None };
        let outputs = vec![(Box::new(master.try_clone()?) as Box<dyn Read + Send>, frame::STDOUT)];
        return Ok(Started { child, exited, input, outputs, terminal: Some(master) });
    }
    command
        .process_group(0)
        .stdin(if exec.stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, exited) = reaper::spawn(&mut command).map_err(named)?;
    let input = child.stdin.take().map(|i| Box::new(i) as Box<dyn Write + Send>);
    let mut outputs = Vec::new();
    if let Some(out) = child.stdout.take() {
        outputs.push((Box::new(out) as Box<dyn Read + Send>, frame::STDOUT));
    }
    if let Some(err) = child.stderr.take() {
        outputs.push((Box::new(err) as Box<dyn Read + Send>, frame::STDERR));
    }
    Ok(Started { child, exited, input, outputs, terminal: None })
}

/// Passes the host's input and terminal sizes to the process until the connection closes, then calls `closed`.
pub fn feed(
    mut reader: File,
    mut input: Option<Box<dyn Write + Send>>,
    terminal: Option<File>,
    closed: impl FnOnce() + Send + 'static,
) {
    std::thread::spawn(move || {
        loop {
            match read_frame(&mut reader) {
                Ok(Some((frame::STDIN, payload))) => {
                    if input.as_mut().is_some_and(|i| i.write_all(&payload).is_err()) {
                        input = None;
                    }
                }
                Ok(Some((frame::STDIN_END, _))) => input = None,
                Ok(Some((frame::RESIZE, size))) if size.len() == 4 => {
                    if let (Some(terminal), &[r0, r1, c0, c1]) = (&terminal, size.as_slice()) {
                        let rows = u16::from_be_bytes([r0, r1]);
                        let cols = u16::from_be_bytes([c0, c1]);
                        crate::pty::resize(terminal, rows, cols);
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return closed(),
            }
        }
    });
}

/// Sends the process's outputs to the host as frames. When the host has gone away the outputs are still read, so that
/// a process that outlives the connection does not block on a full pipe. Gives what reports each output's end.
pub fn pump(outputs: Vec<(Box<dyn Read + Send>, u8)>, writer: &Writer) -> (Receiver<()>, usize) {
    let (drained_tx, drained) = channel::<()>();
    let count = outputs.len();
    for (mut output, kind) in outputs {
        let writer = writer.clone();
        let drained_tx = drained_tx.clone();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            let mut heard = true;
            // A terminal's side reads EIO once the process and everything it started have closed theirs.
            while let Ok(n) = output.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let Some(data) = buf.get(..n) else { break };
                if heard {
                    heard =
                        write_frame(&mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner), kind, data)
                            .is_ok();
                }
            }
            let _ = drained_tx.send(());
        });
    }
    (drained, count)
}

/// Waits for the outputs to end, at most `DRAIN`.
pub fn drain(drained: &Receiver<()>, count: usize) {
    let deadline = std::time::Instant::now() + DRAIN;
    for _ in 0..count {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if drained.recv_timeout(left).is_err() {
            break;
        }
    }
}

fn run(exec: Exec, reader: File, writer: Writer) -> io::Result<()> {
    let started = match spawn(&exec) {
        Ok(started) => started,
        Err(e) => {
            return write_frame(
                &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                frame::FAILED,
                e.to_string().as_bytes(),
            );
        }
    };
    let Started { child, exited, input, outputs, terminal } = started;

    // When the connection closes before the process has ended, nobody can see the process any more, so it is ended
    // with everything it started.
    let group = child.id() as i32;
    let ended = Arc::new(AtomicBool::new(false));
    let ended_seen = ended.clone();
    feed(reader, input, terminal, move || {
        // Once the process has ended its pid may belong to another process: kill only while it runs.
        if !ended_seen.load(Ordering::SeqCst) {
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
    });
    let (drained, count) = pump(outputs, &writer);
    let status = exited.recv().map_err(|_| io::Error::other("the process's exit was lost"))?;
    ended.store(true, Ordering::SeqCst);
    drain(&drained, count);
    let code = reaper::exit_code(status);
    write_frame(
        &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        frame::EXIT,
        &code.to_be_bytes(),
    )
}
