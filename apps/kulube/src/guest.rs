//! Talking to the agent inside a running machine: running a process there with its input and outputs, and shutting
//! the machine down cleanly.

use crate::vm::Machine;
use anyhow::{Context, Result, anyhow, bail};
use kulube_protocol::{Exec, PORT, Request, frame, read_frame, write_frame, write_request};
use std::fs::File;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

/// Where a process's output goes: the kind of the frame (`frame::STDOUT` or `frame::STDERR`) and its bytes.
pub type Output<'a> = &'a mut dyn FnMut(u8, &[u8]);

pub struct Guest<'a> {
    machine: &'a Machine,
}

impl<'a> Guest<'a> {
    /// Waits until the agent answers, which is when the machine has booted.
    pub fn wait(machine: &'a Machine, timeout: Duration) -> Result<Guest<'a>> {
        let began = Instant::now();
        loop {
            match machine.connect(PORT) {
                Ok(_) => return Ok(Guest { machine }),
                Err(_) if began.elapsed() < timeout => std::thread::sleep(Duration::from_millis(25)),
                Err(e) => return Err(e.context("the machine's agent never answered")),
            }
        }
    }

    pub fn open(&self, request: &Request) -> Result<File> {
        let mut stream = File::from(self.machine.connect(PORT)?);
        write_request(&mut stream, request)?;
        Ok(stream)
    }

    /// Runs a process and gives its exit code; `input`, when given, is sent as its input and then closed.
    pub fn exec(&self, exec: Exec, input: Option<Box<dyn Read + Send>>, output: Output) -> Result<i32> {
        let program = exec.argv.first().cloned().unwrap_or_default();
        let stream = self.open(&Request::Exec(Exec { stdin: input.is_some(), ..exec }))?;
        let sender = match input {
            Some(mut input) => {
                let mut to = stream.try_clone()?;
                Some(std::thread::spawn(move || -> std::io::Result<()> {
                    let mut buf = vec![0u8; 256 * 1024];
                    loop {
                        let n = input.read(&mut buf)?;
                        if n == 0 {
                            return write_frame(&mut to, frame::STDIN_END, &[]);
                        }
                        write_frame(&mut to, frame::STDIN, &buf[..n])?;
                    }
                }))
            }
            None => None,
        };
        let mut from = stream;
        let code = loop {
            let Some((kind, payload)) = read_frame(&mut from)? else {
                bail!("the agent closed the connection while {program} ran");
            };
            match kind {
                frame::STDOUT | frame::STDERR => output(kind, &payload),
                frame::EXIT => {
                    break i32::from_be_bytes(payload.try_into().map_err(|_| anyhow!("a broken exit frame"))?);
                }
                frame::FAILED => bail!("{}", String::from_utf8_lossy(&payload)),
                other => bail!("the agent sent a frame of kind {other}"),
            }
        };
        if let Some(sender) = sender {
            sender.join().map_err(|_| anyhow!("the input sender stopped"))?.context("the input could not be sent")?;
        }
        Ok(code)
    }

    /// Runs a process, its output going to this process's own, and fails unless it exits with 0.
    pub fn run(&self, exec: Exec, input: Option<Box<dyn Read + Send>>) -> Result<()> {
        let program = exec.argv.join(" ");
        let code = self.exec(exec, input, &mut print)?;
        if code != 0 {
            bail!("`{}` exited with {code}", shorten(&program));
        }
        Ok(())
    }

    /// Asks the agent to end every process and leave the disks clean, then stops the machine.
    pub fn shut_down(self) -> Result<()> {
        self.shut_down_within(0)
    }

    /// As `shut_down`, giving the processes `grace_secs` to end by themselves first.
    pub fn shut_down_within(self, grace_secs: u32) -> Result<()> {
        let mut stream = self.open(&Request::Shutdown { grace_secs })?;
        let answer = read_frame(&mut stream)?;
        let clean = match answer {
            Some((frame::EXIT, _)) => Ok(()),
            Some((frame::FAILED, why)) => {
                Err(anyhow!("the disk was not left clean: {}", String::from_utf8_lossy(&why)))
            }
            _ => Err(anyhow!("the agent did not confirm the shutdown")),
        };
        self.machine.stop()?;
        clean
    }
}

/// Writes a process's output to this process's own outputs.
pub fn print(kind: u8, bytes: &[u8]) {
    let _ = if kind == frame::STDERR { std::io::stderr().write_all(bytes) } else { std::io::stdout().write_all(bytes) };
}

fn shorten(text: &str) -> String {
    let line = text.lines().next().unwrap_or("");
    if line.chars().count() > 80 {
        format!("{}…", line.chars().take(80).collect::<String>())
    } else {
        line.to_string()
    }
}
