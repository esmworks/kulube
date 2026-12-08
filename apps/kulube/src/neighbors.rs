//! Connections between containers that share a network. Machines cannot reach one another over their network cards,
//! so each running machine's process keeps its agent told which containers share its networks (their addresses and
//! names, for `/etc/hosts`), and when the guest begins a connection to one of those addresses it makes the other end
//! through that container's machine process. The guest only names an address; whether it belongs to a container on a
//! shared network is decided here, from the containers' own records.

use crate::local::UnixStream;
use crate::machines::{self, Config, Control};
use crate::{engine, paths, vm};
use anyhow::{Context, Result, bail};
use kulube_protocol::{Dial, HostEntry, PORT, Request, frame, read_frame, write_request};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown};
use std::sync::mpsc::{RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// How often the mark of a change is looked at, and how often the containers are looked at again without one.
const CHECK_EVERY: Duration = Duration::from_millis(200);
const LOOK_EVERY: Duration = Duration::from_secs(2);

fn mark() -> std::path::PathBuf {
    paths::home().join("networks.changed")
}

/// Marks that a container started, stopped or changed networks, so that the machines on networks look again now.
pub fn changed() {
    let _ = std::fs::write(mark(), crate::output::now_ns().to_string());
}

fn last_change() -> Option<std::time::SystemTime> {
    std::fs::metadata(mark()).and_then(|m| m.modified()).ok()
}

/// How long a container that has started counts as present before its machine answers.
const STARTING: Duration = Duration::from_secs(30);

/// Whether a container's process runs, by its state: a container that has just started is present before its machine
/// answers, so that it is announced to the others before `start` returns.
fn present(config: &Config) -> bool {
    let state = crate::output::state(&config.name);
    let running = state.started_ns != 0 && (state.finished_ns == 0 || state.finished_ns < state.started_ns);
    let fresh = crate::output::now_ns().saturating_sub(state.started_ns) < STARTING.as_nanos() as u64;
    running && (fresh || machines::running(config))
}

/// Asks to look at the networks again now, with a channel to answer on once the agent has been told.
static NUDGES: OnceLock<Sender<SyncSender<()>>> = OnceLock::new();

/// `Control::Refresh`: has this machine look again at once, and waits until it has.
pub fn refresh() {
    let Some(nudges) = NUDGES.get() else { return };
    let (done, wait) = sync_channel(1);
    if nudges.send(done).is_ok() {
        let _ = wait.recv_timeout(Duration::from_secs(2));
    }
}

/// Tells the running machines that share a network with this one, which has just started, to look again, and waits
/// for each, so that they know its name before `start` returns.
pub fn announce(me: &Config) {
    changed();
    let mine = named_networks(me);
    if mine.is_empty() {
        return;
    }
    for peer in engine::list().unwrap_or_default() {
        if peer.id == me.id || named_networks(&peer).is_disjoint(&mine) {
            continue;
        }
        let Some(mut stream) = machines::connect(&peer) else { continue };
        if machines::send(&mut stream, &Control::Refresh).is_ok() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let _ = stream.read(&mut [0u8; 1]);
        }
    }
}

/// The networks that give a container names the others can reach it by. As with docker, the default bridge does not.
fn named_networks(config: &Config) -> BTreeSet<&str> {
    config.networks.keys().map(String::as_str).filter(|n| !matches!(*n, "bridge" | "host" | "none")).collect()
}

/// The container's address, given once from the free ones of 10.89.0.0/16 and kept in its record.
pub fn address(config: &Config) -> Result<String> {
    if let Some(address) = &config.address {
        return Ok(address.clone());
    }
    let _lock = paths::lock()?;
    let mut fresh = machines::load(&config.name)?.context("the container is gone")?;
    if let Some(address) = &fresh.address {
        return Ok(address.clone());
    }
    let taken: BTreeSet<String> = engine::list()?.into_iter().filter_map(|c| c.address).collect();
    let free = (0u8..=255)
        .flat_map(|third| (1u8..255).map(move |fourth| Ipv4Addr::new(10, 89, third, fourth)))
        .filter(|a| *a != Ipv4Addr::new(10, 89, 0, 1) && *a != Ipv4Addr::new(10, 89, 255, 254))
        .map(|a| a.to_string())
        .find(|a| !taken.contains(a))
        .context("every address of the containers' network is taken")?;
    fresh.address = Some(free.clone());
    machines::save(&fresh)?;
    Ok(free)
}

