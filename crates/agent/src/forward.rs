//! A published port: the host takes a connection on its own port and asks the agent for one to the container's port,
//! which the agent makes on the guest's loopback and joins to the host's, byte for byte. Going through the agent rather
//! than the guest's network card works the same on every backend, including those whose network the host cannot dial.

use crate::exec::Writer;
use kulube_protocol::{frame, write_frame};
use std::fs::File;
use std::io;
use std::net::{Shutdown, TcpStream};
use std::os::fd::AsRawFd;

pub fn connect(port: u16, mut from_host: File, writer: Writer) -> io::Result<()> {
    let made = TcpStream::connect(("127.0.0.1", port)).or_else(|_| TcpStream::connect(("::1", port)));
    let tcp = match made {
        Ok(tcp) => tcp,
        Err(e) => {
            let message = format!("port {port}: {e}");
            return write_frame(
                &mut *writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
                frame::FAILED,
                message.as_bytes(),
            );
        }
    };
    let _ = tcp.set_nodelay(true);
    let mut to_host = {
        let mut w = writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        write_frame(&mut *w, frame::STARTED, &[])?;
        w.try_clone()?
    };
    let mut to_port = tcp.try_clone()?;
    let upward = std::thread::spawn(move || {
        let _ = io::copy(&mut from_host, &mut to_port);
        let _ = to_port.shutdown(Shutdown::Write);
    });
    let mut from_port = tcp;
    let _ = io::copy(&mut from_port, &mut to_host);
    unsafe { libc::shutdown(to_host.as_raw_fd(), libc::SHUT_WR) };
    let _ = upward.join();
    Ok(())
}
