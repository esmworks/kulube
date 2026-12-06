//! The local sockets a machine's background process answers on. Windows has had Unix sockets since Windows 10 1803,
//! though the standard library offers them only on Unix systems.

#[cfg(unix)]
pub use std::os::unix::net::{UnixListener, UnixStream};
#[cfg(windows)]
pub use uds_windows::{UnixListener, UnixStream};
