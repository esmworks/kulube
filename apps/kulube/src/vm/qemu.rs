//! One Linux virtual machine through QEMU on KVM. QEMU is the program Linux distributions ship for this, so kulube
//! starts one QEMU process per machine and talks to it over its machine protocol (QMP): the guest's console goes to this
//! process's error output, its disks are virtio disks, its network is QEMU's own NAT, and its agent is reached over
//! vsock through the kernel's vhost-vsock device.

use super::Spec;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the kernel needs to know of this host: its console is the machine's virtio console, which goes to this
/// process's error output.
pub const BOOT_ARGS: &str = "console=hvc0";

/// A connection to a port of the guest.
pub type Stream = File;

/// The device of the disk at `index` as the guest names it: virtio disks are named in the order they are attached.
pub fn disk_name(index: usize) -> String {
    format!("/dev/vd{}", (b'a' + index as u8) as char)
}

/// The device of a machine's only disk.
pub fn sole_disk() -> &'static str {
    "/dev/vda"
}

/// Says that nothing more will be sent, while what the other end sends can still be read.
pub fn close_write(stream: &Stream) {
    unsafe { libc::shutdown(stream.as_raw_fd(), libc::SHUT_WR) };
}

/// How long QEMU may take to set the machine up and answer on its machine protocol.
const READY: Duration = Duration::from_secs(30);
/// How many guest addresses (vsock context ids) are tried: another machine on this computer may hold the one picked.
const CID_TRIES: usize = 8;

#[cfg(target_arch = "x86_64")]
const PROGRAM: &str = "qemu-system-x86_64";
#[cfg(target_arch = "aarch64")]
const PROGRAM: &str = "qemu-system-aarch64";

#[cfg(target_arch = "x86_64")]
const BOARD: &str = "q35,accel=kvm";
#[cfg(target_arch = "aarch64")]
const BOARD: &str = "virt,accel=kvm,gic-version=host";

pub struct Machine {
    program: PathBuf,
    args: Vec<String>,
    qmp_path: PathBuf,
    running: Mutex<Option<Running>>,
    memory_bytes: u64,
}

struct Running {
    child: Child,
    cid: u32,
    qmp: Qmp,
}

impl Machine {
    /// Whether this computer can run machines, and what to do when it cannot.
    pub fn check() -> Result<()> {
        requirements().map(|_| ())
    }

    /// Makes the machine; it is not started.
    pub fn new(spec: &Spec) -> Result<Machine> {
        let program = requirements()?;
        let mut args: Vec<String> =
            ["-nodefaults", "-no-user-config", "-display", "none", "-no-reboot", "-machine", BOARD, "-cpu", "host"]
                .map(String::from)
                .to_vec();
        args.extend(["-smp".into(), spec.cpus.to_string(), "-m".into(), spec.memory_mb.to_string()]);
        args.extend(["-kernel".into(), option_path(spec.kernel), "-initrd".into(), option_path(spec.initrd)]);
        args.extend(["-append".into(), spec.command_line.into()]);
        args.extend(
            [
                "-chardev",
                "stdio,id=console,signal=off",
                "-device",
                "virtio-serial-pci",
                "-device",
                "virtconsole,chardev=console",
            ]
            .map(String::from),
        );
        for (index, disk) in spec.disks.iter().enumerate() {
            let read_only = if disk.read_only { ",readonly=on" } else { "" };
            args.extend([
                "-drive".into(),
                format!(
                    "if=none,id=disk{index},file={},format=raw,discard=unmap,detect-zeroes=unmap{read_only}",
                    option_path(disk.path)
                ),
                "-device".into(),
                format!("virtio-blk-pci,drive=disk{index}"),
            ]);
        }
        if spec.network {
            let mac = match spec.mac {
                Some(mac) => mac.to_string(),
                None => random_mac()?,
            };
            args.extend([
                "-netdev".into(),
                "user,id=net".into(),
                "-device".into(),
                format!("virtio-net-pci,netdev=net,mac={mac}"),
            ]);
        }
        // The guest reports the pages it frees and QEMU hands them back to Linux, so the machine's memory shrinks
        // without the balloon; the balloon gives way when the guest runs short.
        args.extend(
            [
                "-device",
                "virtio-balloon-pci,id=balloon,deflate-on-oom=on,free-page-reporting=on",
                "-device",
                "virtio-rng-pci",
            ]
            .map(String::from),
        );
        let qmp_path = std::env::temp_dir().join(format!("kulube-{}-{}.qmp", std::process::id(), random_u32()?));
        args.extend(["-qmp".into(), format!("unix:{},server=on,wait=off", option_path(&qmp_path))]);
        Ok(Machine { program, args, qmp_path, running: Mutex::new(None), memory_bytes: spec.memory_mb * 1024 * 1024 })
    }

