//! Machines that last, as containers do: each has a folder with its settings and its root disk (a clone of its image's
//! disk), and while it runs, a background process that holds the virtual machine and answers on a local socket.

use crate::local::UnixStream;
use crate::paths;
use anyhow::{Context, Result, bail};
use kulube_protocol::Exec;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// 64 hexadecimal digits, as a container's id.
    pub id: String,
    pub name: String,
    /// The image as it was named when the machine was made.
    pub image: String,
    pub image_id: String,
    pub labels: BTreeMap<String, String>,
    pub hostname: String,
    pub memory_mb: u64,
    pub cpus: usize,
    pub shm: String,
    pub network: bool,
    /// The whole environment of the machine's processes: the image's, then the ones given at `run`.
    pub env: Vec<String>,
    /// The machine's own process.
    pub argv: Vec<String>,
    pub workdir: String,
    /// Named volumes and the folders they are mounted on.
    pub volumes: Vec<(String, String)>,
    pub created: u64,
    /// Whether the machine's process gets a terminal.
    #[serde(default)]
    pub tty: bool,
    /// Whether the machine's process keeps an input that attached clients write to.
    #[serde(default)]
    pub stdin: bool,
    /// The container's ports published on the host's.
    #[serde(default)]
    pub ports: Vec<Port>,
    /// Whether the container is removed once its process has ended.
    #[serde(default)]
    pub auto_remove: bool,
    /// The networks the container is on, with the other names it has on each.
    #[serde(default)]
    pub networks: BTreeMap<String, Vec<String>>,
    /// The container's address on its networks, given at its first start on one (`crate::neighbors`).
    #[serde(default)]
    pub address: Option<String>,
    /// Whether the container's internet is switched off: it keeps its networks and its peers, but its network card
    /// reaches nothing beyond the host. Off is the exception, so a machine made before the switch reads as online.
    #[serde(default)]
    pub offline: bool,
}

/// A container's TCP port published on one of the host's. A host port of 0 takes any free one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Port {
    pub host_ip: String,
    pub host_port: u16,
    pub port: u16,
}

/// What a client asks of a machine's background process.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Control {
    /// Runs a process; from then on the connection carries the agent's frames both ways.
    Exec(Exec),
    /// Shuts the machine down, giving its processes `grace_secs` to end.
    Stop { grace_secs: u32 },
    /// Gives the memory the guest does not use back to the host; answered with a line saying how much.
    Reclaim,
    /// Joins the machine's own process: from then on the connection carries its outputs and finally its exit, as
    /// frames, and with `stdin` takes its input and terminal size.
    /// With `from`, what was said before comes first, from that offset of the log on.
    Attach { stdin: bool, from: Option<u64> },
    /// Gives the machine's process's terminal a new size.
    Resize { rows: u16, cols: u16 },
    /// Passes a request about files (`Stat`, `Archive` or `Extract`) to the agent; from then on the connection carries
    /// the agent's frames both ways.
    Files { request: kulube_protocol::Request },
    /// A connection another container on a shared network began to the machine's `port`, from its address `from`;
    /// from then on the connection carries the agent's started or failure frame, then the bytes both ways.
    Inbound { from: String, port: u16 },
    /// Has the machine look again at who shares its networks; answered with a line once it has.
    Refresh,
    /// Joins the machine's network card to the internet or takes it off; answered with an empty line once done, or a
    /// line saying why not.
    Internet { on: bool },
    /// Reads what the machine uses; answered with a line of `Usage` in JSON.
    Usage,
    /// Has the guest write what it holds to its disks; answered with an empty line once it has, or a line saying why
    /// not.
    Sync,
}

/// What a running machine uses, as its guest counts it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Usage {
    /// Memory its processes use: neither free, nor page cache they do not map, nor held by the balloon.
    pub memory: u64,
    pub memory_limit: u64,
    /// Nanoseconds its CPUs spent working, and in all, since it booted.
    pub cpu_ns: Option<u64>,
    pub system_ns: Option<u64>,
    pub cpus: u32,
}

