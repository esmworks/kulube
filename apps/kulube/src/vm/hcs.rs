//! One Linux virtual machine through the Windows Host Compute Service, the hypervisor service WSL 2 and Windows
//! containers use, present on every edition with the Virtual Machine Platform feature. The machine boots its kernel
//! directly (no firmware), its disks are VHDX files on a SCSI controller, its console is a serial port the service
//! connects to a named pipe, and its agent is reached over a Hyper-V socket, which Linux sees as vsock.

use super::Spec;
use super::hns::{Endpoint, take};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::Read;
use std::net::{Shutdown, TcpStream};
use std::os::windows::io::FromRawSocket;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, Once};
use std::time::Duration;
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Networking::WinSock::{
    SOCK_STREAM, SOCKADDR, WSADATA, WSAGetLastError, WSAStartup, closesocket, connect, setsockopt, socket,
};
use windows::Win32::System::HostComputeSystem::{
    HCS_OPERATION, HCS_SYSTEM, HcsCloseComputeSystem, HcsCloseOperation, HcsCreateComputeSystem, HcsCreateOperation,
    HcsEnumerateComputeSystems, HcsGetComputeSystemProperties, HcsModifyComputeSystem, HcsStartComputeSystem,
    HcsTerminateComputeSystem, HcsWaitForOperationResult,
};
use windows::core::{GUID, HSTRING, PWSTR};

/// What the kernel needs to know of this host: its console is the first serial port, which the service connects to the
/// machine's pipe; and its vsock is the Hyper-V one. Linux takes one vsock transport for talking to its host, the first
/// that registers, and the virtio one, there for KVM hosts, registers first unless it is kept from starting.
pub const BOOT_ARGS: &str =
    "console=ttyS0,115200 8250_core.nr_uarts=1 8250_core.skip_txen_test=1 initcall_blacklist=virtio_vsock_init";

/// A connection to a port of the guest. A Hyper-V socket is a Windows socket like a TCP one, so the standard library's
/// stream reads, writes, copies and shuts it down.
pub type Stream = TcpStream;

/// The disk at `index` as the agent finds it: by its unit on the SCSI controller, since the kernel names SCSI disks in
/// the order it finds them.
pub fn disk_name(index: usize) -> String {
    format!("lun:{index}")
}

/// The device of a machine's only disk.
pub fn sole_disk() -> &'static str {
    "/dev/sda"
}

/// Says that nothing more will be sent, while what the other end sends can still be read.
pub fn close_write(stream: &Stream) {
    let _ = stream.shutdown(Shutdown::Write);
}

/// `AF_HYPERV` and `HV_PROTOCOL_RAW` from `hvsocket.h`.
const AF_HYPERV: u16 = 34;
const HV_PROTOCOL_RAW: i32 = 1;
/// `HVSOCKET_CONNECT_TIMEOUT`: how long a connection waits for the guest, in milliseconds.
const HVSOCKET_CONNECT_TIMEOUT: i32 = 1;
const CONNECT_WAIT_MS: u32 = 2000;

/// `SOCKADDR_HV`: a socket of a virtual machine, named by the machine and a service. A vsock port is the service
/// `PORT-facb-11e6-bd58-64006a7986d3`.
#[repr(C)]
struct SockaddrHv {
    family: u16,
    reserved: u16,
    vm_id: GUID,
    service_id: GUID,
}

fn vsock_service(port: u32) -> GUID {
    GUID::from_values(port, 0xfacb, 0x11e6, [0xbd, 0x58, 0x64, 0x00, 0x6a, 0x79, 0x86, 0xd3])
}

/// How long the service has for one operation.
const OPERATION: Duration = Duration::from_secs(60);

/// A compute system's handle. The service's calls on it may come from any thread.
struct System(HCS_SYSTEM);
unsafe impl Send for System {}
unsafe impl Sync for System {}

