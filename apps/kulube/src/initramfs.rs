//! The initial ramdisk the kernel unpacks before it starts the agent: a cpio archive in the "newc" format. It is
//! written here rather than with the system's `cpio` so that it can hold `/dev/console` and files owned by root, which
//! only root could make on the host; without the console the kernel gives PID 1 no output.

use std::io::{self, Write};

/// The file type bits of a mode.
pub mod kind {
    pub const DIR: u32 = 0o040_000;
    pub const FILE: u32 = 0o100_000;
    pub const SYMLINK: u32 = 0o120_000;
    pub const CHAR_DEVICE: u32 = 0o020_000;
    pub const BLOCK_DEVICE: u32 = 0o060_000;
    pub const FIFO: u32 = 0o010_000;
}

/// One entry's header fields. `mode` holds the type bits and the permission bits.
#[derive(Clone, Copy)]
pub struct Meta {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: u32,
    pub nlink: u32,
    pub rdev: (u32, u32),
    /// A shared inode for hard links; a fresh one when `None`.
    pub inode: Option<u32>,
}

impl Default for Meta {
    fn default() -> Self {
        Meta { mode: 0, uid: 0, gid: 0, mtime: 0, nlink: 1, rdev: (0, 0), inode: None }
    }
}

pub struct Archive {
    bytes: Vec<u8>,
    next_inode: u32,
}

impl Archive {
    pub fn new() -> Self {
        Archive { bytes: Vec::new(), next_inode: 1 }
    }

    pub fn dir(&mut self, path: &str) {
        self.push(path, Meta { mode: kind::DIR | 0o755, nlink: 2, ..Meta::default() }, &[]);
    }

    pub fn file(&mut self, path: &str, mode: u32, data: &[u8]) {
        self.push(path, Meta { mode: kind::FILE | mode, ..Meta::default() }, data);
    }

    pub fn char_device(&mut self, path: &str, mode: u32, major: u32, minor: u32) {
        self.push(path, Meta { mode: kind::CHAR_DEVICE | mode, rdev: (major, minor), ..Meta::default() }, &[]);
    }

    /// An inode number no other entry gets, for a group of hard links.
    pub fn reserve_inode(&mut self) -> u32 {
        self.next_inode += 1;
        self.next_inode - 1
    }

    /// The archive with its closing record.
    pub fn finish(mut self) -> Vec<u8> {
        self.push("TRAILER!!!", Meta { inode: Some(0), ..Meta::default() }, &[]);
        self.bytes
    }

    pub fn push(&mut self, path: &str, meta: Meta, data: &[u8]) {
        let inode = match meta.inode {
            Some(inode) => inode,
            None => self.reserve_inode(),
        };
        let fields = [
            inode,
            meta.mode,
            meta.uid,
            meta.gid,
            meta.nlink,
            meta.mtime,
            data.len() as u32,
            0,
            0,
            meta.rdev.0,
            meta.rdev.1,
            path.len() as u32 + 1,
            0,
        ];
        self.bytes.extend_from_slice(b"070701");
        for field in fields {
            write!(self.bytes, "{field:08x}").expect("writing to a vector cannot fail");
        }
        self.bytes.extend_from_slice(path.as_bytes());
        self.bytes.push(0);
        self.pad();
        self.bytes.extend_from_slice(data);
        self.pad();
    }

    fn pad(&mut self) {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
    }
}

/// The directories and the console every ramdisk of ours has, and the agent as `/init`.
pub fn start_with_agent(agent: &[u8]) -> Archive {
    let mut archive = Archive::new();
    for dir in ["dev", "proc", "sys", "tmp", "run", "mnt"] {
        archive.dir(dir);
    }
    archive.char_device("dev/console", 0o600, 5, 1);
    archive.file("init", 0o755, agent);
    archive
}

/// A ramdisk whose `/init` is the agent and that holds nothing else.
pub fn with_agent(agent: &[u8]) -> Vec<u8> {
    start_with_agent(agent).finish()
}

pub fn write_with_agent(agent: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
    std::fs::write(to, with_agent(&std::fs::read(agent)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_aligned_and_the_archive_ends_with_the_trailer() {
        let bytes = with_agent(b"abc");
        assert_eq!(bytes.len() % 4, 0);
        assert!(bytes.starts_with(b"070701"));
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("dev/console\0") && text.contains("init\0") && text.contains("TRAILER!!!\0"));
        let init = text.find("init\0").unwrap();
        let header = &text[init - 110 + 6..init];
        let mode = u32::from_str_radix(&header[8..16], 16).unwrap();
        let size = u32::from_str_radix(&header[48..56], 16).unwrap();
        assert_eq!((mode, size), (kind::FILE | 0o755, 3));
    }
}
