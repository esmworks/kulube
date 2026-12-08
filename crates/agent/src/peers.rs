//! Connections between containers. Machines cannot reach one another over their network cards (on macOS the host's
//! NAT keeps them apart), so each container gets an address on `tun0` and the others' addresses are routed there. The
//! agent answers those packets with its own TCP stack: a connection the guest begins to another container is held
//! until the host, which alone knows who that address is and whether the two share a network, has made the other end;
//! a connection from another container is made from that container's address, so the server sees who connects and a
//! port nobody listens on refuses, as on a real network.

use crate::exec::Writer;
use crate::tun::{self, Device};
use kulube_protocol::{Dial, HostEntry, Request, frame, read_request, write_frame};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::tcp::{self, State};
use smoltcp::time::Instant;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::Ipv4Addr;
use std::os::fd::AsRawFd;
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, TrySendError, channel, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The containers' network. Each container's address is in it; the last address is the agent's own stack.
const PREFIX: u8 = 16;
const STACK: Ipv4Addr = Ipv4Addr::new(10, 89, 255, 254);
/// How long a connection waits for the host's answer before it is refused.
const HOLD: Duration = Duration::from_secs(20);
const BUFFER: usize = 256 * 1024;
const CHUNKS: usize = 8;

const HOSTS: &str = "/etc/hosts";
const BEGIN: &str = "# kulube network";
const END: &str = "# end of kulube network";

enum Command {
    Answer { id: u64, accept: bool, stream: File },
    Inbound { from: Ipv4Addr, port: u16, stream: File },
}

struct Net {
    commands: Sender<Command>,
    wake: File,
    /// The open `Network` connection, where dials go.
    control: Mutex<Option<Writer>>,
}

static NET: OnceLock<Net> = OnceLock::new();

fn wake() {
    if let Some(net) = NET.get() {
        let _ = (&net.wake).write(&[1]);
    }
}

fn send(command: Command) -> io::Result<()> {
    let net = NET.get().ok_or_else(|| io::Error::other("the machine is on no network"))?;
    net.commands.send(command).map_err(|_| io::Error::other("the network has stopped"))?;
    wake();
    Ok(())
}

/// `Network`: sets the machine on its networks at the first call, then keeps the connection to hear new hosts and to
/// send dials on.
pub fn network(address: String, hosts: Vec<HostEntry>, mut reader: File, writer: Writer) -> io::Result<()> {
    let address: Ipv4Addr = address.parse().map_err(|_| io::Error::other(format!("{address} is not an address")))?;
    if NET.get().is_none() {
        let started = start(address);
        if let Err(e) = started {
            let message = format!("the network could not be set up: {e}");
            return write_frame(
                &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                frame::FAILED,
                message.as_bytes(),
            );
        }
    }
    write_hosts(&hosts)?;
    let net = NET.get().ok_or_else(|| io::Error::other("the network was not set up"))?;
    *net.control.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(writer.clone());
    write_frame(&mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner), frame::STARTED, &[])?;
    loop {
        match read_request(&mut reader) {
            Ok(Request::Network { hosts, .. }) => write_hosts(&hosts)?,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    let mut control = net.control.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if control.as_ref().is_some_and(|w| std::sync::Arc::ptr_eq(w, &writer)) {
        *control = None;
    }
    Ok(())
}

pub fn answer(id: u64, accept: bool, stream: File) -> io::Result<()> {
    send(Command::Answer { id, accept, stream })
}

pub fn inbound(from: String, port: u16, stream: File) -> io::Result<()> {
    let from: Ipv4Addr = from.parse().map_err(|_| io::Error::other(format!("{from} is not an address")))?;
    send(Command::Inbound { from, port, stream })
}

/// Rewrites the part of `/etc/hosts` that names the other containers. The file is a bind mount, so it is written in
/// place rather than replaced.
fn write_hosts(hosts: &[HostEntry]) -> io::Result<()> {
    let old = std::fs::read_to_string(HOSTS).unwrap_or_default();
    let mut text = String::new();
    let mut inside = false;
    for line in old.lines() {
        if line == BEGIN {
            inside = true;
        } else if line == END {
            inside = false;
        } else if !inside {
            text.push_str(line);
            text.push('\n');
        }
    }
    if !hosts.is_empty() {
        text.push_str(BEGIN);
        text.push('\n');
        for entry in hosts {
            text.push_str(&format!("{}\t{}\n", entry.address, entry.names.join(" ")));
        }
        text.push_str(END);
        text.push('\n');
    }
    std::fs::OpenOptions::new().write(true).truncate(true).create(true).open(HOSTS)?.write_all(text.as_bytes())
}

fn start(address: Ipv4Addr) -> io::Result<()> {
    let file = tun::open(address, PREFIX)?;
    let mut pipe = [0i32; 2];
    crate::linux::check(unsafe { libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) })?;
    let wake_read = unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(pipe[0]) };
    let wake_write = unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(pipe[1]) };
    let (commands, received) = channel();
    let _ = NET.set(Net { commands, wake: wake_write, control: Mutex::new(None) });
    let mut stack = Stack::new(Device { file, rx: Default::default() }, address);
    std::thread::spawn(move || stack.run(wake_read, received));
    Ok(())
}

