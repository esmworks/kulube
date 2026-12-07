//! What the host and the agent say to each other over vsock. Each connection carries one request, written as a
//! length-prefixed JSON object, followed by frames in both directions: a kind byte, a big-endian `u32` length and the
//! payload. A frame format rather than raw streams lets one connection carry a process's input, both of its outputs
//! and its exit code.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// The vsock port the agent listens on. Ports below 1024 are privileged in the Linux vsock layer.
pub const PORT: u32 = 1024;

/// Requests and frames larger than this are refused, so a broken peer cannot make the other side allocate without end.
const LIMIT: u32 = 64 << 20;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Starts a process; frames follow until its exit.
    Exec(Exec),
    /// Starts the machine's own process, the image's command. Answered with a started frame, or a failure; then the
    /// connection carries the process's outputs and its exit, and takes its input and terminal size, as an exec's
    /// does. When it ends the machine shuts down and powers off, as a container stops with its process. The process
    /// does not depend on the connection: it keeps running when the host goes away.
    Start(Exec),
    /// Reports what is at a path, as a JSON `PathStat` in one output frame and an exit frame, or a failure when
    /// nothing is there.
    Stat { path: String },
    /// Sends what is at a path as a tar archive in output frames, then an exit frame: a file under its own name, or a
    /// folder with everything in it under the folder's name.
    Archive { path: String },
    /// Takes a tar archive in input frames, up to the end of the input, and unpacks it into the folder at `path`;
    /// answered with an exit frame or a failure.
    Extract { path: String },
    /// Connects to a TCP port of the guest's own loopback, where a container's published port is served. Answered with
    /// a started frame, after which the connection carries the TCP stream's bytes both ways as they are, or a failure.
    Connect { port: u16 },
    /// Puts the machine on its networks: it gets `address` on `tun0`, through which the other containers' addresses
    /// are reached, and `/etc/hosts` gets `hosts`. Answered with a started frame; the connection then stays open. The
    /// host sends a new `Network` on it whenever the hosts change, and the agent sends each connection the guest
    /// begins to another address as a `Dial` in an output frame, to which the host answers with `Answer`.
    Network { address: String, hosts: Vec<HostEntry> },
    /// The host's answer to a `Dial`: with `accept`, the connection is taken, answered with a started frame, and then
    /// carries its bytes both ways as they are; without it, the guest's connection is refused.
    Answer { id: u64, accept: bool },
    /// A connection another container began to this machine's port, made from that container's address `from` to
    /// this machine's own. Answered with a started frame once it is made, after which it carries the bytes both ways
    /// as they are, or with a failure when nothing listens there.
    Inbound { from: String, port: u16 },
    /// Asks every process to end, kills what is left after `grace_secs`, writes the disks out and leaves them
    /// consistent; the host may then cut the power.
    Shutdown {
        #[serde(default)]
        grace_secs: u32,
    },
    /// Reports the guest's memory as `/proc/meminfo` gives it, with a `Load1:` line holding the one-minute load
    /// average, in one output frame and an exit frame. With
    /// `drop_caches` the clean page cache is dropped first: the disks are files the host caches already, so a second
    /// copy in the guest only holds memory the host could use.
    Memory {
        #[serde(default)]
        drop_caches: bool,
    },
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Exec {
    pub argv: Vec<String>,
    /// `NAME=value`, the whole environment of the process.
    pub env: Vec<String>,
    pub cwd: String,
    /// Whether the host sends input; without it the process reads an empty input.
    pub stdin: bool,
    /// Whether the process gets a terminal: its input and outputs are then one pseudo-terminal, its output comes as
    /// standard output only, and the host may send its size.
    #[serde(default)]
    pub tty: bool,
    /// The terminal's rows and columns at the start.
    #[serde(default)]
    pub size: Option<(u16, u16)>,
}

/// A line of `/etc/hosts`: an address and the names it answers to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEntry {
    pub address: String,
    pub names: Vec<String>,
}

/// A connection the guest began to another container's address, which waits for the host's `Answer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dial {
    pub id: u64,
    pub address: String,
    pub port: u16,
}

/// What is at a path in the guest, as `Stat` reports it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PathStat {
    pub name: String,
    pub size: u64,
    /// The Unix mode: the kind of file and its permissions.
    pub mode: u32,
    /// Seconds since 1970.
    pub mtime: i64,
    /// Where a symbolic link points; empty for anything else.
    pub link_target: String,
}

/// Frame kinds.
pub mod frame {
    /// Host to agent: bytes for the process's input.
    pub const STDIN: u8 = 0;
    /// Host to agent: the input has ended.
    pub const STDIN_END: u8 = 5;
    /// Agent to host: bytes the process wrote to its output.
    pub const STDOUT: u8 = 1;
    /// Agent to host: bytes the process wrote to its error output.
    pub const STDERR: u8 = 2;
    /// Agent to host: the exit code (big-endian `i32`; 128 + the signal when a signal ended it). The last frame.
    pub const EXIT: u8 = 3;
    /// Agent to host: the process could not be started, or the request failed; the payload says why. The last frame.
    pub const FAILED: u8 = 4;
    /// Host to agent: the terminal's new size, rows and columns as big-endian `u16`s.
    pub const RESIZE: u8 = 6;
    /// Agent to host: the machine's process has started, or the connection to a port is made.
    pub const STARTED: u8 = 7;
}

pub fn write_request(w: &mut impl Write, request: &Request) -> io::Result<()> {
    let bytes = serde_json::to_vec(request).map_err(io::Error::other)?;
    w.write_all(&(bytes.len() as u32).to_be_bytes())?;
    w.write_all(&bytes)?;
    w.flush()
}

pub fn read_request(r: &mut impl Read) -> io::Result<Request> {
    let bytes = read_sized(r)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn write_frame(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    w.write_all(&head)?;
    w.write_all(payload)?;
    w.flush()
}

/// The next frame, or `None` when the peer closed the connection between frames.
pub fn read_frame(r: &mut impl Read) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut kind = [0u8; 1];
    if r.read(&mut kind)? == 0 {
        return Ok(None);
    }
    Ok(Some((kind[0], read_sized(r)?)))
}

fn read_sized(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    if len > LIMIT {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a message of {len} bytes is too large")));
    }
    let mut bytes = vec![0u8; len as usize];
    r.read_exact(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_and_frames_read_back_as_written() {
        let mut wire = Vec::new();
        let exec = Exec { argv: vec!["sh".into(), "-c".into(), "true".into()], cwd: "/".into(), ..Exec::default() };
        write_request(&mut wire, &Request::Exec(exec)).unwrap();
        write_frame(&mut wire, frame::STDOUT, b"hi").unwrap();
        write_frame(&mut wire, frame::EXIT, &7i32.to_be_bytes()).unwrap();
        let mut r = &wire[..];
        let Request::Exec(back) = read_request(&mut r).unwrap() else { panic!("not an exec") };
        assert_eq!(back.argv, ["sh", "-c", "true"]);
        assert_eq!(read_frame(&mut r).unwrap(), Some((frame::STDOUT, b"hi".to_vec())));
        assert_eq!(read_frame(&mut r).unwrap(), Some((frame::EXIT, 7i32.to_be_bytes().to_vec())));
        assert_eq!(read_frame(&mut r).unwrap(), None);
    }
}
