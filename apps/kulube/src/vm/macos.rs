//! One Linux virtual machine through the macOS Virtualization framework. The framework requires every call on a
//! machine, and delivers every completion, on the serial queue the machine was made with; this module is the only place
//! that talks to it, and it does so only from that queue.

use super::Spec;
use anyhow::{Context, Result, anyhow, bail};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::AllocAnyThread;
use objc2::rc::Retained;
use objc2_foundation::{NSArray, NSError, NSFileHandle, NSString, NSURL};
use objc2_virtualization::{
    VZDiskImageStorageDeviceAttachment, VZEntropyDeviceConfiguration, VZFileHandleSerialPortAttachment,
    VZGenericPlatformConfiguration, VZLinuxBootLoader, VZMACAddress, VZMemoryBalloonDeviceConfiguration,
    VZNATNetworkDeviceAttachment, VZNetworkDeviceConfiguration, VZSerialPortConfiguration, VZSocketDeviceConfiguration,
    VZStorageDeviceConfiguration, VZVirtioBlockDeviceConfiguration, VZVirtioConsoleDeviceSerialPortConfiguration,
    VZVirtioEntropyDeviceConfiguration, VZVirtioNetworkDeviceConfiguration, VZVirtioSocketConnection,
    VZVirtioSocketDevice, VZVirtioSocketDeviceConfiguration, VZVirtioTraditionalMemoryBalloonDevice,
    VZVirtioTraditionalMemoryBalloonDeviceConfiguration, VZVirtualMachine, VZVirtualMachineConfiguration,
    VZVirtualMachineState,
};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::sync::mpsc;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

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

/// A value that is only touched on the machine's queue. The framework's objects are not `Send`; the queue is what
/// makes using them from there safe.
struct OnQueue<T>(T);
unsafe impl<T> Send for OnQueue<T> {}
unsafe impl<T> Sync for OnQueue<T> {}

impl<T> OnQueue<T> {
    /// The value, borrowed through the wrapper so that a closure takes the wrapper rather than the bare field.
    fn get(&self) -> &T {
        &self.0
    }
}

pub struct Machine {
    vm: Mutex<OnQueue<Retained<VZVirtualMachine>>>,
    queue: DispatchRetained<DispatchQueue>,
    memory_bytes: u64,
}

impl Machine {
    pub fn supported() -> bool {
        unsafe { VZVirtualMachine::isSupported() }
    }

    /// Whether this Mac can run machines, and why not when it cannot.
    pub fn check() -> Result<()> {
        if !Machine::supported() {
            bail!("this Mac cannot run virtual machines");
        }
        Ok(())
    }

    /// Makes the machine; it is not started.
    pub fn new(spec: &Spec) -> Result<Machine> {
        if !Machine::supported() {
            bail!("this Mac cannot run virtual machines");
        }
        let config = OnQueue(configuration(spec)?);
        let queue = DispatchQueue::new("kulube.machine", None);
        let made: Mutex<Option<OnQueue<Retained<VZVirtualMachine>>>> = Mutex::new(None);
        let on = queue.clone();
        queue.exec_sync(|| {
            let vm =
                unsafe { VZVirtualMachine::initWithConfiguration_queue(VZVirtualMachine::alloc(), config.get(), &on) };
            *made.lock().unwrap_or_else(PoisonError::into_inner) = Some(OnQueue(vm));
        });
        let vm = made.into_inner().unwrap_or_else(PoisonError::into_inner).context("the machine was not made")?;
        Ok(Machine { vm: Mutex::new(vm), queue, memory_bytes: spec.memory_mb * 1024 * 1024 })
    }

    pub fn start(&self) -> Result<()> {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let vm = &self.vm;
        self.queue.exec_sync(move || {
            let tx = tx.clone();
            let done = RcBlock::new(move |error: *mut NSError| {
                let _ = tx.send(described(error));
            });
            unsafe { vm.lock().unwrap_or_else(PoisonError::into_inner).0.startWithCompletionHandler(&done) };
        });
        rx.recv_timeout(Duration::from_secs(30))
            .context("the machine did not answer its start")?
            .map_err(|e| anyhow!("the machine did not start: {e}"))
    }