pub struct Machine {
    system: System,
    id: String,
    pipe: String,
    runtime_id: Mutex<Option<GUID>>,
    memory_bytes: u64,
    stopped: AtomicBool,
    reports_free_pages: bool,
    _endpoint: Option<Endpoint>,
}

/// The service's own refusal of a user who may not run machines.
const HCS_E_ACCESS_DENIED: u32 = 0x8037_011b;

/// Whether machines are made to run machines of their own, as `KULUBE_NESTED=1` asks.
fn nested() -> bool {
    std::env::var_os("KULUBE_NESTED").is_some_and(|v| v == "1")
}

impl Machine {
    /// Whether the service answers, and why not when it does not: it is there when the Virtual Machine Platform
    /// feature is on, and it answers only administrators.
    pub fn check() -> Result<()> {
        match call(|op| unsafe { HcsEnumerateComputeSystems(&HSTRING::from("{}"), op) }) {
            Ok(_) => Ok(()),
            Err(why)
                if [E_ACCESSDENIED.0 as u32, HCS_E_ACCESS_DENIED]
                    .iter()
                    .any(|c| why.contains(&format!("{c:#010x}"))) =>
            {
                bail!(
                    "Windows runs virtual machines only for administrators and the Hyper-V Administrators group: run \
                     kulube as an administrator, or add the user to that group"
                )
            }
            Err(why) => bail!(
                "this computer cannot run virtual machines: turn on the Virtual Machine Platform feature \
                 (Enable-WindowsOptionalFeature -Online -FeatureName VirtualMachinePlatform) and restart ({why})"
            ),
        }
    }

