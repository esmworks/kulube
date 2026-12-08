//! The machine's `tun0`: the kernel sends it every packet for another container's address, and the agent's own TCP
//! stack (`crate::peers`) answers them. Set up with plain ioctls, as the guest has no network tools.

use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::time::Instant;
use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, FromRawFd};

pub const NAME: &str = "tun0";
pub const MTU: usize = 1500;

const TUNSETIFF: libc::c_ulong = 0x4004_54ca;
const IFF_TUN: i16 = 0x0001;
const IFF_NO_PI: i16 = 0x1000;

/// `struct ifreq`: an interface's name, then a union of which these uses take a flags word or an address.
#[repr(C)]
struct IfReq {
    name: [u8; 16],
    data: [u8; 24],
}

impl IfReq {
    fn new(name: &str) -> IfReq {
        let mut req = IfReq { name: [0; 16], data: [0; 24] };
        // A name longer than the field is cut at its end, as the kernel's own interface names are.
        req.name.iter_mut().zip(name.bytes()).for_each(|(to, from)| *to = from);
        req
    }

    fn set_flags(&mut self, flags: i16) {
        self.data[..2].copy_from_slice(&flags.to_ne_bytes());
    }

    fn flags(&self) -> i16 {
        i16::from_ne_bytes([self.data[0], self.data[1]])
    }

    /// A `sockaddr_in` with the address and no port.
    fn set_address(&mut self, address: Ipv4Addr) {
        self.data = [0; 24];
        self.data[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
        self.data[4..8].copy_from_slice(&address.octets());
    }
}

fn ioctl(fd: i32, request: libc::c_ulong, req: &mut IfReq) -> io::Result<()> {
    crate::linux::check(unsafe { libc::ioctl(fd, request as _, req as *mut IfReq) })
}

/// Makes `tun0` with `address` in a network of `prefix` bits and brings it up; the kernel then routes that network to
/// it. Returns the device's file, which reads and writes whole IPv4 packets and does not block.
pub fn open(address: Ipv4Addr, prefix: u8) -> io::Result<File> {
    let path = CString::new("/dev/net/tun")?;
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC | libc::O_NONBLOCK) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let device = unsafe { File::from_raw_fd(fd) };
    let mut req = IfReq::new(NAME);
    req.set_flags(IFF_TUN | IFF_NO_PI);
    ioctl(fd, TUNSETIFF, &mut req)?;

    let control = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if control < 0 {
        return Err(io::Error::last_os_error());
    }
    let control = unsafe { File::from_raw_fd(control) };
    let fd = control.as_raw_fd();
    let mut req = IfReq::new(NAME);
    req.set_address(address);
    ioctl(fd, libc::SIOCSIFADDR, &mut req)?;
    let mask = Ipv4Addr::from(u32::MAX.checked_shl(32 - u32::from(prefix)).unwrap_or(0));
    req.set_address(mask);
    ioctl(fd, libc::SIOCSIFNETMASK, &mut req)?;
    let mut req = IfReq::new(NAME);
    ioctl(fd, libc::SIOCGIFFLAGS, &mut req)?;
    req.set_flags(req.flags() | libc::IFF_UP as i16 | libc::IFF_RUNNING as i16);
    ioctl(fd, libc::SIOCSIFFLAGS, &mut req)?;
    Ok(device)
}

/// The device as smoltcp sees it: packets the agent let through wait in `rx`; what smoltcp sends is written at once.
pub struct Device {
    pub file: File,
    pub rx: VecDeque<Vec<u8>>,
}

impl Device {
    /// Reads every packet the kernel has for the device now.
    pub fn read_all(&mut self) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        let mut buf = vec![0u8; 65536];
        loop {
            match self.file.read(&mut buf) {
                Ok(0) | Err(_) => return packets,
                Ok(n) => match buf.get(..n) {
                    Some(packet) => packets.push(packet.to_vec()),
                    None => return packets,
                },
            }
        }
    }
}

pub struct Rx(Vec<u8>);
pub struct Tx<'a>(&'a File);

impl phy::RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut buf = vec![0u8; len];
        let result = f(&mut buf);
        let _ = (&*self.0).write(&buf);
        result
    }
}

impl phy::Device for Device {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _now: Instant) -> Option<(Rx, Tx<'_>)> {
        let packet = self.rx.pop_front()?;
        Some((Rx(packet), Tx(&self.file)))
    }

    fn transmit(&mut self, _now: Instant) -> Option<Tx<'_>> {
        Some(Tx(&self.file))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = MTU;
        caps
    }
}

/// The parts of a TCP packet the agent decides on: whether it opens a connection, and its two ends.
pub struct Syn {
    pub src: (Ipv4Addr, u16),
    pub dst: (Ipv4Addr, u16),
}

/// The ends of an IPv4 TCP packet that has SYN and not ACK, as one that opens a connection has.
pub fn syn(packet: &[u8]) -> Option<Syn> {
    let (ip, _) = packet.split_first_chunk::<20>()?;
    let &[first, _, _, _, _, _, _, _, _, protocol, _, _, s0, s1, s2, s3, d0, d1, d2, d3] = ip;
    if first >> 4 != 4 || protocol != 6 {
        return None;
    }
    let header = usize::from(first & 0x0f) * 4;
    let tcp = packet.get(header..)?.first_chunk::<20>()?;
    let &[sp0, sp1, dp0, dp1, _, _, _, _, _, _, _, _, _, flags, ..] = tcp;
    if flags & 0x02 == 0 || flags & 0x10 != 0 {
        return None;
    }
    let src = Ipv4Addr::new(s0, s1, s2, s3);
    let dst = Ipv4Addr::new(d0, d1, d2, d3);
    Some(Syn { src: (src, u16::from_be_bytes([sp0, sp1])), dst: (dst, u16::from_be_bytes([dp0, dp1])) })
}
