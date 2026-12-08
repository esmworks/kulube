//! Keeping the machine's IP. The kernel takes an address by DHCP when it boots (`ip=dhcp`) and never renews it, while
//! the Mac's DHCP server leases it for an hour and may then give it to another machine. Halfway through each lease the
//! agent asks the server to renew it, as a DHCP client in its renewing state does: a request sent straight to the
//! server from the address the machine already has.

use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::time::Duration;

const FIRST: Duration = Duration::from_secs(60);
/// When the server names no lease time, or does not answer.
const RETRY: Duration = Duration::from_secs(5 * 60);

const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

/// Renews the lease for as long as the machine runs, when the kernel took its address by DHCP.
pub fn start() {
    let Some(server) = server() else { return };
    std::thread::spawn(move || {
        let mut wait = FIRST;
        let mut told = false;
        loop {
            std::thread::sleep(wait);
            wait = match renew(server) {
                Ok((ip, lease)) => {
                    if !told {
                        println!("kulube-agent: {ip} is leased for {lease} s and renewed halfway through");
                        told = true;
                    }
                    Duration::from_secs(u64::from(lease / 2).max(60))
                }
                Err(e) => {
                    eprintln!("kulube-agent: the address was not renewed: {e}");
                    RETRY
                }
            };
        }
    });
}

/// The DHCP server the kernel took its address from.
fn server() -> Option<Ipv4Addr> {
    let pnp = std::fs::read_to_string("/proc/net/pnp").ok()?;
    if !pnp.lines().any(|l| l.trim() == "#PROTO: DHCP") {
        return None;
    }
    pnp.lines().find_map(|l| l.strip_prefix("bootserver ")).and_then(|a| a.trim().parse().ok())
}

fn renew(server: Ipv4Addr) -> io::Result<(Ipv4Addr, u32)> {
    let probe = UdpSocket::bind("0.0.0.0:0")?;
    probe.connect((server, 67))?;
    let std::net::SocketAddr::V4(local) = probe.local_addr()? else {
        return Err(io::Error::other("the machine has no IPv4 address"));
    };
    let ip = *local.ip();
    let mac = mac()?;
    let xid = std::process::id() ^ (std::time::SystemTime::now().elapsed().unwrap_or_default().as_nanos() as u32);
    let socket = UdpSocket::bind("0.0.0.0:68")?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    socket.send_to(&request(xid, ip, mac), (server, 67))?;
    let mut buf = [0u8; 1500];
    loop {
        let (n, _) = socket.recv_from(&mut buf)?;
        let Some((header, rest)) = buf.get(..n).and_then(|reply| reply.split_at_checked(240)) else { continue };
        if header.first() != Some(&2) || header.get(4..8) != Some(xid.to_be_bytes().as_slice()) {
            continue;
        }
        let (kind, lease) = options(rest);
        return match kind {
            Some(ACK) => Ok((ip, lease.unwrap_or(RETRY.as_secs() as u32 * 2))),
            Some(NAK) => Err(io::Error::other(format!("the server refused {ip}"))),
            _ => Err(io::Error::other("the server's answer was not an acknowledgement")),
        };
    }
}

fn mac() -> io::Result<[u8; 6]> {
    let text = std::fs::read_to_string("/sys/class/net/eth0/address")?;
    let mut mac = [0u8; 6];
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() != 6 {
        return Err(io::Error::other("eth0 has no hardware address"));
    }
    for (byte, part) in mac.iter_mut().zip(parts) {
        *byte = u8::from_str_radix(part, 16).map_err(io::Error::other)?;
    }
    Ok(mac)
}

fn request(xid: u32, ip: Ipv4Addr, mac: [u8; 6]) -> Vec<u8> {
    let mut head = [0u8; 240];
    head[0] = 1;
    head[1] = 1;
    head[2] = 6;
    head[4..8].copy_from_slice(&xid.to_be_bytes());
    head[12..16].copy_from_slice(&ip.octets());
    head[28..34].copy_from_slice(&mac);
    head[236..240].copy_from_slice(&[99, 130, 83, 99]);
    let mut packet = head.to_vec();
    packet.extend_from_slice(&[53, 1, REQUEST]);
    packet.extend_from_slice(&[61, 7, 1]);
    packet.extend_from_slice(&mac);
    packet.extend_from_slice(&[55, 3, 1, 3, 6, 255]);
    packet.resize(300, 0);
    packet
}

/// The message type and the lease time of a reply's options.
fn options(mut rest: &[u8]) -> (Option<u8>, Option<u32>) {
    let (mut kind, mut lease) = (None, None);
    while let Some((&code, tail)) = rest.split_first() {
        match code {
            0 => rest = tail,
            255 => break,
            _ => {
                let Some((&len, tail)) = tail.split_first() else { break };
                let Some((value, after)) = tail.split_at_checked(len as usize) else { break };
                match (code, value) {
                    (53, [k]) => kind = Some(*k),
                    (51, [a, b, c, d]) => lease = Some(u32::from_be_bytes([*a, *b, *c, *d])),
                    _ => {}
                }
                rest = after;
            }
        }
    }
    (kind, lease)
}