    /// Connects to `port` of the guest; fails at once when nothing listens there yet.
    pub fn connect(&self, port: u32) -> Result<Stream> {
        let (tx, rx) = mpsc::channel::<Result<Stream, String>>();
        let vm = &self.vm;
        self.queue.exec_sync(move || {
            let devices = unsafe { vm.lock().unwrap_or_else(PoisonError::into_inner).0.socketDevices() };
            let Some(device) = devices.firstObject() else {
                let _ = tx.send(Err("the machine has no socket device".into()));
                return;
            };
            let Ok(device) = device.downcast::<VZVirtioSocketDevice>() else {
                let _ = tx.send(Err("the socket device is not virtio".into()));
                return;
            };
            let tx = tx.clone();
            let done = RcBlock::new(move |connection: *mut VZVirtioSocketConnection, error: *mut NSError| {
                let sent = match unsafe { connection.as_ref() } {
                    Some(connection) if error.is_null() => {
                        // The connection closes its own descriptor when it goes; keep a copy of our own.
                        let fd = unsafe { libc::dup(connection.fileDescriptor()) };
                        if fd < 0 {
                            Err(std::io::Error::last_os_error().to_string())
                        } else {
                            Ok(unsafe { File::from_raw_fd(fd) })
                        }
                    }
                    _ => Err(described(error).err().unwrap_or_else(|| "no connection".into())),
                };
                let _ = tx.send(sent);
            });
            unsafe { device.connectToPort_completionHandler(port, &done) };
        });
        rx.recv_timeout(Duration::from_secs(10))
            .context("the machine did not answer the connection")?
            .map_err(|e| anyhow!("{e}"))
    }

    /// Whether the guest hands the pages it frees to the Mac by itself; the framework's balloon is the only way.
    pub fn reports_free_pages(&self) -> bool {
        false
    }

    /// The memory the machine was made with.
    pub fn memory_bytes(&self) -> u64 {
        self.memory_bytes
    }

    /// Asks the guest, through its memory balloon, to keep only `bytes` of its memory; the pages it hands over go back
    /// to the Mac. Setting it to `memory_bytes` gives them all back to the guest.
    pub fn set_balloon_target(&self, bytes: u64) -> Result<()> {
        let set: Mutex<Result<(), String>> = Mutex::new(Ok(()));
        let vm = &self.vm;
        self.queue.exec_sync(|| {
            let devices = unsafe { vm.lock().unwrap_or_else(PoisonError::into_inner).0.memoryBalloonDevices() };
            let balloon = devices.firstObject().map(|d| d.downcast::<VZVirtioTraditionalMemoryBalloonDevice>());
            *set.lock().unwrap_or_else(PoisonError::into_inner) = match balloon {
                Some(Ok(balloon)) => {
                    unsafe { balloon.setTargetVirtualMachineMemorySize(bytes) };
                    Ok(())
                }
                _ => Err("the machine has no memory balloon".into()),
            };
        });
        set.into_inner().unwrap_or_else(PoisonError::into_inner).map_err(|e| anyhow!("{e}"))
    }

    /// Whether the machine is still on: not stopped by itself (its system powered off) or by an error.
    pub fn running(&self) -> bool {
        let state: Mutex<Option<VZVirtualMachineState>> = Mutex::new(None);
        let vm = &self.vm;
        self.queue.exec_sync(|| {
            *state.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(unsafe { vm.lock().unwrap_or_else(PoisonError::into_inner).0.state() });
        });
        let state = state.into_inner().unwrap_or_else(PoisonError::into_inner);
        !matches!(state, Some(VZVirtualMachineState::Stopped) | Some(VZVirtualMachineState::Error))
    }

    /// Joins the network card to the host's NAT or takes it off, while the machine runs. The host holds the card, so
    /// nothing the guest does reaches the internet while it is off; its address stays, and works again once it is on.
    pub fn set_internet(&self, on: bool) -> Result<()> {
        let done: Mutex<Result<(), String>> = Mutex::new(Ok(()));
        let vm = &self.vm;
        self.queue.exec_sync(|| {
            let devices = unsafe { vm.lock().unwrap_or_else(PoisonError::into_inner).0.networkDevices() };
            let Some(card) = devices.firstObject() else {
                *done.lock().unwrap_or_else(PoisonError::into_inner) = Err("the machine has no network card".into());
                return;
            };
            unsafe {
                if on {
                    card.setAttachment(Some(&VZNATNetworkDeviceAttachment::new()));
                } else {
                    card.setAttachment(None);
                }
            }
        });
        done.into_inner().unwrap_or_else(PoisonError::into_inner).map_err(|e| anyhow!("{e}"))
    }

