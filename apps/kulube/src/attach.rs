//! Joining a process from the command line: the caller's input, terminal and size go to it, its outputs come back, and
//! its exit becomes the command's. `exec`, `attach`, a `run` without `-d` and `start -a` go through here, and `logs` and
//! `wait` read what the machine process kept.

use crate::args::Args;
use crate::engine;
use crate::local::UnixStream;
use crate::machines::{self, Control};
use crate::output;
use crate::terminal;
use anyhow::{Result, anyhow};
use kulube_protocol::{frame, read_frame, write_frame};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How a joined process ended, as far as the caller saw.
pub enum End {
    Exit(i32),
    /// The process could not be started; the agent's words.
    Failed(String),
    /// The connection closed without an exit: the machine stopped.
    Closed,
}

/// Runs the caller's side of a joined process until it ends.
pub fn session(stream: UnixStream, stdin: bool, tty: bool) -> Result<End> {
    let raw = (tty && stdin && terminal::input_is_terminal()).then(terminal::Raw::enter).flatten();
    let writer = Arc::new(Mutex::new(stream.try_clone()?));
    let over = Arc::new(AtomicBool::new(false));
    if stdin {
        let writer = writer.clone();
        std::thread::spawn(move || {
            let mut input = std::io::stdin().lock();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match input.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = write_frame(
                            &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                            frame::STDIN_END,
                            &[],
                        );
                        return;
                    }
                    Ok(n) => {
                        let Some(data) = buf.get(..n) else { return };
                        if write_frame(
                            &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                            frame::STDIN,
                            data,
                        )
                        .is_err()
                        {
                            return;
                        }
                    }
                }
            }
        });
    }
    if tty {
        let writer = writer.clone();
        let over = over.clone();
        std::thread::spawn(move || {
            let mut last = None;
            while !over.load(Ordering::SeqCst) {
                let now = terminal::size();
                if let Some((rows, cols)) = now.filter(|_| now != last) {
                    let mut size = rows.to_be_bytes().to_vec();
                    size.extend_from_slice(&cols.to_be_bytes());
                    if write_frame(
                        &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                        frame::RESIZE,
                        &size,
                    )
                    .is_err()
                    {
                        return;
                    }
                    last = now;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
    }
    let mut from = stream;
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let end = loop {
        match read_frame(&mut from) {
            Ok(Some((frame::STDOUT, bytes))) => {
                stdout.write_all(&bytes)?;
                stdout.flush()?;
            }
            Ok(Some((frame::STDERR, bytes))) => {
                stderr.write_all(&bytes)?;
            }
            Ok(Some((frame::EXIT, code))) => {
                break End::Exit(i32::from_be_bytes(code.try_into().map_err(|_| anyhow!("a broken exit frame"))?));
            }
            Ok(Some((frame::FAILED, why))) => break End::Failed(String::from_utf8_lossy(&why).into_owned()),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break End::Closed,
        }
    };
    over.store(true, Ordering::SeqCst);
    drop(raw);
    Ok(end)
}

/// Joins the machine's own process and gives its exit code, as a `run` without `-d` and `attach` end with it. With
/// `from`, what the process said from that offset of its log on comes first.
pub fn join_main(config: &machines::Config, from: Option<u64>) -> Result<i32> {
    let mut stream = engine::connect(config)?;
    machines::send(&mut stream, &Control::Attach { stdin: config.stdin, from })?;
    match session(stream, config.stdin, config.tty)? {
        End::Exit(code) => Ok(code),
        End::Failed(why) => Err(anyhow!(why)),
        End::Closed => Ok(output::state(&config.name).exit_code.unwrap_or(137)),
    }
}

pub fn attach(args: &[String]) -> Result<i32> {
    let args = Args::parse(args, &["--detach-keys"])?;
    let name = args.rest.first().ok_or_else(|| anyhow!("attach needs a container"))?;
    join_main(&engine::find(name)?, None)
}

/// `wait`: blocks until each container has stopped and prints its exit code.
pub fn wait(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    for name in &args.rest {
        let config = engine::find(name)?;
        while engine::up(&config) {
            std::thread::sleep(Duration::from_millis(200));
        }
        println!("{}", output::state(&config.name).exit_code.unwrap_or(0));
    }
    Ok(())
}

/// `logs`: what the container's process said, with `--follow` until it stops, `--tail N` from the last N lines and
/// `--timestamps` before each line.
pub fn logs(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--tail", "-n", "--since", "--until"])?;
    if args.one(&["--since", "--until"]).is_some() {
        return Err(crate::refusal::Refusal::Unsupported("logs --since and --until".into()).into());
    }
    let name = args.rest.first().ok_or_else(|| anyhow!("logs needs a container"))?;
    let config = engine::find(name)?;
    let follow = args.has(&["-f", "--follow"]);
    let stamps = args.has(&["-t", "--timestamps"]);
    let tail = match args.one(&["--tail", "-n"]).as_deref() {
        None | Some("all") => None,
        Some(n) => Some(n.parse::<usize>().map_err(|_| anyhow!("--tail {n} is not a number"))?),
    };
    let (records, mut offset) = output::read_from(&config.name, 0)?;
    print_records(&lines(records, tail), stamps)?;
    if !follow {
        return Ok(());
    }
    loop {
        let running = engine::up(&config);
        let (records, next) = output::read_from(&config.name, offset)?;
        offset = next;
        print_records(&records, stamps)?;
        if !running {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The records of the last `tail` lines, each record split at its line ends, as docker counts the tail in lines.
pub fn lines(records: Vec<output::Record>, tail: Option<usize>) -> Vec<output::Record> {
    let Some(tail) = tail else { return records };
    let mut split = Vec::new();
    for record in records {
        for line in record.bytes.split_inclusive(|b| *b == b'\n') {
            split.push(output::Record { kind: record.kind, time_ns: record.time_ns, bytes: line.to_vec() });
        }
    }
    let skip = split.len().saturating_sub(tail);
    split.into_iter().skip(skip).collect()
}

fn print_records(records: &[output::Record], stamps: bool) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr().lock();
    for record in records {
        let out: &mut dyn Write = if record.kind == frame::STDERR { &mut stderr } else { &mut stdout };
        if stamps {
            for line in record.bytes.split_inclusive(|b| *b == b'\n') {
                write!(out, "{} ", crate::times::rfc3339_nanos(record.time_ns))?;
                out.write_all(line)?;
            }
        } else {
            out.write_all(&record.bytes)?;
        }
    }
    stdout.flush()?;
    Ok(())
}
