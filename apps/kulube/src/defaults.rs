//! The size a new machine gets when whoever makes it names none. It is kept in kulube's data folder, so the desktop
//! app, docker's command line and kulube's own make machines of the same size.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// What a machine gets when nothing was ever set.
pub const MEMORY_MB: u64 = 2048;
pub const CPUS: usize = 2;

/// The least memory a machine boots its agent in, as the desktop's run dialog asks for.
pub const LEAST_MEMORY_MB: u64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub memory_mb: u64,
    pub cpus: usize,
}

impl Default for Size {
    fn default() -> Size {
        Size { memory_mb: MEMORY_MB, cpus: CPUS }
    }
}

fn path() -> PathBuf {
    crate::paths::home().join("defaults.json")
}

/// The size set for new machines; the built-in one when none was set or the file cannot be read, which the log says.
pub fn load() -> Size {
    match std::fs::read(path()) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            eprintln!("kulube: {} cannot be read, so new machines get the built-in size: {e}", path().display());
            Size::default()
        }),
        Err(_) => Size::default(),
    }
}

pub fn save(size: Size) -> Result<()> {
    check(size)?;
    let folder = crate::paths::home();
    std::fs::create_dir_all(&folder)?;
    let partial = folder.join(format!("defaults.json.partial-{}", crate::paths::writer_tag()));
    std::fs::write(&partial, serde_json::to_vec_pretty(&size)?)?;
    std::fs::rename(partial, path()).context("the defaults cannot be saved")
}

/// The CPUs this computer has, which no machine can have more of.
pub fn host_cpus() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// Refuses a size no machine on this computer can boot with.
pub fn check(size: Size) -> Result<()> {
    if size.memory_mb < LEAST_MEMORY_MB {
        bail!("{} MB is too little memory: a machine needs {LEAST_MEMORY_MB} MB or more", size.memory_mb);
    }
    let most = host_cpus();
    if size.cpus == 0 || size.cpus > most {
        bail!("{} CPUs cannot be given: this computer has {most}", size.cpus);
    }
    Ok(())
}

/// Docker's CPU count in billionths (`NanoCpus`) as the whole CPUs a machine gets, rounded up.
pub fn cpus_of_nanos(nanos: u64) -> usize {
    nanos.div_ceil(1_000_000_000) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_size_a_machine_cannot_boot_with_is_refused() {
        assert!(check(Size { memory_mb: 512, cpus: 1 }).is_ok());
        assert!(check(Size { memory_mb: 32, cpus: 1 }).is_err());
        assert!(check(Size { memory_mb: 512, cpus: 0 }).is_err());
        assert!(check(Size { memory_mb: 512, cpus: host_cpus() + 1 }).is_err());
        assert_eq!((cpus_of_nanos(1_500_000_000), cpus_of_nanos(2_000_000_000)), (2, 2));
    }
}
