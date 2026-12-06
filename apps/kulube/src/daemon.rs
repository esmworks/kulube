//! The background process of one running machine (`kulube machine-process NAME`). It holds the virtual machine, which
//! lives only as long as the process that made it, starts the image's command in it, and answers on the machine's
//! socket: a process to run is passed through to the agent, byte for byte, and a stop shuts the machine down. It ends
//! when the machine stops, by a stop or by itself.

use crate::guest::Guest;
use crate::machines::{self, Config, Control};
use crate::{base, build, initramfs, paths, vm};
use anyhow::{Context, Result, anyhow, bail};
use kulube_protocol::{Exec, PORT, Request, write_request};
use std::fs::File;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How long a machine has to boot until its agent answers.
const BOOT: Duration = Duration::from_secs(60);
/// How long past its grace a stop waits for the guest before cutting the power.
const CUT_AFTER: Duration = Duration::from_secs(15);

pub fn run(name: &str) -> Result<()> {
    let config = machines::load(name)?.ok_or_else(|| anyhow!("no machine {name}"))?;
    let socket = machines::socket(&config);
    std::fs::create_dir_all(socket.parent().expect("sockets have a folder"))?;
    let _ = std::fs::remove_file(&socket);

    let initrd = machines::dir(name).join("initrd.cpio");
    initramfs::write_with_agent(&paths::agent()?, &initrd)?;
    let mut disk_paths = vec![machines::root_disk(name)];
    let mut mounts = Vec::new();
    for (index, (volume, folder)) in config.volumes.iter().enumerate() {
        let disk = machines::volume_disk(volume);
        if !disk.is_file() {
            build::clone(&base::blank_volume()?, &disk)?;
        }
        disk_paths.push(disk);
        mounts.push(format!("/dev/vd{}:{folder}", (b'b' + index as u8) as char));
    }
    let disks: Vec<vm::Disk> = disk_paths.iter().map(|path| vm::Disk { path, read_only: false }).collect();
    let mut command_line = format!(
        "console=hvc0 loglevel=4 kulube.root=/dev/vda kulube.shm={} kulube.hostname={}",
        config.shm, config.hostname
    );
    if config.network {
        command_line.push_str(" ip=dhcp");
    }
    if !mounts.is_empty() {
        command_line.push_str(&format!(" kulube.volumes={}", mounts.join(",")));
    }
    let kernel = paths::kernel()?;
    let mac = machines::mac(&config);
    let spec = vm::Spec {
        kernel: &kernel,
        initrd: &initrd,
        command_line: &command_line,
        memory_mb: config.memory_mb,
        cpus: config.cpus,
        disks: &disks,
        network: config.network,
        mac: Some(&mac),
    };
    let machine = Arc::new(vm::Machine::new(&spec)?);
    machine.start()?;
    let started = (|| -> Result<()> {
        let guest = Guest::wait(&machine, BOOT)?;
        let exec =
            Exec { argv: config.argv.clone(), env: config.env.clone(), cwd: config.workdir.clone(), stdin: false };
        let mut stream = guest.open(&Request::Start(exec))?;
        match kulube_protocol::read_frame(&mut stream)? {
            Some((kulube_protocol::frame::EXIT, _)) => Ok(()),
            Some((kulube_protocol::frame::FAILED, why)) => bail!("{}", String::from_utf8_lossy(&why)),
            _ => bail!("the agent did not answer the start"),
        }
    })();
    if let Err(e) = started {
        let _ = machine.stop();
        return Err(e.context("the machine could not start its process"));
    }

    let listener = UnixListener::bind(&socket).context("the machine's socket could not be made")?;
    crate::reclaim::spawn(machine.clone());
    let stopping = Arc::new(AtomicBool::new(false));
    {
        let machine = machine.clone();
        let socket = socket.clone();
        let stopping = stopping.clone();
        std::thread::spawn(move || {
            while machine.running() || stopping.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
            }
            eprintln!("kulube: the machine has stopped");
            let _ = std::fs::remove_file(&socket);
            std::process::exit(0);
        });
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let machine = machine.clone();
        let socket = socket.clone();
        let stopping = stopping.clone();
        let config = config.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve(stream, &machine, &config, &socket, &stopping) {
                eprintln!("kulube: a client: {e:#}");
            }
        });
    }
    Ok(())
}

fn serve(
    mut client: UnixStream,
    machine: &Arc<vm::Machine>,
    config: &Config,
    socket: &std::path::Path,
    stopping: &AtomicBool,
) -> Result<()> {
    let control = match machines::receive(&mut client) {
        Ok(control) => control,
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof) => {
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    match control {
        Control::Exec(exec) => {
            let mut agent = File::from(machine.connect(PORT)?);
            write_request(&mut agent, &Request::Exec(exec))?;
            relay(client, agent)
        }
        Control::Reclaim => {
            let answer = match crate::reclaim::round(machine) {
                Ok(Some(given)) => format!("gave {} MB back\n", given >> 20),
                Ok(None) => "too little free memory to give back\n".to_owned(),
                Err(e) => format!("memory was not given back: {e:#}\n"),
            };
            client.write_all(answer.as_bytes())?;
            Ok(())
        }
        Control::Stop { grace_secs } => {
            stopping.store(true, Ordering::SeqCst);
            let clean = shut_down_or_cut(machine, grace_secs);
            let _ = std::fs::remove_file(socket);
            if let Err(e) = &clean {
                eprintln!("kulube: {} stopped without a clean disk: {e:#}", config.name);
            }
            drop(client);
            std::process::exit(0);
        }
    }
}

/// Shuts the machine down cleanly, or cuts its power when the guest has not done it `CUT_AFTER` past the grace, as
/// docker kills a container that outlives its stop: a guest whose kernel has failed may never answer.
fn shut_down_or_cut(machine: &Arc<vm::Machine>, grace_secs: u32) -> Result<()> {
    let limit = Duration::from_secs(u64::from(grace_secs)) + CUT_AFTER;
    let (tx, rx) = std::sync::mpsc::channel();
    let guest_side = machine.clone();
    std::thread::spawn(move || {
        let done =
            Guest::wait(&guest_side, Duration::from_secs(5)).and_then(|guest| guest.shut_down_within(grace_secs));
        let _ = tx.send(done);
    });
    match rx.recv_timeout(limit) {
        Ok(done) => done,
        Err(_) => {
            let _ = machine.stop();
            Err(anyhow!("the guest did not shut down in {} s; its power was cut", limit.as_secs()))
        }
    }
}

/// Passes bytes both ways between a client and the agent until the agent closes (the process ended) or the client
/// goes away, which the agent takes as the end of the process.
fn relay(client: UnixStream, agent: File) -> Result<()> {
    let mut to_agent = agent.try_clone()?;
    let mut from_client = client.try_clone()?;
    let upward = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut to_agent);
        unsafe { libc::shutdown(std::os::fd::AsRawFd::as_raw_fd(&to_agent), libc::SHUT_RDWR) };
    });
    let mut from_agent = agent;
    let mut to_client = client;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match from_agent.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if to_client.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = to_client.shutdown(Shutdown::Both);
    let _ = upward.join();
    Ok(())
}
