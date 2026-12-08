//! The background process of one running machine (`kulube machine-process NAME`). It holds the virtual machine, which
//! lives only as long as the process that made it, starts the image's command in it, keeps what that process says and
//! how it ends (`crate::output`), serves the published ports, and answers on the machine's socket: a process to run is
//! passed through to the agent, byte for byte, a client may join the machine's process, and a stop shuts the machine
//! down. It ends when the machine stops, by a stop or by itself.

use crate::guest::Guest;
use crate::local::{UnixListener, UnixStream};
use crate::machines::{self, Config, Control};
use crate::output::{self, Record};
use crate::{base, disk, initramfs, neighbors, paths, ports, vm};
use anyhow::{Context, Result, anyhow, bail};
use kulube_protocol::{Exec, PORT, Request, frame, read_frame, write_frame, write_request};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How long a machine has to boot until its agent answers.
const BOOT: Duration = Duration::from_secs(60);
/// How long past its grace a stop waits for the guest before cutting the power.
const CUT_AFTER: Duration = Duration::from_secs(15);
/// How long the process waits, once the machine has stopped, for the exit of its process to be kept.
const KEEP_EXIT: Duration = Duration::from_secs(3);
/// The exit code kept when the machine stopped without its process's exit being heard: its power was cut.
const CUT: i32 = 137;
/// How long a client that does not read may hold up the machine's output.
const SLOW_CLIENT: Duration = Duration::from_secs(5);

pub fn run(name: &str) -> Result<()> {
    let config = machines::load(name)?.ok_or_else(|| anyhow!("no machine {name}"))?;
    let socket = machines::socket(&config);
    std::fs::create_dir_all(socket.parent().context("a machine's socket has a folder")?)?;
    let _ = std::fs::remove_file(&socket);
    let bound = ports::bind(&config.ports)?;

    let initrd = machines::dir(name).join("initrd.cpio");
    initramfs::write_with_agent(&paths::agent()?, &initrd)?;
    let mut disk_paths = vec![machines::root_disk(name)];
    let mut mounts = Vec::new();
    for (index, (volume, folder)) in config.volumes.iter().enumerate() {
        let disk = machines::volume_disk(volume);
        if !disk.is_file() {
            disk::clone(&base::blank_volume()?, &disk)?;
        }
        disk_paths.push(disk);
        mounts.push(format!("{}:{folder}", vm::disk_name(index + 1)));
    }
    let disks: Vec<vm::Disk> = disk_paths.iter().map(|path| vm::Disk { path, read_only: false }).collect();
    let mut rest =
        format!("kulube.root={} kulube.shm={} kulube.hostname={}", vm::disk_name(0), config.shm, config.hostname);
    if config.network {
        rest.push_str(" ip=dhcp");
    }
    if !mounts.is_empty() {
        rest.push_str(&format!(" kulube.volumes={}", mounts.join(",")));
    }
    let command_line = vm::command_line(disks.len(), &rest);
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
    let started = (|| -> Result<vm::Stream> {
        let guest = Guest::wait(&machine, BOOT)?;
        // The card boots joined, for the kernel takes its address then; one that may not reach the internet is taken
        // off before the machine's own process starts, so nothing in it ever runs online.
        if config.network && !machines::online(&config) {
            machine.set_internet(false).context("the machine's internet could not be switched off")?;
        }
        if let Err(e) = neighbors::join(&config, machine.clone()) {
            eprintln!("kulube: {} is not on its networks: {e:#}", config.name);
        }
        let exec = Exec {
            argv: config.argv.clone(),
            env: config.env.clone(),
            cwd: config.workdir.clone(),
            stdin: config.stdin,
            tty: config.tty,
            size: None,
        };
        let mut stream = guest.open(&Request::Start(exec))?;
        match read_frame(&mut stream)? {
            Some((frame::STARTED, _)) => Ok(stream),
            Some((frame::FAILED, why)) => bail!("{}", String::from_utf8_lossy(&why)),
            _ => bail!("the agent did not answer the start"),
        }
    })();
    let from_agent = match started {
        Ok(stream) => stream,
        Err(e) => {
            let _ = machine.stop();
            return Err(e.context("the machine could not start its process"));
        }
    };
    let given = bound.iter().map(|(_, port)| port.clone()).collect();
    output::save_state(name, &output::State { started_ns: output::now_ns(), ports: given, ..Default::default() })?;
    neighbors::announce(&config);
    let hub = Arc::new(Hub::new(&config, from_agent.try_clone()?)?);
    {
        let hub = hub.clone();
        std::thread::spawn(move || hub.follow(from_agent));
    }
    ports::serve(bound, machine.clone());

    let listener = UnixListener::bind(&socket).context("the machine's socket could not be made")?;
    neighbors::changed();
    crate::reclaim::spawn(machine.clone());
    let stopping = Arc::new(AtomicBool::new(false));
    {
        let machine = machine.clone();
        let socket = socket.clone();
        let stopping = stopping.clone();
        let hub = hub.clone();
        let config = config.clone();
        std::thread::spawn(move || {
            while machine.running() || stopping.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
            }
            eprintln!("kulube: the machine has stopped");
            let _ = std::fs::remove_file(&socket);
            neighbors::changed();
            hub.wait_done(KEEP_EXIT);
            end(&config);
        });
    }
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let machine = machine.clone();
        let socket = socket.clone();
        let stopping = stopping.clone();
        let config = config.clone();
        let hub = hub.clone();
        std::thread::spawn(move || {
            if let Err(e) = serve(stream, &machine, &config, &socket, &stopping, &hub) {
                eprintln!("kulube: a client: {e:#}");
            }
        });
    }
    Ok(())
}

