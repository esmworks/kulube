//! Pseudo-terminals for processes that asked for a terminal (`docker exec -t`, `docker run -t`): the process gets the
//! terminal's side as its input and outputs and as its controlling terminal, and the agent keeps the other side, through
//! which the host's input, output and size pass.

use std::ffi::CStr;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};

/// A new pseudo-terminal: the agent's side and the process's side.
pub fn open() -> io::Result<(File, File)> {
    let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if master < 0 {
        return Err(io::Error::last_os_error());
    }
    let master = unsafe { File::from_raw_fd(master) };
    crate::linux::check(unsafe { libc::grantpt(master.as_raw_fd()) })?;
    crate::linux::check(unsafe { libc::unlockpt(master.as_raw_fd()) })?;
    let mut name = [0 as libc::c_char; 128];
    let named = unsafe { libc::ptsname_r(master.as_raw_fd(), name.as_mut_ptr(), name.len()) };
    if named != 0 {
        return Err(io::Error::from_raw_os_error(named));
    }
    let path = unsafe { CStr::from_ptr(name.as_ptr()) };
    let slave = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if slave < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((master, unsafe { File::from_raw_fd(slave) }))
}

/// Gives the terminal its size; the process learns of it through `SIGWINCH`.
pub fn resize(master: &File, rows: u16, cols: u16) {
    let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size) };
}

/// Makes the calling process, a child about to run its program, the leader of a new session with the terminal on its
/// input as its controlling terminal, so that the terminal's signals (Ctrl-C) reach it. Runs between fork and exec.
pub fn take_as_controlling() -> io::Result<()> {
    if unsafe { libc::setsid() } < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::ioctl(0, libc::TIOCSCTTY, 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
