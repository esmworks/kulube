//! The guest's memory, for the host that gives what the guest does not use back to the Mac.

use std::io;

/// `/proc/meminfo`, after dropping the clean page cache when `drop_caches` is set, a `Load1:` line with the
/// one-minute load average, which tells a busy guest from an idle one, and a `CpuTicks:` line with the clock ticks the
/// guest's CPUs spent working and in all, and how many CPUs it has, which the host's stats count from.
pub fn report(drop_caches: bool) -> io::Result<Vec<u8>> {
    if drop_caches {
        unsafe { libc::sync() };
        std::fs::write("/proc/sys/vm/drop_caches", "1")?;
    }
    let mut text = std::fs::read("/proc/meminfo")?;
    let load = std::fs::read_to_string("/proc/loadavg")?;
    text.extend_from_slice(format!("Load1: {}\n", load.split_whitespace().next().unwrap_or("0")).as_bytes());
    if let Ok(stat) = std::fs::read_to_string("/proc/stat") {
        text.extend_from_slice(cpu_ticks(&stat).as_bytes());
    }
    Ok(text)
}

/// `CpuTicks: BUSY TOTAL CPUS` from `/proc/stat`: every tick of the summed `cpu` line, and those not idle or waiting.
fn cpu_ticks(stat: &str) -> String {
    let ticks: Vec<u64> = stat
        .lines()
        .find(|line| line.starts_with("cpu "))
        .map(|line| line.split_whitespace().skip(1).take(8).filter_map(|v| v.parse().ok()).collect())
        .unwrap_or_default();
    let total: u64 = ticks.iter().sum();
    let idle = ticks.get(3).copied().unwrap_or(0) + ticks.get(4).copied().unwrap_or(0);
    let cpus = stat.lines().filter(|line| line.starts_with("cpu") && !line.starts_with("cpu ")).count();
    format!("CpuTicks: {} {total} {cpus}\n", total.saturating_sub(idle))
}

#[cfg(test)]
mod tests {
    #[test]
    fn working_ticks_leave_out_idle_and_waiting() {
        let stat =
            "cpu  100 5 50 800 20 3 2 0 0 0\ncpu0 50 2 25 400 10 1 1 0 0 0\ncpu1 50 3 25 400 10 2 1 0 0 0\nintr 1\n";
        assert_eq!(super::cpu_ticks(stat), "CpuTicks: 160 980 2\n");
    }
}