/// A connection the guest began, waiting for the host's answer.
struct Held {
    packet: Vec<u8>,
    src: IpEndpoint,
    dst: IpEndpoint,
    since: std::time::Instant,
}

enum Phase {
    /// Made from another container's address; the host hears that it is made, or refused, once it is.
    Connecting(File),
    Open,
}

/// One connection of the stack joined to a host connection, which a reader and a writer thread carry.
struct Link {
    handle: SocketHandle,
    phase: Phase,
    stream: Option<File>,
    to_host: Option<SyncSender<Vec<u8>>>,
    from_host: Option<Receiver<Vec<u8>>>,
    /// Bytes taken from the stack that the writer thread has no room for yet.
    out: Option<Vec<u8>>,
    /// Bytes from the host that the stack has no room for yet.
    input: Vec<u8>,
    host_done: bool,
    closed: bool,
}

impl Link {
    fn new(handle: SocketHandle, phase: Phase) -> Link {
        Link {
            handle,
            phase,
            stream: None,
            to_host: None,
            from_host: None,
            out: None,
            input: Vec::new(),
            host_done: false,
            closed: false,
        }
    }

    /// Starts carrying the host connection's bytes.
    fn open(&mut self, stream: File) -> io::Result<()> {
        let mut reading = stream.try_clone()?;
        let mut writing = stream.try_clone()?;
        let (to_stack, from_host) = sync_channel::<Vec<u8>>(CHUNKS);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = match reading.read(&mut buf) {
                    Ok(0) | Err(_) => 0,
                    Ok(n) => n,
                };
                let gone = to_stack.send(buf.get(..n).unwrap_or_default().to_vec()).is_err();
                wake();
                if n == 0 || gone {
                    return;
                }
            }
        });
        let (to_host, from_stack) = sync_channel::<Vec<u8>>(CHUNKS);
        std::thread::spawn(move || {
            for chunk in from_stack {
                if writing.write_all(&chunk).is_err() {
                    break;
                }
                wake();
            }
            unsafe { libc::shutdown(writing.as_raw_fd(), libc::SHUT_WR) };
        });
        self.stream = Some(stream);
        self.to_host = Some(to_host);
        self.from_host = Some(from_host);
        self.phase = Phase::Open;
        Ok(())
    }

    /// Ends the host connection both ways, which also ends its reader.
    fn cut(&mut self) {
        if let Some(stream) = &self.stream {
            unsafe { libc::shutdown(stream.as_raw_fd(), libc::SHUT_RDWR) };
        }
        self.to_host = None;
    }
}

struct Stack {
    device: Device,
    iface: Interface,
    sockets: SocketSet<'static>,
    address: Ipv4Addr,
    held: BTreeMap<u64, Held>,
    links: Vec<Link>,
    next_id: u64,
    next_port: u16,
}

fn endpoint((address, port): (Ipv4Addr, u16)) -> IpEndpoint {
    IpEndpoint::new(IpAddress::Ipv4(address), port)
}

fn new_socket() -> tcp::Socket<'static> {
    let mut socket = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; BUFFER]), tcp::SocketBuffer::new(vec![0; BUFFER]));
    socket.set_nagle_enabled(false);
    socket
}

