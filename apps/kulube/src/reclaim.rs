//! Giving the Mac back the memory a running machine's guest does not use. A virtual machine keeps every page its guest
//! has touched, page cache included, so a desktop that once opened a browser holds nearly all its memory until it
//! stops. Once a minute the guest drops its clean page cache (its disks are files the Mac caches already) and the
//! balloon takes its free pages, which go back to the Mac, and then lets them go again. The guest keeps its whole
//! memory to grow into; only pages it does not use leave it, and the balloon takes no page the guest needs. A busy guest
//! is left alone.

use crate::guest::Guest;
use crate::vm::Machine;
use anyhow::Result;
use std::sync::Arc;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);
/// A guest whose one-minute load average reaches this is working: it needs its memory and its cache, and the round
/// waits until it is idle.
const BUSY: f64 = 1.0;
/// Less free memory than this is not worth a round.
const WORTH: u64 = 256 << 20;
/// Free memory left to the guest while the balloon is out.
const KEEP: u64 = 64 << 20;
/// How long the guest has to hand the pages over, and to take them back.
const HAND_OVER: Duration = Duration::from_secs(10);

pub fn spawn(machine: Arc<Machine>) {
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(EVERY);
            if !machine.running() {
                return;
            }
            match round(&machine) {
                Ok(Some(given)) => eprintln!("kulube: gave {} MB back to the Mac", given >> 20),
                Ok(None) => {}
                Err(e) => eprintln!("kulube: memory was not given back: {e:#}"),
            }
        }
    });
}

/// One round; the bytes given back, if any.
pub fn round(machine: &Machine) -> Result<Option<u64>> {
    let guest = Guest::wait(machine, Duration::from_secs(5))?;
    if guest.memory(false)?.load >= BUSY {
        return Ok(None);
    }
    let before = guest.memory(true)?;
    if before.free < WORTH {
        return Ok(None);
    }
    let take = (before.free - KEEP) & !((1 << 20) - 1);
    let full = machine.memory_bytes();
    machine.set_balloon_target(full.saturating_sub(take))?;
    let began = Instant::now();
    let mut taken = 0;
    while began.elapsed() < HAND_OVER {
        std::thread::sleep(Duration::from_millis(200));
        taken = before.free.saturating_sub(guest.memory(false)?.free);
        if taken >= take - take / 10 {
            break;
        }
    }
    machine.set_balloon_target(full)?;
    let held = before.free - taken;
    let began = Instant::now();
    while began.elapsed() < HAND_OVER {
        std::thread::sleep(Duration::from_millis(200));
        if guest.memory(false)?.free >= held + taken - taken / 10 {
            break;
        }
    }
    Ok(Some(taken))
}
