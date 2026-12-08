//! What a container's own process said and how it ended, kept beside the machine so that `logs`, `ps` and `inspect`
//! can tell after the machine has stopped. The log is a file of records: the stream's kind (`frame::STDOUT` or
//! `frame::STDERR`), the time it was heard in nanoseconds since 1970 and the bytes, each with a length, so that any
//! bytes keep their boundaries and the time without being taken apart into lines first.

use crate::machines;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn log_path(name: &str) -> PathBuf {
    machines::dir(name).join("output.log")
}

fn state_path(name: &str) -> PathBuf {
    machines::dir(name).join("state.json")
}

pub fn now_ns() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub kind: u8,
    pub time_ns: u64,
    pub bytes: Vec<u8>,
}

impl Record {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(13 + self.bytes.len());
        out.push(self.kind);
        out.extend_from_slice(&self.time_ns.to_be_bytes());
        out.extend_from_slice(&(self.bytes.len() as u32).to_be_bytes());
        out.extend_from_slice(&self.bytes);
        out
    }
}

/// Appends to a container's log.
pub struct Writer {
    file: std::fs::File,
}

impl Writer {
    pub fn open(name: &str) -> Result<Writer> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path(name))
            .context("the container's log cannot be opened")?;
        Ok(Writer { file })
    }

    pub fn append(&mut self, record: &Record) -> Result<()> {
        self.file.write_all(&record.encode())?;
        Ok(())
    }
}

/// The records from `offset` on, and the offset after the last whole one: a record still being written is left for
/// the next read.
pub fn read_from(name: &str, offset: u64) -> Result<(Vec<Record>, u64)> {
    read_records(&log_path(name), offset)
}

fn read_records(path: &std::path::Path, offset: u64) -> Result<(Vec<Record>, u64)> {
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), offset)),
        Err(e) => return Err(e.into()),
    };
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let mut records = Vec::new();
    let mut at = 0usize;
    while let Some((&[kind, t0, t1, t2, t3, t4, t5, t6, t7, l0, l1, l2, l3], body)) =
        bytes.get(at..).and_then(|rest| rest.split_first_chunk::<13>())
    {
        let time_ns = u64::from_be_bytes([t0, t1, t2, t3, t4, t5, t6, t7]);
        let len = u32::from_be_bytes([l0, l1, l2, l3]) as usize;
        let Some(payload) = body.get(..len) else { break };
        records.push(Record { kind, time_ns, bytes: payload.to_vec() });
        at += 13 + len;
    }
    Ok((records, offset + at as u64))
}

/// A container's last run: when it started and ended, and its process's exit code.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    pub started_ns: u64,
    pub finished_ns: u64,
    pub exit_code: Option<i32>,
    /// The ports it was published on while it ran, with the host's ports a published port of 0 was given.
    #[serde(default)]
    pub ports: Vec<machines::Port>,
}

pub fn state(name: &str) -> State {
    std::fs::read(state_path(name)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

pub fn save_state(name: &str, state: &State) -> Result<()> {
    let path = state_path(name);
    let partial = path.with_extension("partial");
    std::fs::write(&partial, serde_json::to_vec_pretty(state)?)?;
    std::fs::rename(partial, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_written_in_parts_is_read_once_whole() {
        let one = Record { kind: 1, time_ns: 5, bytes: b"hello\n".to_vec() };
        let two = Record { kind: 2, time_ns: 6, bytes: b"oops".to_vec() };
        let dir = std::env::temp_dir().join(format!("kulube-output-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("output.log");
        let mut wire = one.encode();
        wire.extend_from_slice(&two.encode()[..8]);
        std::fs::write(&path, &wire).unwrap();
        let (first, offset) = read_records(&path, 0).unwrap();
        assert_eq!((first, offset), (vec![one.clone()], one.encode().len() as u64));
        let mut whole = one.encode();
        whole.extend_from_slice(&two.encode());
        std::fs::write(&path, &whole).unwrap();
        let (rest, end) = read_records(&path, offset).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!((rest, end), (vec![two], whole.len() as u64));
    }
}