/// Who is on the machine's networks now: the lines for `/etc/hosts`, and the containers by address.
fn look(me: &Config, my_address: &str) -> (Vec<HostEntry>, BTreeMap<String, Config>) {
    let mine = named_networks(me);
    let mut my_names: Vec<String> = Vec::new();
    for network in &mine {
        my_names.extend(me.networks.get(*network).into_iter().flatten().cloned());
    }
    let mut hosts = Vec::new();
    let mut peers = BTreeMap::new();
    for peer in engine::list().unwrap_or_default() {
        if peer.id == me.id {
            continue;
        }
        let Some(address) = peer.address.clone() else { continue };
        let shared: Vec<&str> = named_networks(&peer).intersection(&mine).copied().collect();
        if shared.is_empty() || !present(&peer) {
            continue;
        }
        let mut names: Vec<String> = Vec::new();
        for network in shared {
            names.extend(peer.networks.get(network).into_iter().flatten().cloned());
        }
        names.push(peer.name.clone());
        names.push(peer.id[..12].to_string());
        dedupe(&mut names);
        hosts.push(HostEntry { address: address.clone(), names });
        peers.insert(address, peer);
    }
    my_names.push(me.name.clone());
    dedupe(&mut my_names);
    hosts.insert(0, HostEntry { address: my_address.to_string(), names: my_names });
    (hosts, peers)
}

fn dedupe(names: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    names.retain(|n| !n.is_empty() && seen.insert(n.clone()));
}

/// Puts a booted machine on its networks, before its process starts so that its first connections find their peers.
/// A container on no named network is left alone.
pub fn join(config: &Config, machine: Arc<vm::Machine>) -> Result<()> {
    if named_networks(config).is_empty() {
        return Ok(());
    }
    let my_address = address(config)?;
    let (hosts, peers) = look(config, &my_address);
    let mut stream = machine.connect(PORT)?;
    write_request(&mut stream, &Request::Network { address: my_address.clone(), hosts: hosts.clone() })?;
    match read_frame(&mut stream)? {
        Some((frame::STARTED, _)) => {}
        Some((frame::FAILED, why)) => bail!("{}", String::from_utf8_lossy(&why)),
        _ => bail!("the agent did not answer"),
    }
    let peers = Arc::new(Mutex::new(peers));
    {
        let mut to_agent = stream.try_clone()?;
        let peers = peers.clone();
        let me = config.clone();
        let my_address = my_address.clone();
        let (nudge, nudges) = channel::<SyncSender<()>>();
        let _ = NUDGES.set(nudge);
        std::thread::spawn(move || {
            let mut sent = hosts;
            let mut seen_change = last_change();
            let mut looked = std::time::Instant::now();
            loop {
                let asked = match nudges.recv_timeout(CHECK_EVERY) {
                    Ok(done) => Some(done),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                let change = last_change();
                if asked.is_none() && change == seen_change && looked.elapsed() < LOOK_EVERY {
                    continue;
                }
                seen_change = change;
                looked = std::time::Instant::now();
                let (hosts, now) = look(&me, &my_address);
                *peers.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = now;
                if hosts != sent {
                    let update = Request::Network { address: my_address.clone(), hosts: hosts.clone() };
                    if write_request(&mut to_agent, &update).is_err() {
                        return;
                    }
                    sent = hosts;
                }
                if let Some(done) = asked {
                    let _ = done.send(());
                }
            }
        });
    }
    std::thread::spawn(move || {
        while let Ok(Some((kind, payload))) = read_frame(&mut stream) {
            if kind != frame::STDOUT {
                continue;
            }
            let Ok(dial) = serde_json::from_slice::<Dial>(&payload) else { continue };
            let peer = peers.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&dial.address).cloned();
            let machine = machine.clone();
            let from = my_address.clone();
            std::thread::spawn(move || {
                if let Err(e) = connect(&machine, dial, peer, &from) {
                    eprintln!("kulube: a connection to another container: {e:#}");
                }
            });
        }
    });
    Ok(())
}

/// Makes the far end of a connection the guest began, through the peer's machine process, then joins the two; or
/// refuses it when the address is no peer's or nothing listens there.
fn connect(machine: &vm::Machine, dial: Dial, peer: Option<Config>, from: &str) -> Result<()> {
    let far = peer.and_then(|peer| {
        let mut far = machines::connect(&peer)?;
        machines::send(&mut far, &Control::Inbound { from: from.to_string(), port: dial.port }).ok()?;
        match read_frame(&mut far) {
            Ok(Some((frame::STARTED, _))) => Some(far),
            _ => None,
        }
    });
    let mut near = machine.connect(PORT)?;
    write_request(&mut near, &Request::Answer { id: dial.id, accept: far.is_some() })?;
    let Some(far) = far else { return Ok(()) };
    match read_frame(&mut near)? {
        Some((frame::STARTED, _)) => {}
        _ => return Ok(()),
    }
    join_streams(near, far)
}

/// Carries bytes both ways until both ends are done, passing on each end's close of its sending side.
fn join_streams(near: vm::Stream, far: UnixStream) -> Result<()> {
    let mut near_in = near.try_clone().context("a connection cannot be shared")?;
    let mut far_out = far.try_clone()?;
    let upward = std::thread::spawn(move || {
        copy(&mut near_in, &mut far_out);
        let _ = far_out.shutdown(Shutdown::Write);
    });
    let mut far_in = far;
    let mut near_out = near;
    copy(&mut far_in, &mut near_out);
    vm::close_write(&near_out);
    let _ = upward.join();
    Ok(())
}

fn copy(from: &mut impl Read, to: &mut impl Write) {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let Some(data) = buf.get(..n) else { return };
        if to.write_all(data).is_err() {
            return;
        }
    }
}
