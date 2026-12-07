//! PID 1's own work: the mounts, the switch to the machine's disk, and listening for the host.

use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::FromRawFd;
use std::path::Path;
use std::sync::Mutex;

/// What the host says about the machine on the kernel's command line.
struct Options {
    shm: String,
    hostname: Option<String>,
    /// Disks to mount in the machine: the device and the folder, such as `/dev/vdb` and `/root`.
    volumes: Vec<(String, String)>,
}

/// The folders volumes are mounted on, made read-only last at shutdown.
static VOLUMES: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub fn volumes() -> Vec<String> {
    VOLUMES.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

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
    let options = Options {
        shm: param("kulube.shm").unwrap_or_else(|| "512m".into()),
        hostname: param("kulube.hostname"),
        volumes: param("kulube.volumes")
            .map(|v| {
                v.split(',').filter_map(|p| p.split_once(":/")).map(|(d, p)| (d.to_string(), format!("/{p}"))).collect()
            })
            .unwrap_or_default(),
    };
    if let Some(name) = &options.hostname
        && unsafe { libc::sethostname(name.as_ptr().cast(), name.len()) } != 0
    {
        eprintln!("kulube-agent: the host name is not set: {}", io::Error::last_os_error());
    }
    if let Some(count) = param("kulube.disks").and_then(|n| n.parse().ok()) {
        wait_for_disks(count);
    }
    if let Some(device) = param("kulube.root")
        && let Err(e) = resolve(&device).and_then(|device| switch_root(&device, &options))
    {
        eprintln!("kulube-agent: {device} could not become the root: {e}");
    }
    raise_open_files();
    crate::reaper::start();
    crate::trim::start();
    crate::dhcp::start();
    println!("kulube-agent: ready as pid {}", std::process::id());
    loop {
        if let Err(e) = serve() {
            eprintln!("kulube-agent: vsock: {e}");
        }
        // PID 1 must never return, or the kernel panics: wait and listen again.
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// How long the disks have to appear. Virtio disks are there when the kernel starts this program; disks on a Hyper-V
/// SCSI controller are found by the kernel a little later, while it already runs.
const DISKS_APPEAR: std::time::Duration = std::time::Duration::from_secs(30);

/// The block devices that are disks of the machine: virtio (`vda`) or SCSI (`sda`).
fn disks() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/sys/block") else { return Vec::new() };
    entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("vd") || name.starts_with("sd"))
        .collect()
}

