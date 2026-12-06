//! The guest's memory, for the host that gives what the guest does not use back to the Mac.

use std::io;

/// `/proc/meminfo`, after dropping the clean page cache when `drop_caches` is set, and a `Load1:` line with the
/// one-minute load average, which tells a busy guest from an idle one.
pub fn report(drop_caches: bool) -> io::Result<Vec<u8>> {
    if drop_caches {
        unsafe { libc::sync() };
        std::fs::write("/proc/sys/vm/drop_caches", "1")?;
    }
    let mut text = std::fs::read("/proc/meminfo")?;
    let load = std::fs::read_to_string("/proc/loadavg")?;
    text.extend_from_slice(format!("Load1: {}\n", load.split_whitespace().next().unwrap_or("0")).as_bytes());
    Ok(text)
}