/// What the running machine uses, or `None` when it is not running.
pub fn usage(config: &Config) -> Result<Option<Usage>> {
    let Some(mut stream) = connect(config) else { return Ok(None) };
    send(&mut stream, &Control::Usage)?;
    let mut answer = String::new();
    std::io::BufReader::new(stream).read_line(&mut answer)?;
    if answer.trim().is_empty() {
        return Ok(None);
    }
    let answer: std::result::Result<Usage, String> =
        serde_json::from_str(&answer).context("the machine's usage cannot be read")?;
    answer.map(Some).map_err(|why| anyhow::anyhow!("{why}"))
}

pub fn dir(name: &str) -> PathBuf {
    paths::home().join("machines").join(name)
}

pub fn root_disk(name: &str) -> PathBuf {
    dir(name).join(format!("root.{}", crate::disk::EXT))
}

pub fn log(name: &str) -> PathBuf {
    dir(name).join("console.log")
}

pub fn volume_disk(volume: &str) -> PathBuf {
    paths::home().join("volumes").join(format!("{volume}.{}", crate::disk::EXT))
}

/// The machine's socket. Unix socket paths are short (104 bytes on macOS, 108 on Linux and Windows), so it is named by the start of the id in a
/// folder of its own rather than kept in the machine's folder.
pub fn socket(config: &Config) -> PathBuf {
    paths::home().join("s").join(format!("{}.sock", &config.id[..16]))
}

/// The machine's network card address, made from its id: the same on every start, locally administered and unicast.
pub fn mac(config: &Config) -> String {
    let byte = |at: usize| u8::from_str_radix(config.id.get(at * 2..at * 2 + 2).unwrap_or("00"), 16).unwrap_or(0);
    let first = (byte(0) & 0xfc) | 0x02;
    let rest: Vec<String> = (1..6).map(|at| format!("{:02x}", byte(at))).collect();
    format!("{first:02x}:{}", rest.join(":"))
}

/// Whether the machine may reach the internet: it has a network card, its switch is on, and one of its networks is not
/// internal, as docker gives the internet to a container on any network that is not.
pub fn online(config: &Config) -> bool {
    config.network && !config.offline && config.networks.keys().any(|name| !crate::api::networks::internal(name))
}

/// Tells the running machine whether it may reach the internet now; nothing to do when it is not running.
/// A machine with no network card has nothing to switch.
pub fn apply_internet(config: &Config) -> Result<()> {
    if !config.network {
        return Ok(());
    }
    ask(config, &Control::Internet { on: online(config) })
}

/// Has the running machine's guest write what it holds to its disks; nothing to do when it is not running.
pub fn sync(config: &Config) -> Result<()> {
    ask(config, &Control::Sync)
}

/// Sends the running machine a control answered with an empty line once done or a line saying why not.
fn ask(config: &Config, control: &Control) -> Result<()> {
    let Some(mut stream) = connect(config) else { return Ok(()) };
    send(&mut stream, control)?;
    done(stream)
}

/// Reads a control's answer. A machine process from an older kulube closes the connection on a control it does not
/// know, without a word: that is not done.
fn done(stream: UnixStream) -> Result<()> {
    let mut answer = String::new();
    if std::io::BufReader::new(stream).read_line(&mut answer)? == 0 {
        bail!("the container's machine was started by an older kulube: restart the container first");
    }
    match answer.trim() {
        "" => Ok(()),
        why => bail!("{why}"),
    }
}

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
        && name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
}

pub fn load(name: &str) -> Result<Option<Config>> {
    if !valid_name(name) {
        return Ok(None);
    }
    match std::fs::read(dir(name).join("machine.json")) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).context("a machine's settings cannot be read")?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn save(config: &Config) -> Result<()> {
    let folder = dir(&config.name);
    std::fs::create_dir_all(&folder)?;
    let partial = folder.join(format!("machine.json.partial-{}", crate::paths::writer_tag()));
    std::fs::write(&partial, serde_json::to_vec_pretty(config)?)?;
    std::fs::rename(partial, folder.join("machine.json"))?;
    Ok(())
}