    /// Makes the machine; it is not started.
    pub fn new(spec: &Spec) -> Result<Machine> {
        if !spec.kernel.is_file() {
            bail!("no kernel at {}", spec.kernel.display());
        }
        grant_machines_access()?;
        // Hyper-V gives memory in 2 MB pages and refuses a size that is not a whole number of them.
        let memory_mb = spec.memory_mb.next_multiple_of(2);
        let id = format!("kulube-{}", random_hex(8)?);
        let pipe = format!(r"\\.\pipe\{id}-console");
        // The network service gives each card an address from its own pool, so the address the machine asked for is
        // not used; its IP may change between starts.
        let _ = spec.mac;
        let endpoint = if spec.network { Some(Endpoint::create()?) } else { None };
        let command_line = match &endpoint {
            Some(endpoint) => spec.command_line.replace("ip=dhcp", &endpoint.kernel_setting()),
            None => spec.command_line.replace("ip=dhcp", ""),
        };
        let mut attachments = serde_json::Map::new();
        for (unit, disk) in spec.disks.iter().enumerate() {
            attachments.insert(
                unit.to_string(),
                json!({ "Type": "VirtualDisk", "Path": absolute(disk.path)?, "ReadOnly": disk.read_only }),
            );
        }
        let mut devices = json!({
            "Scsi": { "0": { "Attachments": attachments } },
            "ComPorts": { "0": { "NamedPipe": pipe } },
            "HvSocket": { "HvSocketConfig": {
                "DefaultBindSecurityDescriptor": "D:P(A;;FA;;;SY)(A;;FA;;;BA)",
                "DefaultConnectSecurityDescriptor": "D:P(A;;FA;;;SY)(A;;FA;;;BA)",
            } },
        });
        if let Some(endpoint) = &endpoint
            && let Some(fields) = devices.as_object_mut()
        {
            fields.insert(
                "NetworkAdapters".to_string(),
                json!({ endpoint.id(): { "EndpointId": endpoint.id(), "MacAddress": endpoint.mac } }),
            );
        }
        let mut document = json!({
            "Owner": "kulube",
            "SchemaVersion": { "Major": 2, "Minor": 1 },
            "ShouldTerminateOnLastHandleClosed": true,
            "VirtualMachine": {
                "StopOnReset": true,
                "Chipset": { "LinuxKernelDirect": {
                    "KernelFilePath": absolute(spec.kernel)?,
                    "InitRdPath": absolute(spec.initrd)?,
                    "KernelCmdLine": command_line,
                } },
                "ComputeTopology": {
                    "Memory": {
                        "SizeInMB": memory_mb,
                        "AllowOvercommit": true,
                        "EnableDeferredCommit": true,
                        "EnableHotHint": true,
                        "EnableColdDiscardHint": true,
                    },
                    "Processor": { "Count": spec.cpus },
                },
                "Devices": devices,
            },
        });
        // A machine that runs machines of its own (KULUBE_NESTED=1) gets the processor's virtualization extensions.
        // Hyper-V gives them only to a machine whose memory is all its own, so such a machine has no overcommit and
        // no hints.
        if nested()
            && let Some(topology) =
                document.pointer_mut("/VirtualMachine/ComputeTopology").and_then(Value::as_object_mut)
        {
            if let Some(processor) = topology.get_mut("Processor").and_then(Value::as_object_mut) {
                processor.insert("ExposeVirtualizationExtensions".to_string(), json!(true));
            }
            topology.insert("Memory".to_string(), json!({ "SizeInMB": memory_mb }));
        }
        // The hints let the guest hand the host the pages it frees (Linux reports them once the host offers the cold
        // discard hint); a Windows that does not know them refuses the whole document, and the machine is made without.
        let (system, reports_free_pages) = match create(&id, &document) {
            // A machine that runs machines keeps the balloon out: Hyper-V's balloon shrinks the memory Linux counts as
            // its own, and QEMU then cannot reserve the memory of a machine inside. The machines inside give back what
            // they free by themselves.
            Ok(system) if nested() => (system, true),
            Ok(system) => (system, true),
            Err(first) => {
                if let Some(memory) =
                    document.pointer_mut("/VirtualMachine/ComputeTopology/Memory").and_then(Value::as_object_mut)
                {
                    memory.remove("EnableHotHint");
                    memory.remove("EnableColdDiscardHint");
                }
                let system = create(&id, &document).map_err(|_| first)?;
                eprintln!(
                    "kulube: this Windows does not take the pages the guest frees by itself; the balloon does it"
                );
                (system, false)
            }
        };
        Ok(Machine {
            system,
            id,
            pipe,
            runtime_id: Mutex::new(None),
            memory_bytes: memory_mb * 1024 * 1024,
            stopped: AtomicBool::new(false),
            reports_free_pages,
            _endpoint: endpoint,
        })
    }

    /// Whether the guest hands the pages it frees to the host by itself (free page reporting). Hyper-V's balloon takes
    /// memory out of the guest, which cannot take it back when it runs short, so it is used only when this is not so.
    pub fn reports_free_pages(&self) -> bool {
        self.reports_free_pages
    }

    pub fn start(&self) -> Result<()> {
        call(|op| unsafe { HcsStartComputeSystem(self.system.0, op, &HSTRING::new()) })
            .map_err(|e| anyhow!("the machine did not start: {e}"))?;
        let properties = self.properties()?;
        let runtime = properties.get("RuntimeId").and_then(Value::as_str).context("the machine has no runtime id")?;
        *self.runtime_id.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(parse_guid(runtime)?);
        let pipe = self.pipe.clone();
        std::thread::spawn(move || copy_console(&pipe));
        Ok(())
    }

