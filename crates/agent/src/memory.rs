//! The guest's memory, for the host that gives what the guest does not use back to the Mac.

use std::io;

/// `/proc/meminfo`, after dropping the clean page cache when `drop_caches` is set.
pub fn report(drop_caches: bool) -> io::Result<Vec<u8>> {
    if drop_caches {
        unsafe { libc::sync() };
        std::fs::write("/proc/sys/vm/drop_caches", "1")?;
    }
    std::fs::read("/proc/meminfo")
}