/// A connection to the running machine's background process, or `None` when the machine is not running.
pub fn connect(config: &Config) -> Option<UnixStream> {
    UnixStream::connect(socket(config)).ok()
}

pub fn running(config: &Config) -> bool {
    connect(config).is_some()
}

pub fn send(stream: &mut UnixStream, control: &Control) -> Result<()> {
    let bytes = serde_json::to_vec(control)?;
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(&bytes)?;
    Ok(())
}

pub fn receive(stream: &mut UnixStream) -> Result<Control> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len);
    if len > 1 << 20 {
        bail!("a control message of {len} bytes is too large");
    }
    let mut bytes = vec![0u8; len as usize];
    stream.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Asks the machine to shut down and waits until its background process has closed the socket.
pub fn stop(config: &Config, grace_secs: u32) -> Result<()> {
    let Some(mut stream) = connect(config) else { return Ok(()) };
    send(&mut stream, &Control::Stop { grace_secs })?;
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest);
    let began = std::time::Instant::now();
    while running(config) && began.elapsed() < std::time::Duration::from_secs(30) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Ok(())
}

/// A fresh id: random bytes from the system, in hexadecimal.
pub fn new_id() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("the system gave no random bytes: {e}"))?;
    Ok(crate::oci::hex(&bytes))
}

/// `4g`, `512m`, `1024k` or a number of bytes, in mebibytes.
pub fn megabytes(text: &str) -> Result<u64> {
    let text = text.trim().to_ascii_lowercase();
    let (number, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit() && *c != '.') {
        Some((at, _)) => text.split_at(at),
        None => (text.as_str(), "b"),
    };
    let number: f64 = number.parse().with_context(|| format!("{text} is not a size"))?;
    let bytes = match unit.trim_end_matches('b') {
        "" => number,
        "k" => number * 1024.0,
        "m" => number * 1024.0 * 1024.0,
        "g" => number * 1024.0 * 1024.0 * 1024.0,
        _ => bail!("{text} is not a size"),
    };
    Ok((bytes / (1024.0 * 1024.0)).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_as_docker_writes_them() {
        assert_eq!(megabytes("4g").unwrap(), 4096);
        assert_eq!(megabytes("512m").unwrap(), 512);
        assert_eq!(megabytes("2GB").unwrap(), 2048);
        assert_eq!(megabytes("1073741824").unwrap(), 1024);
        assert!(megabytes("lots").is_err());
    }

    #[test]
    fn a_machine_keeps_a_locally_administered_unicast_address() {
        let config = Config {
            id: "ffeeddccbbaa99".to_string() + &"0".repeat(50),
            name: "x".into(),
            image: String::new(),
            image_id: String::new(),
            labels: BTreeMap::new(),
            hostname: String::new(),
            memory_mb: 0,
            cpus: 1,
            shm: String::new(),
            network: true,
            env: vec![],
            argv: vec![],
            workdir: String::new(),
            volumes: vec![],
            created: 0,
            tty: false,
            stdin: false,
            ports: vec![],
            auto_remove: false,
            networks: BTreeMap::new(),
            address: None,
            offline: false,
        };
        assert_eq!(mac(&config), "fe:ee:dd:cc:bb:aa");
    }

    #[test]
    #[cfg(unix)]
    fn a_control_closed_without_an_answer_is_not_done() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        drop(theirs);
        assert!(done(ours).unwrap_err().to_string().contains("older kulube"));
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(b"\n").unwrap();
        assert!(done(ours).is_ok());
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        theirs.write_all(b"no card\n").unwrap();
        assert_eq!(done(ours).unwrap_err().to_string(), "no card");
    }

    #[test]
    fn names_are_those_docker_accepts() {
        assert!(valid_name("openrustbot-b-claude"));
        assert!(!valid_name("../x") && !valid_name("-x") && !valid_name(""));
    }
}