    /// Connects to `port` of the guest; fails when nothing listens there yet.
    pub fn connect(&self, port: u32) -> Result<Stream> {
        start_winsock();
        let vm_id = self
            .runtime_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .context("the machine is not started")?;
        let address = SockaddrHv { family: AF_HYPERV, reserved: 0, vm_id, service_id: vsock_service(port) };
        unsafe {
            let sock = socket(i32::from(AF_HYPERV), SOCK_STREAM, HV_PROTOCOL_RAW)
                .map_err(|e| anyhow!("no Hyper-V socket: {}", e.message()))?;
            let wait = CONNECT_WAIT_MS.to_ne_bytes();
            setsockopt(sock, HV_PROTOCOL_RAW, HVSOCKET_CONNECT_TIMEOUT, Some(&wait));
            let size = std::mem::size_of::<SockaddrHv>() as i32;
            if connect(sock, (&raw const address).cast::<SOCKADDR>(), size) != 0 {
                let error = WSAGetLastError();
                closesocket(sock);
                bail!("the guest's port {port} did not answer ({})", error.0);
            }
            Ok(TcpStream::from_raw_socket(sock.0 as u64))
        }
    }

    /// The memory the machine was made with.
    pub fn memory_bytes(&self) -> u64 {
        self.memory_bytes
    }

    /// Taking a running machine off the internet is not done on Windows yet: refused, so that a machine meant to be
    /// offline does not start online. Its card is always joined, so being asked for the internet is already done.
    pub fn set_internet(&self, on: bool) -> Result<()> {
        if on {
            return Ok(());
        }
        bail!("switching a machine's internet off is not supported on Windows yet")
    }

    /// Asks the guest, through its memory balloon, to keep only `bytes` of its memory; the pages it hands over go back
    /// to the host. Setting it to `memory_bytes` gives them all back to the guest.
    pub fn set_balloon_target(&self, bytes: u64) -> Result<()> {
        let request = json!({
            "ResourcePath": "VirtualMachine/ComputeTopology/Memory/SizeInMB",
            "RequestType": "Update",
            "Settings": bytes >> 20,
        });
        call(|op| unsafe { HcsModifyComputeSystem(self.system.0, op, &HSTRING::from(request.to_string()), None) })
            .map(|_| ())
            .map_err(|e| anyhow!("the machine's memory was not changed: {e}"))
    }

    /// Whether the machine is still on: not stopped by itself (its system powered off) or by an error.
    pub fn running(&self) -> bool {
        if self.stopped.load(Ordering::SeqCst) {
            return false;
        }
        let on = self.properties().is_ok_and(|p| p.get("State").and_then(Value::as_str) == Some("Running"));
        if !on {
            self.stopped.store(true, Ordering::SeqCst);
        }
        on
    }

    /// Stops the machine at once, as pulling its power would.
    pub fn stop(&self) -> Result<()> {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        match call(|op| unsafe { HcsTerminateComputeSystem(self.system.0, op, &HSTRING::new()) }) {
            Ok(_) => Ok(()),
            Err(_) if !self.properties().is_ok_and(|p| p.get("State").and_then(Value::as_str) == Some("Running")) => {
                Ok(())
            }
            Err(e) => Err(anyhow!("the machine {} did not stop: {e}", self.id)),
        }
    }

