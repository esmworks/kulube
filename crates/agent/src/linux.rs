//! PID 1's own work: the mounts, the switch to the machine's disk, and listening for the host.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::FromRawFd;
use std::path::Path;

pub fn run() -> ! {
    for (source, target, kind) in
        [("proc", "/proc", "proc"), ("sysfs", "/sys", "sysfs"), ("devtmpfs", "/dev", "devtmpfs")]
    {
        if let Err(e) = mount(source, target, kind, 0, "") {
            eprintln!("kulube-agent: {target} not mounted: {e}");
        }
    }
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let param = |name: &str| {
        cmdline.split_whitespace().find_map(|w| w.strip_prefix(name)?.strip_prefix('=')).map(str::to_string)
    };
    if let Some(device) = param("kulube.root") {
        let shm = param("kulube.shm").unwrap_or_else(|| "512m".into());
        if let Err(e) = switch_root(&device, &shm) {
            eprintln!("kulube-agent: {device} could not become the root: {e}");
        }
    }
    crate::reaper::start();
    println!("kulube-agent: ready as pid {}", std::process::id());
    loop {
        if let Err(e) = serve() {
            eprintln!("kulube-agent: vsock: {e}");
        }
        // PID 1 must never return, or the kernel panics: wait and listen again.
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// Mounts `device` (ext4) as the new root with what programs expect under it, and moves into it. The ramdisk stays
/// underneath, out of reach; it only holds this program.
fn switch_root(device: &str, shm: &str) -> io::Result<()> {
    let new = "/newroot";
    std::fs::create_dir_all(new)?;
    mount(device, new, "ext4", 0, "noinit_itable")?;
    let under = |p: &str| format!("{new}{p}");
    for dir in ["/proc", "/sys", "/dev", "/tmp", "/run", "/etc"] {
        std::fs::create_dir_all(under(dir))?;
    }
    mount("proc", &under("/proc"), "proc", 0, "")?;
    mount("sysfs", &under("/sys"), "sysfs", 0, "")?;
    mount("devtmpfs", &under("/dev"), "devtmpfs", 0, "")?;
    mount("devpts", &under("/dev/pts"), "devpts", 0, "newinstance,ptmxmode=0666,mode=0620,gid=5")?;
    mount("shm", &under("/dev/shm"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, &format!("mode=1777,size={shm}"))?;
    if mount("cgroup2", &under("/sys/fs/cgroup"), "cgroup2", 0, "").is_err() {
        eprintln!("kulube-agent: no cgroup2");
    }
    resolv_conf(new)?;
    let new = CString::new(new)?;
    let dot = CString::new(".")?;
    let slash = CString::new("/")?;
    unsafe {
        check(libc::chdir(new.as_ptr()))?;
        check(libc::mount(dot.as_ptr(), slash.as_ptr(), std::ptr::null(), libc::MS_MOVE, std::ptr::null()))?;
        check(libc::chroot(dot.as_ptr()))?;
        check(libc::chdir(slash.as_ptr()))?;
    }
    Ok(())
}

/// The name servers the kernel learned with DHCP, laid over the image's `/etc/resolv.conf` from a small memory file
/// system, so that what the machine writes never reaches the image.
fn resolv_conf(new: &str) -> io::Result<()> {
    let pnp = std::fs::read_to_string("/proc/net/pnp").unwrap_or_default();
    let servers: String = pnp.lines().filter(|l| l.starts_with("nameserver")).map(|l| format!("{l}\n")).collect();
    if servers.is_empty() {
        return Ok(());
    }
    mount("kulube", "/kulube", "tmpfs", 0, "size=1m")?;
    std::fs::write("/kulube/resolv.conf", servers)?;
    let target = format!("{new}/etc/resolv.conf");
    match std::fs::symlink_metadata(&target) {
        Ok(m) if m.file_type().is_symlink() => return Ok(()),
        Ok(_) => {}
        Err(_) => drop(File::create(&target)?),
    }
    mount("/kulube/resolv.conf", &target, "", libc::MS_BIND, "")
}

/// Mounts `source` on `target`, making `target` as a directory when it is missing.
pub fn mount(source: &str, target: &str, kind: &str, flags: libc::c_ulong, data: &str) -> io::Result<()> {
    if !Path::new(target).exists() {
        std::fs::create_dir_all(target)?;
    }
    let (source, target, kind, data) =
        (CString::new(source)?, CString::new(target)?, CString::new(kind)?, CString::new(data)?);
    let kind = if kind.is_empty() { std::ptr::null() } else { kind.as_ptr() };
    let data = if data.is_empty() { std::ptr::null() } else { data.as_ptr().cast() };
    check(unsafe { libc::mount(source.as_ptr(), target.as_ptr(), kind, flags, data) })
}

pub fn check(result: libc::c_int) -> io::Result<()> {
    if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Listens on the protocol's port and handles each connection on its own thread.
fn serve() -> io::Result<()> {
    let listener = listen(kulube_protocol::PORT)?;
    loop {
        let fd = unsafe { libc::accept4(listener, std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let stream = unsafe { File::from_raw_fd(fd) };
        std::thread::spawn(move || {
            if let Err(e) = crate::exec::handle(stream) {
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
    if unsafe { libc::bind(fd, (&raw const addr).cast(), len) } != 0 || unsafe { libc::listen(fd, 16) } != 0 {
        let e = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e);
    }
    Ok(fd)
}