/// A clock tick of the guest's `/proc/stat`: Linux counts them in hundredths of a second for every architecture.
const TICK_NS: u64 = 10_000_000;

fn usage(machine: &vm::Machine, config: &Config) -> Result<machines::Usage> {
    let memory = Guest::wait(machine, Duration::from_secs(5))?.memory(false)?;
    let held = crate::reclaim::held();
    Ok(machines::Usage {
        memory: memory.total.saturating_sub(memory.spare).saturating_sub(held),
        memory_limit: memory.total.min(config.memory_mb << 20).max(1),
        cpu_ns: memory.cpu.map(|(busy, _, _)| busy * TICK_NS),
        system_ns: memory.cpu.map(|(_, total, _)| total * TICK_NS),
        cpus: memory.cpu.map_or(config.cpus as u32, |(_, _, cpus)| cpus),
    })
}

/// Ends the machine process, removing the container first when it was made to be removed once it ended.
fn end(config: &Config) -> ! {
    if config.auto_remove {
        let _ = std::fs::remove_dir_all(machines::dir(&config.name));
        let _ = crate::images::collect(&config.image_id);
    }
    std::process::exit(0);
}

fn serve(
    mut client: UnixStream,
    machine: &Arc<vm::Machine>,
    config: &Config,
    socket: &std::path::Path,
    stopping: &AtomicBool,
    hub: &Hub,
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
            let mut agent = machine.connect(PORT)?;
            write_request(&mut agent, &Request::Exec(exec))?;
            relay(client, agent)
        }
        Control::Files { request } => {
            if !matches!(request, Request::Stat { .. } | Request::Archive { .. } | Request::Extract { .. }) {
                bail!("only requests about files are passed on");
            }
            let mut agent = machine.connect(PORT)?;
            write_request(&mut agent, &request)?;
            relay(client, agent)
        }
        Control::Internet { on } => {
            let answer = match machine.set_internet(on) {
                Ok(()) => "\n".to_string(),
                Err(e) => format!("{e:#}\n"),
            };
            client.write_all(answer.as_bytes())?;
            Ok(())
        }
        Control::Sync => {
            // The agent writes everything out before it drops the clean page cache, which costs an idle guest nothing.
            let answer = match Guest::wait(machine, Duration::from_secs(5)).and_then(|guest| guest.memory(true)) {
                Ok(_) => "\n".to_string(),
                Err(e) => format!("{e:#}\n"),
            };
            client.write_all(answer.as_bytes())?;
            Ok(())
        }
        Control::Usage => {
            let usage = usage(machine, config).map_err(|e| format!("{e:#}"));
            client.write_all(format!("{}\n", serde_json::to_string(&usage)?).as_bytes())?;
            Ok(())
        }
        Control::Refresh => {
            neighbors::refresh();
            client.write_all(b"\n")?;
            Ok(())
        }
        Control::Inbound { from, port } => {
            let mut agent = machine.connect(PORT)?;
            write_request(&mut agent, &Request::Inbound { from, port })?;
            relay(client, agent)
        }
        Control::Attach { stdin, from } => hub.attach(client, stdin, from),
        Control::Resize { rows, cols } => hub.resize(rows, cols),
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
            neighbors::changed();
            if let Err(e) = &clean {
                eprintln!("kulube: {} stopped without a clean disk: {e:#}", config.name);
            }
            hub.wait_done(KEEP_EXIT);
            drop(client);
            end(config);
        }
    }
}

/// The machine's own process as the machine process sees it: its log, the clients joined to it, the way to its input,
/// and its end.
struct Hub {
    name: String,
    joined: Mutex<Joined>,
    to_agent: Mutex<vm::Stream>,
    done: Mutex<bool>,
    ended: Condvar,
}

