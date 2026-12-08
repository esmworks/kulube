//! Talking to the agent inside a running machine: running a process there with its input and outputs, and shutting
//! the machine down cleanly.

use crate::vm::{Machine, Stream};
use anyhow::{Context, Result, anyhow, bail};
use kulube_protocol::{Exec, PORT, Request, frame, read_frame, write_frame, write_request};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

/// Where a process's output goes: the kind of the frame (`frame::STDOUT` or `frame::STDERR`) and its bytes.
pub type Output<'a> = &'a mut dyn FnMut(u8, &[u8]);

pub struct Guest<'a> {
    machine: &'a Machine,
}

/// The guest's memory, in bytes, as its kernel counts it.
#[derive(Debug, Clone, Copy)]
pub struct Memory {
    /// Pages nothing uses, not even the page cache. The balloon's pages count as used: the guest may take them back
    /// when it runs short (the device offers that, and Linux accepts it), so they are not taken from its total.
    pub free: u64,
    /// Memory the guest can have without taking a page any process uses: the free pages and the page cache no process
    /// maps, which Linux drops before it evicts pages in use.
    pub spare: u64,
    /// The one-minute load average: about how many processes wanted a CPU.
    pub load: f64,
    /// All the guest's memory.
    pub total: u64,
    /// The clock ticks (hundredths of a second) its CPUs spent working and in all, and how many CPUs it has; `None`
    /// from an agent that does not count them.
    pub cpu: Option<(u64, u64, u32)>,
}

impl Memory {
    fn parse(text: &str) -> Result<Memory> {
        let field = |name: &str| -> Result<u64> {
            let line = text.lines().find(|l| l.starts_with(name)).with_context(|| format!("no {name} in meminfo"))?;
            let kb: u64 = line[name.len()..].trim().trim_end_matches("kB").trim().parse()?;
            Ok(kb * 1024)
        };
        let load =
            text.lines().find_map(|l| l.strip_prefix("Load1:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
        let free = field("MemFree:")?;
        let unmapped_cache =
            (field("Cached:")? + field("Buffers:")?).saturating_sub(field("Mapped:")? + field("Shmem:")?);
        let cpu = text.lines().find_map(|l| l.strip_prefix("CpuTicks:")).and_then(|v| {
            let mut fields = v.split_whitespace().map(str::parse::<u64>);
            Some((fields.next()?.ok()?, fields.next()?.ok()?, fields.next()?.ok()? as u32))
        });
        Ok(Memory { free, spare: free + unmapped_cache, load, total: field("MemTotal:")?, cpu })
    }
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

    pub fn open(&self, request: &Request) -> Result<Stream> {
        let mut stream = self.machine.connect(PORT)?;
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
                        let data =
                            buf.get(..n).ok_or_else(|| std::io::Error::other("the input read more than its buffer"))?;
                        write_frame(&mut to, frame::STDIN, data)?;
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

    /// The guest's memory, after dropping its clean page cache when `drop_caches` is set.
    pub fn memory(&self, drop_caches: bool) -> Result<Memory> {
        let mut stream = self.open(&Request::Memory { drop_caches })?;
        let mut text = Vec::new();
        loop {
            match read_frame(&mut stream)? {
                Some((frame::STDOUT, bytes)) => text.extend_from_slice(&bytes),
                Some((frame::EXIT, _)) => break,
                Some((frame::FAILED, why)) => {
                    bail!("the guest's memory was not read: {}", String::from_utf8_lossy(&why))
                }
                _ => bail!("the agent did not report the memory"),
            }
        }
        Memory::parse(&String::from_utf8_lossy(&text))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_memory_is_read_from_meminfo() {
        let text = "MemTotal:        2028544 kB\nMemFree:          786432 kB\nMemAvailable:    1140000 kB\n\
                    Buffers:           1024 kB\nCached:           409600 kB\nMapped:           204800 kB\n\
                    Shmem:             40960 kB\nLoad1: 2.50\n";
        let memory = Memory::parse(text).unwrap();
        assert_eq!((memory.free, memory.load), (786432 * 1024, 2.5));
        assert_eq!(memory.spare, (786432 + 1024 + 409600 - 204800 - 40960) * 1024);
        assert!(Memory::parse("MemTotal: 1 kB\n").is_err());
        assert_eq!((memory.total, memory.cpu), (2028544 * 1024, None));
        let counted = Memory::parse(&format!("{text}CpuTicks: 250 1000 2\n")).unwrap();
        assert_eq!(counted.cpu, Some((250, 1000, 2)));
    }
}