    /// Starts QEMU and waits until it has set the machine up. Each machine on this computer needs its own vsock
    /// address; QEMU refuses one that is taken, and another is picked.
    pub fn start(&self) -> Result<()> {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if running.is_some() {
            bail!("the machine runs already");
        }
        let mut last = String::new();
        for _ in 0..CID_TRIES {
            let cid = random_cid()?;
            match self.launch(cid)? {
                Launched::Ready(child, qmp) => {
                    *running = Some(Running { child, cid, qmp });
                    return Ok(());
                }
                Launched::CidTaken(said) => last = said,
                Launched::Failed(said) => bail!("QEMU did not start the machine: {}", said.trim()),
            }
        }
        bail!("QEMU found no free vsock address: {}", last.trim())
    }

    fn launch(&self, cid: u32) -> Result<Launched> {
        let _ = std::fs::remove_file(&self.qmp_path);
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .args(["-device".to_string(), format!("vhost-vsock-pci,guest-cid={cid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::from(std::io::stderr()))
            .stderr(Stdio::piped());
        // QEMU ends with this process, however it ends. The signal follows the thread that started QEMU, and
        // machines are started on the main thread, which lives as long as the process.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().with_context(|| format!("{} could not start", self.program.display()))?;
        let said = Arc::new(Mutex::new(String::new()));
        let copier = {
            let said = said.clone();
            let Some(stderr) = child.stderr.take() else {
                let _ = child.kill();
                bail!("QEMU's error output was not piped");
            };
            std::thread::spawn(move || copy_errors(stderr, &said))
        };
        let started = Instant::now();
        loop {
            if let Some(status) = child.try_wait()? {
                let _ = copier.join();
                let said = std::mem::take(&mut *said.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                let said = if said.trim().is_empty() { format!("QEMU ended ({status})") } else { said };
                return Ok(if said.contains("guest cid") || said.contains("guest-cid") {
                    Launched::CidTaken(said)
                } else {
                    Launched::Failed(said)
                });
            }
            if let Ok(qmp) = Qmp::open(&self.qmp_path) {
                return Ok(Launched::Ready(child, qmp));
            }
            if started.elapsed() > READY {
                let _ = child.kill();
                let _ = child.wait();
                bail!("QEMU did not answer within {} s", READY.as_secs());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Connects to `port` of the guest; fails at once when nothing listens there yet.
    pub fn connect(&self, port: u32) -> Result<Stream> {
        let cid = self
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|r| r.cid)
            .context("the machine is not running")?;
        let fd = unsafe { libc::socket(libc::AF_VSOCK, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
        if fd < 0 {
            bail!("no vsock socket: {}", std::io::Error::last_os_error());
        }
        let stream = unsafe { File::from_raw_fd(fd) };
        let mut address: libc::sockaddr_vm = unsafe { std::mem::zeroed() };
        address.svm_family = libc::AF_VSOCK as libc::sa_family_t;
        address.svm_cid = cid;
        address.svm_port = port;
        let connected = unsafe {
            libc::connect(
                fd,
                &address as *const libc::sockaddr_vm as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_vm>() as libc::socklen_t,
            )
        };
        if connected != 0 {
            bail!("{}", std::io::Error::last_os_error());
        }
        Ok(stream)
    }

    /// Whether the guest hands the pages it frees to the host by itself: it does, through free page reporting.
    pub fn reports_free_pages(&self) -> bool {
        true
    }

    /// The memory the machine was made with.
    pub fn memory_bytes(&self) -> u64 {
        self.memory_bytes
    }

    /// Asks the guest, through its memory balloon, to keep only `bytes` of its memory. Setting it to `memory_bytes`
    /// gives it all back to the guest.
    pub fn set_balloon_target(&self, bytes: u64) -> Result<()> {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let running = running.as_mut().context("the machine is not running")?;
        running.qmp.execute("balloon", json!({ "value": bytes }))?;
        Ok(())
    }

    /// Brings the network card's link up or down, while the machine runs; QEMU holds the link, not the guest.
    pub fn set_internet(&self, on: bool) -> Result<()> {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        let running = running.as_mut().context("the machine is not running")?;
        running.qmp.execute("set_link", json!({ "name": "net", "up": on }))?;
        Ok(())
    }

    /// Whether the machine is still on: QEMU ends when the guest powers off.
    pub fn running(&self) -> bool {
        let mut running = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        running.as_mut().is_some_and(|r| matches!(r.child.try_wait(), Ok(None)))
    }

    /// Stops the machine at once, as pulling its power would.
    pub fn stop(&self) -> Result<()> {
        if let Some(mut running) = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            let _ = running.child.kill();
            running.child.wait().context("QEMU did not end")?;
        }
        Ok(())
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        let _ = self.stop();
        let _ = std::fs::remove_file(&self.qmp_path);
    }
}

enum Launched {
    Ready(Child, Qmp),
    CidTaken(String),
    Failed(String),
}

/// What keeps QEMU from running machines here, as something the person can act on; or the QEMU program to use.
fn requirements() -> Result<PathBuf> {
    let program = qemu_program().ok_or_else(|| {
        anyhow!(
            "QEMU is not installed: install qemu-system-x86 or qemu-system-arm (Debian, Ubuntu) or qemu-kvm (Fedora), \
             or name the program with KULUBE_QEMU"
        )
    })?;
    if !program.is_file() {
        bail!("there is no QEMU at {}", program.display());
    }
    open_device("/dev/kvm", "the processor's virtualization is off in the firmware, or the kvm module is not loaded")?;
    open_device("/dev/vhost-vsock", "load the vhost_vsock module: sudo modprobe vhost_vsock")?;
    Ok(program)
}

fn open_device(path: &str, missing: &str) -> Result<()> {
    match std::fs::OpenOptions::new().read(true).write(true).open(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!("there is no {path}: {missing}"),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => bail!(
            "{path} is not open to this user: add the user to the group that owns it (usually kvm: sudo usermod -aG \
             kvm $USER) and sign in again"
        ),
        Err(e) => bail!("{path} could not be opened: {e}"),
    }
}

/// The QEMU program: the one `KULUBE_QEMU` names, else the system emulator for this processor on `PATH`, else where
/// Fedora and RHEL keep theirs.
fn qemu_program() -> Option<PathBuf> {
    if let Some(given) = std::env::var_os("KULUBE_QEMU").filter(|g| !g.is_empty()) {
        return Some(PathBuf::from(given));
    }
    let on_path = std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|dir| dir.join(PROGRAM)).find(|p| p.is_file()));
    on_path.or_else(|| Some(PathBuf::from("/usr/libexec/qemu-kvm")).filter(|p| p.is_file()))
}

/// A path as one value of a QEMU option, where a comma would start the next one.
fn option_path(path: &Path) -> String {
    path.to_string_lossy().replace(',', ",,")
}

/// Copies QEMU's error output to this process's, which is the machine's log, and keeps it to tell why QEMU ended.
fn copy_errors(from: impl std::io::Read, said: &Mutex<String>) {
    let mut lines = BufReader::new(from);
    let mut line = String::new();
    while matches!(lines.read_line(&mut line), Ok(n) if n > 0) {
        eprint!("{line}");
        let mut said = said.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if said.len() < 64 * 1024 {
            said.push_str(&line);
        }
        line.clear();
    }
}

fn random_u32() -> Result<u32> {
    let mut bytes = [0u8; 4];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no random numbers: {e}"))?;
    Ok(u32::from_le_bytes(bytes))
}

/// A vsock address for a guest: 0 to 2 belong to the hypervisor and the host, and the last one means any.
fn random_cid() -> Result<u32> {
    Ok(3 + random_u32()? % (u32::MAX - 4))
}

/// A locally administered unicast card address.
fn random_mac() -> Result<String> {
    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes).map_err(|e| anyhow!("no random numbers: {e}"))?;
    bytes[0] = (bytes[0] & 0xfe) | 0x02;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":"))
}

/// A connection to QEMU's machine protocol: one JSON value per line each way, with events between the answers.
struct Qmp {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Qmp {
    /// Connects and leaves the protocol's greeting, which QEMU sends only once the machine is set up.
    fn open(path: &Path) -> Result<Qmp> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(READY))?;
        let writer = stream.try_clone()?;
        let mut qmp = Qmp { reader: BufReader::new(stream), writer };
        let greeting = qmp.read()?;
        if greeting.get("QMP").is_none() {
            bail!("QEMU did not greet: {greeting}");
        }
        qmp.execute("qmp_capabilities", json!({}))?;
        Ok(qmp)
    }

    fn read(&mut self) -> Result<Value> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            bail!("QEMU closed its machine protocol");
        }
        Ok(serde_json::from_str(&line)?)
    }

    fn execute(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let mut request = serde_json::to_vec(&json!({ "execute": command, "arguments": arguments }))?;
        request.push(b'\n');
        self.writer.write_all(&request)?;
        loop {
            let answer = self.read()?;
            if let Some(value) = answer.get("return") {
                return Ok(value.clone());
            }
            if let Some(error) = answer.get("error") {
                bail!("QEMU refused {command}: {}", error.get("desc").and_then(Value::as_str).unwrap_or("no reason"));
            }
        }
    }
}