impl Stack {
    fn new(mut device: Device, address: Ipv4Addr) -> Stack {
        let mut config = Config::new(HardwareAddress::Ip);
        config.random_seed =
            u64::from(std::process::id()) ^ std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_nanos() as u64);
        let mut iface = Interface::new(config, &mut device, Instant::now());
        iface.update_ip_addrs(|addrs| {
            let _ = addrs.push(IpCidr::new(IpAddress::Ipv4(STACK), PREFIX));
        });
        iface.set_any_ip(true);
        let _ = iface.routes_mut().add_default_ipv4_route(STACK);
        Stack {
            device,
            iface,
            sockets: SocketSet::new(Vec::new()),
            address,
            held: BTreeMap::new(),
            links: Vec::new(),
            next_id: 1,
            next_port: 49152,
        }
    }

    fn run(&mut self, mut wake: File, commands: Receiver<Command>) {
        loop {
            let delay = self.iface.poll_delay(Instant::now(), &self.sockets).map(|d| d.total_millis());
            let timeout = delay.map_or(1000, |ms| ms.min(1000) as i32);
            let mut fds = [
                libc::pollfd { fd: self.device.file.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
            let mut drained = [0u8; 256];
            while matches!(wake.read(&mut drained), Ok(n) if n > 0) {}
            for packet in self.device.read_all() {
                self.take(packet);
            }
            loop {
                match commands.try_recv() {
                    Ok(command) => self.command(command),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            self.expire();
            self.iface.poll(Instant::now(), &mut self.device, &mut self.sockets);
            self.carry();
            self.iface.poll(Instant::now(), &mut self.device, &mut self.sockets);
        }
    }

    /// Lets a packet through to the stack, unless it begins a connection: that waits for the host.
    fn take(&mut self, packet: Vec<u8>) {
        let Some(syn) = tun::syn(&packet) else {
            self.device.rx.push_back(packet);
            return;
        };
        let (src, dst) = (endpoint(syn.src), endpoint(syn.dst));
        let known = self.links.iter().any(|link| {
            let socket = self.sockets.get::<tcp::Socket>(link.handle);
            socket.remote_endpoint() == Some(src) && socket.local_endpoint() == Some(dst)
        }) || self.held.values().any(|held| held.src == src && held.dst == dst);
        if known {
            return;
        }
        let id = self.next_id;
        self.next_id += 1;
        let dial = Dial { id, address: syn.dst.0.to_string(), port: syn.dst.1 };
        let sent = NET
            .get()
            .and_then(|net| net.control.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone())
            .is_some_and(|control| {
                let line = serde_json::to_vec(&dial).unwrap_or_default();
                write_frame(
                    &mut *control.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                    frame::STDOUT,
                    &line,
                )
                .is_ok()
            });
        if sent {
            self.held.insert(id, Held { packet, src, dst, since: std::time::Instant::now() });
        } else {
            self.refuse(packet);
        }
    }

    /// Hands a connection's first packet to the stack with nothing listening, which answers it with a reset.
    fn refuse(&mut self, packet: Vec<u8>) {
        self.device.rx.push_back(packet);
        self.iface.poll(Instant::now(), &mut self.device, &mut self.sockets);
    }

    fn expire(&mut self) {
        let late: Vec<u64> = self.held.iter().filter(|(_, h)| h.since.elapsed() > HOLD).map(|(id, _)| *id).collect();
        for id in late {
            if let Some(held) = self.held.remove(&id) {
                self.refuse(held.packet);
            }
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Answer { id, accept, mut stream } => {
                let Some(held) = self.held.remove(&id) else {
                    let _ = write_frame(&mut stream, frame::FAILED, b"the connection is gone");
                    return;
                };
                if !accept {
                    self.refuse(held.packet);
                    return;
                }
                let mut socket = new_socket();
                if socket.listen(held.dst).is_err() {
                    self.refuse(held.packet);
                    return;
                }
                let handle = self.sockets.add(socket);
                // The listener takes this one packet now, before any other connection's first packet can reach it.
                self.device.rx.push_back(held.packet);
                self.iface.poll(Instant::now(), &mut self.device, &mut self.sockets);
                let mut link = Link::new(handle, Phase::Open);
                if write_frame(&mut stream, frame::STARTED, &[]).is_err() || link.open(stream).is_err() {
                    self.sockets.get_mut::<tcp::Socket>(handle).abort();
                    link.closed = true;
                }
                self.links.push(link);
            }
            Command::Inbound { from, port, mut stream } => {
                let local = self.free_port(from);
                let mut socket = new_socket();
                let made =
                    socket.connect(self.iface.context(), endpoint((self.address, port)), endpoint((from, local)));
                if made.is_err() {
                    let _ = write_frame(&mut stream, frame::FAILED, b"the connection could not be begun");
                    return;
                }
                let handle = self.sockets.add(socket);
                self.links.push(Link::new(handle, Phase::Connecting(stream)));
            }
        }
    }

    /// A local port no connection from `from` uses.
    fn free_port(&mut self, from: Ipv4Addr) -> u16 {
        loop {
            let port = self.next_port;
            self.next_port = if port == u16::MAX { 49152 } else { port + 1 };
            let used = self.links.iter().any(|link| {
                self.sockets.get::<tcp::Socket>(link.handle).local_endpoint() == Some(endpoint((from, port)))
            });
            if !used {
                return port;
            }
        }
    }

    /// Moves bytes between each connection of the stack and its host connection, and ends what has ended.
    fn carry(&mut self) {
        let mut done = Vec::new();
        for (index, link) in self.links.iter_mut().enumerate() {
            let socket = self.sockets.get_mut::<tcp::Socket>(link.handle);
            if matches!(link.phase, Phase::Connecting(_)) {
                let state = socket.state();
                if matches!(state, State::SynSent | State::SynReceived) {
                    continue;
                }
                let Phase::Connecting(mut stream) = std::mem::replace(&mut link.phase, Phase::Open) else { continue };
                if !matches!(state, State::Established | State::CloseWait) {
                    let _ = write_frame(&mut stream, frame::FAILED, b"connection refused");
                    done.push(index);
                    continue;
                }
                if write_frame(&mut stream, frame::STARTED, &[]).is_err() || link.open(stream).is_err() {
                    socket.abort();
                    done.push(index);
                    continue;
                }
            }
            loop {
                if let Some(chunk) = link.out.take() {
                    match link.to_host.as_ref().map(|tx| tx.try_send(chunk)) {
                        Some(Err(TrySendError::Full(chunk))) => {
                            link.out = Some(chunk);
                            break;
                        }
                        Some(Err(TrySendError::Disconnected(_))) => {
                            socket.abort();
                            break;
                        }
                        _ => {}
                    }
                }
                if !socket.can_recv() {
                    break;
                }
                link.out = socket.recv(|buf| (buf.len(), buf.to_vec())).ok();
            }
            loop {
                if link.input.is_empty() && !link.host_done {
                    match link.from_host.as_ref().map(|rx| rx.try_recv()) {
                        Some(Ok(chunk)) if chunk.is_empty() => link.host_done = true,
                        Some(Ok(chunk)) => link.input = chunk,
                        Some(Err(TryRecvError::Disconnected)) => link.host_done = true,
                        _ => break,
                    }
                }
                if link.input.is_empty() || !socket.can_send() {
                    break;
                }
                match socket.send_slice(&link.input) {
                    Ok(n) => {
                        link.input.drain(..n);
                    }
                    Err(_) => break,
                }
            }
            if link.host_done && link.input.is_empty() && !link.closed {
                socket.close();
                link.closed = true;
            }
            let state = socket.state();
            let remote_finished =
                matches!(state, State::CloseWait | State::LastAck | State::Closing | State::TimeWait | State::Closed);
            if remote_finished && !socket.can_recv() && link.out.is_none() {
                link.to_host = None;
            }
            if state == State::Closed && !link.closed {
                // Reset by the other end, or given up on: the host connection ends too.
                link.cut();
                done.push(index);
            } else if matches!(state, State::Closed | State::TimeWait) && link.out.is_none() {
                done.push(index);
            }
        }
        for index in done.into_iter().rev() {
            let link = self.links.remove(index);
            self.sockets.remove(link.handle);
        }
    }
}
