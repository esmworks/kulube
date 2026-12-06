//! The initial ramdisk the kernel unpacks before it starts the agent: a cpio archive in the "newc" format. It is
//! written here rather than with the system's `cpio` so that it can hold `/dev/console`, a device node that only root
//! could make on the host; without it the kernel gives PID 1 no output.

use std::io::{self, Write};

const DIR: u32 = 0o040_000;
const FILE: u32 = 0o100_000;
const CHAR_DEVICE: u32 = 0o020_000;

pub struct Archive {
    bytes: Vec<u8>,
    next_inode: u32,
}

impl Archive {
    pub fn new() -> Self {
        Archive {
            bytes: Vec::new(),
            next_inode: 1,
        }
    }

    pub fn dir(&mut self, path: &str) {
        self.entry(path, DIR | 0o755, 2, (0, 0), &[]);
    }

    pub fn file(&mut self, path: &str, mode: u32, data: &[u8]) {
        self.entry(path, FILE | mode, 1, (0, 0), data);
    }

    pub fn char_device(&mut self, path: &str, mode: u32, major: u32, minor: u32) {
        self.entry(path, CHAR_DEVICE | mode, 1, (major, minor), &[]);
    }

    /// The archive with its closing record.
    pub fn finish(mut self) -> Vec<u8> {
        self.entry("TRAILER!!!", 0, 1, (0, 0), &[]);
        self.bytes
    }

    fn entry(
        &mut self,
        path: &str,
        mode: u32,
        links: u32,
        (rdev_major, rdev_minor): (u32, u32),
        data: &[u8],
    ) {
        let inode = if path == "TRAILER!!!" {
            0
        } else {
            self.next_inode
        };
        self.next_inode += 1;
        let name_size = path.len() + 1;
        let fields = [
            inode,
            mode,
            0,
            0,
            links,
            0,
            data.len() as u32,
            0,
            0,
            rdev_major,
            rdev_minor,
            name_size as u32,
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

/// A ramdisk whose `/init` is the agent.
pub fn with_agent(agent: &[u8]) -> Vec<u8> {
    let mut archive = Archive::new();
    for dir in ["dev", "proc", "sys", "tmp", "run"] {
        archive.dir(dir);
    }
    archive.char_device("dev/console", 0o600, 5, 1);
    archive.file("init", 0o755, agent);
    archive.finish()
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
        assert!(
            text.contains("dev/console\0")
                && text.contains("init\0")
                && text.contains("TRAILER!!!\0")
        );
        let init = text.find("init\0").unwrap();
        let header = &text[init - 110 + 6..init];
        let mode = u32::from_str_radix(&header[8..16], 16).unwrap();
        let size = u32::from_str_radix(&header[48..56], 16).unwrap();
        assert_eq!((mode, size), (FILE | 0o755, 3));
    }
}
