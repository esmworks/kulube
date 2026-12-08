//! Published ports (`-p 8080:80`): the machine process listens on the host's port and joins each connection it takes to
//! a connection the agent makes to the container's port on the guest's loopback, over vsock. The guest's network card
//! is not used, so this works alike on every backend, also where the host cannot reach the guest's address.

use crate::machines::Port;
use crate::vm;
use anyhow::{Context, Result, bail};
use kulube_protocol::{PORT, Request, frame, read_frame, write_request};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::Arc;

/// A port as `-p` gives it: `[HOST_IP:][HOST_PORT:]PORT[/tcp]`. Without a host port any free one is taken.
pub fn parse(text: &str) -> Result<Port> {
    let (spec, protocol) = text.split_once('/').unwrap_or((text, "tcp"));
    if protocol != "tcp" {
        bail!("-p {text}: only TCP ports can be published");
    }
    let number = |part: &str| -> Result<u16> {
        if part.contains('-') {
            bail!("-p {text}: port ranges are not supported");
        }
        part.parse().with_context(|| format!("-p {text}: {part} is not a port"))
    };
    let parts: Vec<&str> = spec.rsplitn(3, ':').collect();
    let (host_ip, host_port, port) = match parts.as_slice() {
        [port] => ("0.0.0.0", 0, number(port)?),
        [port, host_port] => ("0.0.0.0", number(host_port)?, number(port)?),
        [port, host_port, host_ip] => {
            let host_port = if host_port.is_empty() { 0 } else { number(host_port)? };
            (host_ip.trim_start_matches('[').trim_end_matches(']'), host_port, number(port)?)
        }
        _ => bail!("-p {text} is not a port"),
    };
    if port == 0 {
        bail!("-p {text}: the container's port cannot be 0");
    }
    Ok(Port { host_ip: if host_ip.is_empty() { "0.0.0.0".into() } else { host_ip.to_string() }, host_port, port })
}

/// Takes the host's ports before the machine boots, so that a port in use fails the start at once, as docker's does.
/// Gives each listener with the port it was given.
pub fn bind(ports: &[Port]) -> Result<Vec<(TcpListener, Port)>> {
    let mut bound = Vec::new();
    for port in ports {
        let listener = TcpListener::bind((port.host_ip.as_str(), port.host_port)).with_context(|| {
            format!("Bind for {}:{} failed: port is already allocated", port.host_ip, port.host_port)
        })?;
        let given = Port { host_port: listener.local_addr()?.port(), ..port.clone() };
        bound.push((listener, given));
    }
    Ok(bound)
}

/// Serves the listeners for as long as the machine process lives.
pub fn serve(bound: Vec<(TcpListener, Port)>, machine: Arc<vm::Machine>) {
    for (listener, port) in bound {
        let machine = machine.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else { continue };
                let machine = machine.clone();
                let port = port.port;
                std::thread::spawn(move || {
                    if let Err(e) = join(client, &machine, port) {
                        eprintln!("kulube: port {port}: {e:#}");
                    }
                });
            }
        });
    }
}

/// Joins a connection the host took to one the agent makes to the container's port.
fn join(client: TcpStream, machine: &vm::Machine, port: u16) -> Result<()> {
    let _ = client.set_nodelay(true);
    let mut agent = machine.connect(PORT)?;
    write_request(&mut agent, &Request::Connect { port })?;
    match read_frame(&mut agent)? {
        Some((frame::STARTED, _)) => {}
        Some((frame::FAILED, why)) => bail!("{}", String::from_utf8_lossy(&why)),
        _ => bail!("the agent did not answer"),
    }
    let mut to_agent = agent.try_clone()?;
    let mut from_client = client.try_clone()?;
    let upward = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut to_agent);
        vm::close_write(&to_agent);
    });
    let mut buf = vec![0u8; 256 * 1024];
    let mut to_client = client;
    loop {
        let n = match agent.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let Some(data) = buf.get(..n) else { break };
        if to_client.write_all(data).is_err() {
            break;
        }
    }
    let _ = to_client.shutdown(Shutdown::Write);
    let _ = upward.join();
    Ok(())
}

/// `0.0.0.0:8080->80/tcp`, as `docker ps` shows a published port.
pub fn describe(port: &Port) -> String {
    format!("{}:{}->{}/tcp", port.host_ip, port.host_port, port.port)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(host_ip: &str, host_port: u16, port: u16) -> Port {
        Port { host_ip: host_ip.into(), host_port, port }
    }

    #[test]
    fn ports_read_as_docker_writes_them() {
        assert_eq!(parse("80").unwrap(), port("0.0.0.0", 0, 80));
        assert_eq!(parse("8080:80").unwrap(), port("0.0.0.0", 8080, 80));
        assert_eq!(parse("127.0.0.1:8080:80/tcp").unwrap(), port("127.0.0.1", 8080, 80));
        assert_eq!(parse("127.0.0.1::80").unwrap(), port("127.0.0.1", 0, 80));
        assert!(parse("53:53/udp").is_err());
        assert!(parse("8000-8001:8000-8001").is_err());
        assert!(parse("x:80").is_err());
    }
}