struct Joined {
    log: output::Writer,
    clients: Vec<UnixStream>,
    exit: Option<i32>,
}

impl Hub {
    fn new(config: &Config, to_agent: vm::Stream) -> Result<Hub> {
        Ok(Hub {
            name: config.name.clone(),
            joined: Mutex::new(Joined { log: output::Writer::open(&config.name)?, clients: Vec::new(), exit: None }),
            to_agent: Mutex::new(to_agent),
            done: Mutex::new(false),
            ended: Condvar::new(),
        })
    }

    /// Keeps and passes on what the agent sends of the process until its exit, or until the machine is gone.
    fn follow(&self, mut from_agent: vm::Stream) {
        let code = loop {
            match read_frame(&mut from_agent) {
                Ok(Some((kind @ (frame::STDOUT | frame::STDERR), bytes))) => {
                    let mut joined = self.joined.lock().unwrap_or_else(|p| p.into_inner());
                    let record = Record { kind, time_ns: output::now_ns(), bytes };
                    if let Err(e) = joined.log.append(&record) {
                        eprintln!("kulube: the log was not written: {e:#}");
                    }
                    joined.clients.retain_mut(|client| write_frame(client, kind, &record.bytes).is_ok());
                }
                Ok(Some((frame::EXIT, payload))) => {
                    break payload.try_into().map(i32::from_be_bytes).unwrap_or(CUT);
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break CUT,
            }
        };
        let mut state = output::state(&self.name);
        state.finished_ns = output::now_ns();
        state.exit_code = Some(code);
        if let Err(e) = output::save_state(&self.name, &state) {
            eprintln!("kulube: the exit was not kept: {e:#}");
        }
        neighbors::changed();
        let mut joined = self.joined.lock().unwrap_or_else(|p| p.into_inner());
        joined.exit = Some(code);
        for client in &mut joined.clients {
            let _ = write_frame(client, frame::EXIT, &code.to_be_bytes());
            let _ = client.shutdown(Shutdown::Both);
        }
        joined.clients.clear();
        drop(joined);
        *self.done.lock().unwrap_or_else(|p| p.into_inner()) = true;
        self.ended.notify_all();
    }

    fn wait_done(&self, limit: Duration) {
        let done = self.done.lock().unwrap_or_else(|p| p.into_inner());
        let _ = self.ended.wait_timeout_while(done, limit, |done| !*done);
    }

    /// Joins a client to the process. What was said before is sent first when asked for, under the same lock as what
    /// comes after, so that nothing is lost or sent twice between the two.
    fn attach(&self, mut client: UnixStream, stdin: bool, from: Option<u64>) -> Result<()> {
        let _ = client.set_write_timeout(Some(SLOW_CLIENT));
        {
            let mut joined = self.joined.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(offset) = from {
                let (records, _) = output::read_from(&self.name, offset)?;
                for record in records {
                    write_frame(&mut client, record.kind, &record.bytes)?;
                }
            }
            if let Some(code) = joined.exit {
                write_frame(&mut client, frame::EXIT, &code.to_be_bytes())?;
                return Ok(());
            }
            joined.clients.push(client.try_clone()?);
        }
        if !stdin {
            return Ok(());
        }
        loop {
            match read_frame(&mut client) {
                Ok(Some((kind @ (frame::STDIN | frame::STDIN_END | frame::RESIZE), payload))) => {
                    let mut to_agent = self.to_agent.lock().unwrap_or_else(|p| p.into_inner());
                    if write_frame(&mut *to_agent, kind, &payload).is_err() {
                        return Ok(());
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return Ok(()),
            }
        }
    }

    fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        let mut size = rows.to_be_bytes().to_vec();
        size.extend_from_slice(&cols.to_be_bytes());
        let mut to_agent = self.to_agent.lock().unwrap_or_else(|p| p.into_inner());
        write_frame(&mut *to_agent, frame::RESIZE, &size)?;
        Ok(())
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
fn relay(client: UnixStream, agent: vm::Stream) -> Result<()> {
    let mut to_agent = agent.try_clone()?;
    let mut from_client = client.try_clone()?;
    let upward = std::thread::spawn(move || {
        let _ = std::io::copy(&mut from_client, &mut to_agent);
        vm::close_write(&to_agent);
    });
    let mut from_agent = agent;
    let mut to_client = client;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = match from_agent.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let Some(data) = buf.get(..n) else { break };
        if to_client.write_all(data).is_err() {
            break;
        }
    }
    let _ = to_client.shutdown(Shutdown::Both);
    let _ = upward.join();
    Ok(())
}
