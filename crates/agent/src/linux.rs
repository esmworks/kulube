use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;

/// The vsock port the host connects to. Ports below 1024 are privileged in the Linux vsock layer.
pub const PORT: u32 = 1024;

pub fn run() -> ! {
    for (source, target, kind) in [
        ("proc", "/proc", "proc"),
        ("sysfs", "/sys", "sysfs"),
        ("devtmpfs", "/dev", "devtmpfs"),
    ] {
        if let Err(e) = mount(source, target, kind) {
            eprintln!("kulube-agent: {target} not mounted: {e}");
        }
    }
    println!("kulube-agent: up as pid {}", std::process::id());
    loop {
        match serve() {
            Ok(()) => {}
            Err(e) => eprintln!("kulube-agent: vsock: {e}"),
        }
        // PID 1 must never return, or the kernel panics: wait and listen again.
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

fn mount(source: &str, target: &str, kind: &str) -> io::Result<()> {
    std::fs::create_dir_all(target)?;
    let (source, target, kind) = (
        CString::new(source)?,
        CString::new(target)?,
        CString::new(kind)?,
    );
    let done = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            kind.as_ptr(),
            0,
            std::ptr::null(),
        )
    };
    if done == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Listens on `PORT` and echoes what each connection sends, each on its own thread.
fn serve() -> io::Result<()> {
    let listener = listen(PORT)?;
    loop {
        let fd = unsafe {
            libc::accept4(
                listener,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let stream = unsafe { File::from_raw_fd(fd) };
        std::thread::spawn(move || {
            if let Err(e) = echo(stream) {
                eprintln!("kulube-agent: connection: {e}");
            }
        });
    }
}

fn listen(port: u32) -> io::Result<i32> {
    let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut addr: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
    addr.svm_family = libc::AF_VSOCK as libc::sa_family_t;
    addr.svm_port = port;
    addr.svm_cid = libc::VMADDR_CID_ANY;
    let len = std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t;
    if unsafe { libc::bind(fd, (&raw const addr).cast(), len) } != 0
        || unsafe { libc::listen(fd, 16) } != 0
    {
        let e = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e);
    }
    Ok(fd)
}

fn echo(mut stream: File) -> io::Result<()> {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        stream.write_all(&buf[..n])?;
    }
}