    fn properties(&self) -> Result<Value> {
        let text = call(|op| unsafe {
            HcsGetComputeSystemProperties(self.system.0, op, &HSTRING::from(r#"{"PropertyTypes":[]}"#))
        })
        .map_err(|e| anyhow!("the machine's state was not read: {e}"))?;
        serde_json::from_str(&text).context("the machine's state is not readable")
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        unsafe { HcsCloseComputeSystem(self.system.0) };
    }
}

fn create(id: &str, document: &Value) -> Result<System> {
    let op = Operation::new();
    let system =
        unsafe { HcsCreateComputeSystem(&HSTRING::from(id), &HSTRING::from(document.to_string()), op.0, None) };
    let waited = op.wait();
    match (system, waited) {
        (Ok(system), Ok(_)) => Ok(System(system)),
        (Ok(system), Err(e)) => {
            unsafe { HcsCloseComputeSystem(system) };
            Err(anyhow!("the machine was not made: {e}"))
        }
        (Err(e), waited) => Err(anyhow!("the machine was not made: {} {}", told(&e), waited.err().unwrap_or_default())),
    }
}

struct Operation(HCS_OPERATION);

impl Operation {
    fn new() -> Operation {
        Operation(unsafe { HcsCreateOperation(None, None) })
    }

    /// Waits for the operation and gives its result document, or the error the service described.
    fn wait(&self) -> std::result::Result<String, String> {
        let mut document = PWSTR::null();
        let waited = unsafe { HcsWaitForOperationResult(self.0, OPERATION.as_millis() as u32, Some(&mut document)) };
        let text = take(document);
        match waited {
            Ok(()) => Ok(text),
            Err(e) => Err(described(&e, &text)),
        }
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        unsafe { HcsCloseOperation(self.0) };
    }
}

/// Runs one asynchronous call of the service and waits for its result document.
fn call(start: impl FnOnce(HCS_OPERATION) -> windows::core::Result<()>) -> std::result::Result<String, String> {
    let op = Operation::new();
    if let Err(e) = start(op.0) {
        let waited = op.wait().err().unwrap_or_default();
        return Err(format!("{} {waited}", told(&e)).trim().to_string());
    }
    op.wait()
}

/// The service's error, with the message of its result document when it gave one.
fn described(error: &windows::core::Error, document: &str) -> String {
    let detail = serde_json::from_str::<Value>(document)
        .ok()
        .and_then(|d| {
            d.get("ErrorMessage").and_then(Value::as_str).or(d.get("Error").and_then(Value::as_str)).map(str::to_string)
        })
        .unwrap_or_else(|| document.to_string());
    format!("{} {detail}", told(error)).trim().to_string()
}

/// An error's message with its code: the service leaves the message empty for some of its errors.
pub(super) fn told(error: &windows::core::Error) -> String {
    format!("{} ({:#010x})", error.message().trim(), error.code().0 as u32)
}

/// Copies the machine's console to this process's error output, which is the machine's log.
fn copy_console(pipe: &str) {
    for _ in 0..100 {
        if let Ok(mut console) = std::fs::File::open(pipe) {
            let mut buf = [0u8; 4096];
            loop {
                match console.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        if let Some(read) = buf.get(..n) {
                            let _ = std::io::Write::write_all(&mut std::io::stderr(), read);
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The service's worker process opens a machine's disks as the machine's own account, a member of the "Virtual
/// Machines" group (`S-1-5-83-0`). kulube's home gives that group access once, inherited by every file made in it.
fn grant_machines_access() -> Result<()> {
    let home = crate::paths::home();
    let marker = home.join(".machines-access");
    if marker.is_file() {
        return Ok(());
    }
    std::fs::create_dir_all(&home)?;
    let output = std::process::Command::new("icacls")
        .arg(&home)
        .args(["/grant", "*S-1-5-83-0:(OI)(CI)M", "/Q"])
        .output()
        .context("icacls could not be run")?;
    if !output.status.success() {
        bail!(
            "virtual machines could not be given access to {}: {}",
            home.display(),
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }
    std::fs::write(marker, b"")?;
    Ok(())
}

fn absolute(path: &Path) -> Result<String> {
    Ok(std::path::absolute(path)?.to_string_lossy().into_owned())
}

fn parse_guid(text: &str) -> Result<GUID> {
    let hex: String = text.chars().filter(char::is_ascii_hexdigit).collect();
    let value = u128::from_str_radix(&hex, 16).with_context(|| format!("{text} is not a GUID"))?;
    if hex.len() != 32 {
        bail!("{text} is not a GUID");
    }
    Ok(GUID::from_u128(value))
}

fn random_hex(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| anyhow!("the system gave no random bytes: {e}"))?;
    Ok(crate::oci::hex(&buf))
}

fn start_winsock() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let mut data = WSADATA::default();
        unsafe { WSAStartup(0x0202, &mut data) };
    });
}
