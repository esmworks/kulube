//! Giving the host back the memory a running machine's guest does not use. A virtual machine keeps every page its guest
//! has touched, page cache included, so a desktop that once opened a browser holds nearly all its memory until it
//! stops. Once a minute an idle guest drops its clean page cache (its disks are files the host caches already) and the
//! balloon takes its free pages but a margin, and keeps them: pages a balloon lets go of are soon touched again by the
//! guest, and the host holds them again. Every second the guest's spare memory (free pages and the page cache no process
//! maps) is read, and when it runs low the balloon gives pages back, before Linux has to evict pages in use. A guest that
//! needs memory faster than that takes the balloon's pages itself: the device lets it when it runs out.

use crate::guest::Guest;
use crate::vm::Machine;
use anyhow::Result;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ROUND_EVERY: Duration = Duration::from_secs(60);
const WATCH_EVERY: Duration = Duration::from_secs(1);
/// A guest whose one-minute load average reaches this is working: it needs its memory and its cache, and the balloon
/// takes no more until it is idle.
const BUSY: f64 = 1.0;
/// Free memory left to the guest beside the balloon, for its page cache and to grow into until the watch gives more.
const KEEP: u64 = 320 << 20;
/// Less free memory than this beyond `KEEP` is not worth a round.
const WORTH: u64 = 128 << 20;
/// Spare memory below which the balloon gives pages back to the guest: above the watermark where Linux starts evicting,
/// and far enough under `KEEP` that a browser's swings of a hundred or two megabytes do not undo each round.
const LOW: u64 = 64 << 20;
/// How much more than the shortfall it gives back at a time.
const STEP: u64 = 256 << 20;
/// How long the guest has to hand the pages over.
const HAND_OVER: Duration = Duration::from_secs(10);
const MIB: u64 = 1 << 20;

/// What the balloon holds of the guest's memory. Each background process runs one machine, so one count is enough.
static HELD: Mutex<u64> = Mutex::new(0);

/// What the balloon holds of the guest's memory now: pages the guest counts as used that no process of it uses.
pub fn held() -> u64 {
    *HELD.lock().unwrap_or_else(|p| p.into_inner())
}

pub fn spawn(machine: Arc<Machine>) {
    std::thread::spawn(move || {
        let mut last_round = Instant::now();
        let mut failing = false;
        loop {
            std::thread::sleep(WATCH_EVERY);
            if !machine.running() {
                return;
            }
            match watch(&machine) {
                Ok(()) => failing = false,
                Err(e) if !failing => {
                    failing = true;
                    eprintln!("kulube: the balloon could not give memory back to the guest: {e:#}");
                }
                Err(_) => {}
            }
            if last_round.elapsed() >= ROUND_EVERY {
                last_round = Instant::now();
                match round(&machine) {
                    Ok(Some(given)) => eprintln!("kulube: gave {} MB back to the host", given >> 20),
                    Ok(None) => {}
                    Err(e) => eprintln!("kulube: memory was not given back: {e:#}"),
                }
            }
        }
    });
}

/// Gives the guest pages back from the balloon when its spare memory runs low.
fn watch(machine: &Machine) -> Result<()> {
    let mut held = HELD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if *held == 0 {
        return Ok(());
    }
    let spare = Guest::wait(machine, Duration::from_secs(5))?.memory(false)?.spare;
    if spare >= LOW {
        return Ok(());
    }
    let give = (*held).min((STEP + LOW - spare) & !(MIB - 1));
    machine.set_balloon_target(machine.memory_bytes() - (*held - give))?;
    *held -= give;
    eprintln!("kulube: gave the guest {} MB back, {} MB spare", give >> 20, spare >> 20);
    Ok(())
}

/// One round: the balloon takes the guest's free memory but `KEEP`; the bytes the guest handed over, if any. A guest that
/// hands its freed pages to the host by itself only drops its page cache, and the round gives the bytes that freed.
pub fn round(machine: &Machine) -> Result<Option<u64>> {
    let guest = Guest::wait(machine, Duration::from_secs(5))?;
    if machine.reports_free_pages() {
        let before = guest.memory(false)?;
        if before.load >= BUSY {
            return Ok(None);
        }
        let freed = guest.memory(true)?.free.saturating_sub(before.free);
        return Ok((freed >= WORTH).then_some(freed));
    }
    let (before, take) = {
        let mut held = HELD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guest.memory(false)?.load >= BUSY {
            return Ok(None);
        }
        let before = guest.memory(true)?;
        if before.free < KEEP + WORTH {
            return Ok(None);
        }
        let take = (before.free - KEEP) & !(MIB - 1);
        // Memory already held back plus this take may pass what the machine has when the guest reports more free memory
        // than is left to it; then there is nothing more to take.
        let Some(target) = machine.memory_bytes().checked_sub(*held + take) else {
            return Ok(None);
        };
        machine.set_balloon_target(target)?;
        *held += take;
        (before, take)
    };
    let began = Instant::now();
    let mut taken = 0;
    while began.elapsed() < HAND_OVER {
        std::thread::sleep(Duration::from_millis(200));
        taken = before.free.saturating_sub(guest.memory(false)?.free);
        if taken >= take - take / 10 {
            break;
        }
    }
    Ok(Some(taken))
}