    /// Stops the machine at once, as pulling its power would.
    pub fn stop(&self) -> Result<()> {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let vm = &self.vm;
        self.queue.exec_sync(move || {
            let tx = tx.clone();
            let done = RcBlock::new(move |error: *mut NSError| {
                let _ = tx.send(described(error));
            });
            unsafe { vm.lock().unwrap_or_else(PoisonError::into_inner).0.stopWithCompletionHandler(&done) };
        });
        rx.recv_timeout(Duration::from_secs(30))
            .context("the machine did not answer its stop")?
            .map_err(|e| anyhow!("the machine did not stop: {e}"))
    }
}

fn configuration(spec: &Spec) -> Result<Retained<VZVirtualMachineConfiguration>> {
    let url = |p: &Path| NSURL::from_file_path(p).with_context(|| format!("{} is not a file path", p.display()));
    if !spec.kernel.is_file() {
        bail!("no kernel at {}", spec.kernel.display());
    }
    unsafe {
        let boot = VZLinuxBootLoader::initWithKernelURL(VZLinuxBootLoader::alloc(), &*url(spec.kernel)?);
        boot.setInitialRamdiskURL(Some(&*url(spec.initrd)?));
        boot.setCommandLine(&NSString::from_str(spec.command_line));

        let config = VZVirtualMachineConfiguration::new();
        config.setBootLoader(Some(&boot));
        config.setPlatform(&VZGenericPlatformConfiguration::new());
        config.setCPUCount(spec.cpus);
        config.setMemorySize(spec.memory_mb * 1024 * 1024);

        let console = VZVirtioConsoleDeviceSerialPortConfiguration::new();
        let out = VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
            VZFileHandleSerialPortAttachment::alloc(),
            None,
            Some(&NSFileHandle::fileHandleWithStandardError()),
        );
        console.setAttachment(Some(&out));
        let console: &VZSerialPortConfiguration = &console;
        config.setSerialPorts(&NSArray::from_slice(&[console]));

        let socket = VZVirtioSocketDeviceConfiguration::new();
        let socket: &VZSocketDeviceConfiguration = &socket;
        config.setSocketDevices(&NSArray::from_slice(&[socket]));

        let entropy = VZVirtioEntropyDeviceConfiguration::new();
        let entropy: &VZEntropyDeviceConfiguration = &entropy;
        config.setEntropyDevices(&NSArray::from_slice(&[entropy]));

        let balloon = VZVirtioTraditionalMemoryBalloonDeviceConfiguration::new();
        let balloon: &VZMemoryBalloonDeviceConfiguration = &balloon;
        config.setMemoryBalloonDevices(&NSArray::from_slice(&[balloon]));

        let mut storage: Vec<Retained<VZStorageDeviceConfiguration>> = Vec::new();
        for disk in spec.disks {
            let attachment = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_error(
                VZDiskImageStorageDeviceAttachment::alloc(),
                &*url(disk.path)?,
                disk.read_only,
            )
            .map_err(|e| anyhow!("{} cannot be attached: {}", disk.path.display(), e.localizedDescription()))?;
            let block = VZVirtioBlockDeviceConfiguration::initWithAttachment(
                VZVirtioBlockDeviceConfiguration::alloc(),
                &attachment,
            );
            storage.push(Retained::into_super(block));
        }
        let storage: Vec<&VZStorageDeviceConfiguration> = storage.iter().map(|d| &**d).collect();
        config.setStorageDevices(&NSArray::from_slice(&storage));

        if spec.network {
            let net = VZVirtioNetworkDeviceConfiguration::new();
            net.setAttachment(Some(&VZNATNetworkDeviceAttachment::new()));
            if let Some(mac) = spec.mac {
                let address = VZMACAddress::initWithString(VZMACAddress::alloc(), &NSString::from_str(mac))
                    .with_context(|| format!("{mac} is not a network card address"))?;
                net.setMACAddress(&address);
            }
            let net: &VZNetworkDeviceConfiguration = &net;
            config.setNetworkDevices(&NSArray::from_slice(&[net]));
        }

        config
            .validateWithError()
            .map_err(|e| anyhow!("the machine's settings are refused: {}", e.localizedDescription()))?;
        Ok(config)
    }
}

fn described(error: *mut NSError) -> Result<(), String> {
    match unsafe { error.as_ref() } {
        None => Ok(()),
        Some(e) => Err(e.localizedDescription().to_string()),
    }
}