/// Waits until the machine has `count` disks, so that the host's processes find every disk it attached.
fn wait_for_disks(count: usize) {
    let began = std::time::Instant::now();
    while disks().len() < count {
        if began.elapsed() > DISKS_APPEAR {
            eprintln!("kulube-agent: {} of {count} disks appeared", disks().len());
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The device file of a disk the host names: a path as it is, or `lun:N`, the disk on SCSI logical unit N. SCSI disks
/// are named in the order the kernel finds them, which is not the order they were attached in, so the host names
/// them by unit.
pub fn resolve(name: &str) -> io::Result<String> {
    let Some(unit) = name.strip_prefix("lun:") else { return Ok(name.to_string()) };
    let began = std::time::Instant::now();
    loop {
        for disk in disks() {
            let address = std::fs::read_link(format!("/sys/block/{disk}/device")).ok();
            let lun = address.as_ref().and_then(|a| a.file_name()?.to_str()?.rsplit(':').next().map(str::to_string));
            if lun.as_deref() == Some(unit) {
                return Ok(format!("/dev/{disk}"));
            }
        }
        if began.elapsed() > DISKS_APPEAR {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("no disk on {name}")));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Mounts `device` (ext4) as the new root with what programs expect under it, and moves into it. The ramdisk stays
/// underneath, out of reach; it only holds this program.
fn switch_root(device: &str, options: &Options) -> io::Result<()> {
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
    let shm = format!("mode=1777,size={}", options.shm);
    mount("shm", &under("/dev/shm"), "tmpfs", libc::MS_NOSUID | libc::MS_NODEV, &shm)?;
    if mount("cgroup2", &under("/sys/fs/cgroup"), "cgroup2", 0, "").is_err() {
        eprintln!("kulube-agent: no cgroup2");
    }
    for (index, (disk, folder)) in options.volumes.iter().enumerate() {
        if let Err(e) = volume(new, index, disk, folder) {
            eprintln!("kulube-agent: {disk} not mounted on {folder}: {e}");
        }
    }
    machine_files(new, options)?;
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

/// Mounts a volume on `folder` of the new root. A volume that is still empty first gets what the image has in that
/// folder, as a container's named volume does, so a home folder keeps the image's settings.
fn volume(new: &str, index: usize, disk: &str, folder: &str) -> io::Result<()> {
    let staging = format!("/kulube-volumes/{index}");
    mount(&resolve(disk)?, &staging, "ext4", 0, "noinit_itable")?;
    let target = format!("{new}{folder}");
    std::fs::create_dir_all(&target)?;
    let empty = std::fs::read_dir(&staging)?.filter_map(|e| e.ok()).all(|e| e.file_name() == "lost+found");
    if empty {
        copy_tree(Path::new(&target), Path::new(&staging))?;
    }
    mount(&staging, &target, "", libc::MS_MOVE, "")?;
    VOLUMES.lock().unwrap_or_else(|p| p.into_inner()).push(folder.to_string());
    Ok(())
}

/// Copies a folder's contents with their owners and modes; device files and pipes are left out.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let meta = std::fs::symlink_metadata(entry.path())?;
        let dest = to.join(entry.file_name());
        let kind = meta.file_type();
        if kind.is_dir() {
            std::fs::create_dir_all(&dest)?;
            copy_tree(&entry.path(), &dest)?;
        } else if kind.is_symlink() {
            symlink(std::fs::read_link(entry.path())?, &dest)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &dest)?;
        } else {
            continue;
        }
        let path = CString::new(dest.as_os_str().as_encoded_bytes())?;
        unsafe { libc::lchown(path.as_ptr(), meta.uid(), meta.gid()) };
        if !kind.is_symlink() {
            std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(meta.mode() & 0o7777))?;
        }
    }
    let root = std::fs::metadata(from)?;
    let path = CString::new(to.as_os_str().as_encoded_bytes())?;
    unsafe { libc::chown(path.as_ptr(), root.uid(), root.gid()) };
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(root.mode() & 0o7777))
}

/// The machine's own `/etc/resolv.conf`, `/etc/hosts` and `/etc/hostname`, laid over the image's from a small memory
/// file system, as a container gets them, so that what the machine writes never reaches the image. The name servers
/// are those the kernel learned with DHCP.
fn machine_files(new: &str, options: &Options) -> io::Result<()> {
    mount("kulube", "/kulube", "tmpfs", 0, "size=1m")?;
    let pnp = std::fs::read_to_string("/proc/net/pnp").unwrap_or_default();
    let servers: String = pnp.lines().filter(|l| l.starts_with("nameserver")).map(|l| format!("{l}\n")).collect();
    let name = options.hostname.clone().unwrap_or_else(|| "localhost".into());
    let hosts = format!("127.0.0.1\tlocalhost\n::1\tlocalhost ip6-localhost ip6-loopback\n127.0.1.1\t{name}\n");
    let mut files = vec![("hosts", hosts), ("hostname", format!("{name}\n"))];
    if !servers.is_empty() {
        files.push(("resolv.conf", servers));
    }
    for (file, text) in files {
        let source = format!("/kulube/{file}");
        std::fs::write(&source, text)?;
        let target = format!("{new}/etc/{file}");
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_symlink() => continue,
            Ok(_) => {}
            Err(_) => drop(File::create(&target)?),
        }
        mount(&source, &target, "", libc::MS_BIND, "")?;
    }
    Ok(())
}

/// How many open files a process may raise its own limit to. Servers such as redis and databases raise it to what they
/// need, which the kernel's ceiling of 4096 does not allow; the limit itself stays at the usual 1024, since programs
/// that close every descriptor up to it would slow down with a high one.
const OPEN_FILES_CEILING: libc::rlim_t = 1_048_576;
const OPEN_FILES: libc::rlim_t = 1024;

/// Raises the ceiling of the open files limit for the agent, which every process of the machine inherits.
fn raise_open_files() {
    let limit = libc::rlimit { rlim_cur: OPEN_FILES, rlim_max: OPEN_FILES_CEILING };
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
        eprintln!("kulube-agent: the open files limit is not raised: {}", io::Error::last_os_error());
    }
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
