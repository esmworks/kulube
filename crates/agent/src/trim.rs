//! Handing the blocks of deleted files back to the Mac. A machine's disks are sparse files: a block the guest wrote
//! stays taken in the file after the guest deletes what was in it, until the file system tells the disk that the block
//! is free (a discard), which the Mac turns into a hole in the file.

use std::io;
use std::os::fd::AsRawFd;
use std::time::Duration;

const EVERY: Duration = Duration::from_secs(60 * 60);

/// `FITRIM` from `<linux/fs.h>`: `_IOWR('X', 121, struct fstrim_range)`.
const FITRIM: u32 = 0xC018_5879;

#[repr(C)]
struct Range {
    start: u64,
    len: u64,
    minlen: u64,
}

/// Trims the disks once an hour while the machine runs; a stop trims them too.
pub fn start() {
    std::thread::spawn(|| {
        loop {
            std::thread::sleep(EVERY);
            all();
        }
    });
}

/// Trims every file system that is on one of the machine's disks.
pub fn all() {
    for target in disk_mounts() {
        if let Err(e) = trim(&target) {
            eprintln!("kulube-agent: {target} was not trimmed: {e}");
        }
    }
}

fn disk_mounts() -> Vec<String> {
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (source, target, kind) = (fields.next()?, fields.next()?, fields.next()?);
            ((source.starts_with("/dev/vd") || source.starts_with("/dev/sd")) && kind == "ext4")
                .then(|| target.to_string())
        })
        .collect()
}

fn trim(target: &str) -> io::Result<()> {
    let folder = std::fs::File::open(target)?;
    let mut range = Range { start: 0, len: u64::MAX, minlen: 0 };
    if unsafe { libc::ioctl(folder.as_raw_fd(), FITRIM as _, &mut range) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
