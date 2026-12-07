//! What kulube does with containers, volumes and images, apart from how it is asked: the command line and the Engine API
//! both come here. Operations give data and refusals (`crate::refusal`), and print nothing.

use crate::machines::{self, Config};
use crate::refusal::Refusal;
use crate::{base, disk, images, paths};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long a start waits for the machine to boot and start its process.
const START: Duration = Duration::from_secs(90);

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Every machine kept here, by name.
pub fn list() -> Result<Vec<Config>> {
    let Ok(folders) = std::fs::read_dir(paths::home().join("machines")) else { return Ok(Vec::new()) };
    let mut all = Vec::new();
    for folder in folders.flatten() {
        if let Some(config) = machines::load(&folder.file_name().to_string_lossy())? {
            all.push(config);
        }
    }
    all.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name)));
    Ok(all)
}

/// The machine a name, an id or the start of an id names, as docker finds containers.
pub fn find(reference: &str) -> Result<Config> {
    let reference = reference.trim_start_matches('/');
    if let Some(config) = machines::load(reference)? {
        return Ok(config);
    }
    if !reference.is_empty() && reference.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut matching = list()?.into_iter().filter(|c| c.id.starts_with(reference));
        if let Some(config) = matching.next()
            && matching.next().is_none()
        {
            return Ok(config);
        }
    }
    Err(Refusal::NoSuchContainer(reference.to_string()).into())
}

/// The label that makes a container with its internet switched off, for clients that only pass docker's fields.
pub const INTERNET_LABEL: &str = "kulube.internet";

/// What a new container is made of, as `docker run` and the Engine API's create give it.
#[derive(Debug, Default, Clone)]
pub struct Create {
    pub name: Option<String>,
    pub image: String,
    /// The command, after the entrypoint; the image's when not given.
    pub command: Option<Vec<String>>,
    /// Replaces the image's entrypoint when given; an empty one removes it.
    pub entrypoint: Option<Vec<String>>,
    /// `NAME=value` pairs laid over the image's environment.
    pub env: Vec<String>,
    pub labels: BTreeMap<String, String>,
    pub hostname: Option<String>,
    pub memory_mb: Option<u64>,
    pub cpus: Option<f64>,
    pub shm: Option<String>,
    pub network: bool,
    pub workdir: Option<String>,
    /// Named volumes and the folders they are mounted on.
    pub volumes: Vec<(String, String)>,
    pub tty: bool,
    pub stdin: bool,
    pub ports: Vec<machines::Port>,
    pub auto_remove: bool,
    pub networks: BTreeMap<String, Vec<String>>,
}

/// Makes a container from its image (pulling the image when it is not here), without starting it.
pub fn create(spec: Create) -> Result<Config> {
    let id = machines::new_id()?;
    let name = spec.name.clone().unwrap_or_else(|| format!("kulube-{}", &id[..12]));
    if !machines::valid_name(&name) {
        return Err(Refusal::InvalidName(name).into());
    }
    std::fs::create_dir_all(paths::home().join("machines"))?;
    match std::fs::create_dir(machines::dir(&name)) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(Refusal::NameInUse(name).into()),
        made => made?,
    }
    let config = make(&spec, id, &name);
    if config.is_err() {
        let _ = std::fs::remove_dir_all(machines::dir(&name));
    }
    config
}

/// The rest of `create`, once the machine's folder holds its name.
fn make(spec: &Create, id: String, name: &str) -> Result<Config> {
    let image = match images::find(&spec.image)? {
        Some(image) => image,
        None => import(&spec.image)?,
    };
    let mut env = image.config.env.clone().unwrap_or_default();
    for pair in &spec.env {
        let key = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
        env.retain(|e| e.split_once('=').map(|(k, _)| k) != Some(key));
        env.push(pair.clone());
    }
    if !env.iter().any(|e| e.starts_with("PATH=")) {
        env.push("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    }
    let hostname = spec.hostname.clone().filter(|h| !h.is_empty()).unwrap_or_else(|| id[..12].to_string());
    env.retain(|e| !e.starts_with("HOSTNAME="));
    env.push(format!("HOSTNAME={hostname}"));
    let entrypoint = spec.entrypoint.clone().unwrap_or_else(|| image.config.entrypoint.clone().unwrap_or_default());
    let command = match &spec.command {
        Some(command) if !command.is_empty() => command.clone(),
        _ if spec.entrypoint.is_some() => Vec::new(),
        _ => image.config.cmd.clone().unwrap_or_default(),
    };
    let argv: Vec<String> = entrypoint.into_iter().chain(command).collect();
    if argv.is_empty() {
        bail!("no command specified");
    }
    for (volume, folder) in &spec.volumes {
        if !machines::valid_name(volume) || !folder.starts_with('/') {
            bail!("{volume}:{folder} is not a named volume and a folder");
        }
    }
    let default = crate::defaults::load();
    let config = Config {
        id,
        name: name.to_string(),
        image: spec.image.clone(),
        image_id: image.id.clone(),
        labels: spec.labels.clone(),
        hostname,
        memory_mb: spec.memory_mb.unwrap_or(default.memory_mb),
        cpus: spec.cpus.map_or(default.cpus, |cpus| cpus.ceil().max(1.0) as usize),
        shm: spec.shm.clone().unwrap_or_else(|| "64m".into()),
        network: spec.network,
        env,
        argv,
        workdir: spec
            .workdir
            .clone()
            .or(image.config.working_dir.clone())
            .filter(|w| !w.is_empty())
            .unwrap_or_else(|| "/".into()),
        volumes: spec.volumes.clone(),
        created: now(),
        tty: spec.tty,
        stdin: spec.stdin,
        ports: spec.ports.clone(),
        auto_remove: spec.auto_remove,
        networks: spec.networks.clone(),
        address: None,
        offline: spec.labels.get(INTERNET_LABEL).is_some_and(|v| matches!(v.as_str(), "off" | "false" | "0")),
    };
    disk::clone(&images::disk_path(&image.id), &machines::root_disk(name))?;
    machines::save(&config)?;
    Ok(config)
}

/// An image that was not built here: pulled, made into a disk and kept under its name, as `docker run` pulls.
pub fn import(name: &str) -> Result<images::Image> {
    // One pull of an image at a time: a second waits, then takes what the first kept.
    let _pulling = paths::lock_for(&format!("pull {}", images::normalize(name)))?;
    if let Some(image) = images::find(name)? {
        return Ok(image);
    }
    eprintln!("Unable to find image '{name}' locally");
    let base = base::get(name)?;
    let image = images::Image {
        id: base.pulled.digest.clone(),
        base: base.pulled.digest.clone(),
        config: base.pulled.config.clone(),
        created: now(),
    };
    let scratch = base::tempfile_dir()?;
    let copy = scratch.join(format!("disk.{}", disk::EXT));
    disk::clone(&base.disk, &copy)?;
    images::keep(&image, &copy, name)?;
    let _ = std::fs::remove_dir_all(scratch);
    Ok(image)
}

/// Whether the container's process runs. Its machine keeps answering for a few seconds after the process ends, so that
/// attached clients hear the exit; in that time the container is reported as stopped.
pub fn up(config: &Config) -> bool {
    machines::running(config) && {
        let state = crate::output::state(&config.name);
        state.finished_ns == 0 || state.finished_ns < state.started_ns
    }
}

/// Starts the machine's background process and waits until it answers, or reports why it did not. A machine that runs
/// already is left as it is.
pub fn start(config: &Config) -> Result<()> {
    if up(config) {
        return Ok(());
    }
    if machines::running(config) {
        machines::stop(config, 0)?;
    }
    let log = std::fs::File::create(machines::log(&config.name))?;
    let mut child = crate::apart::spawn(&std::env::current_exe()?, &["machine-process", &config.name], &log)?;
    let began = std::time::Instant::now();
    loop {
        if machines::running(config) {
            return Ok(());
        }
        if let Some(status) = child.ended()? {
            let log = std::fs::read_to_string(machines::log(&config.name)).unwrap_or_default();
            let said: Vec<&str> = log.lines().filter(|l| l.starts_with("kulube")).collect();
            bail!("the machine did not start ({status}): {}", said.last().copied().unwrap_or("no word from it"));
        }
        if began.elapsed() > START {
            child.kill();
            bail!("the machine did not start in {} seconds", START.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn stop(config: &Config, grace_secs: u32) -> Result<()> {
    machines::stop(config, grace_secs)
}

/// Removes a container: its folder and disk, and its image's disk when that was kept only for it. A running one is
/// refused unless `force`, which stops it first.
pub fn remove(config: &Config, force: bool) -> Result<()> {
    if up(config) && !force {
        return Err(Refusal::StillRunning(config.name.clone()).into());
    }
    if machines::running(config) {
        machines::stop(config, 0)?;
    }
    std::fs::remove_dir_all(machines::dir(&config.name))?;
    images::collect(&config.image_id)?;
    Ok(())
}

/// Removes a named volume's disk, unless a running machine has it mounted.
pub fn remove_volume(volume: &str) -> Result<()> {
    let disk = machines::volume_disk(volume);
    if !machines::valid_name(volume) || !disk.is_file() {
        return Err(Refusal::NoSuchVolume(volume.to_string()).into());
    }
    if list()?.iter().any(|c| c.volumes.iter().any(|(v, _)| v == volume) && machines::running(c)) {
        return Err(Refusal::VolumeInUse(volume.to_string()).into());
    }
    std::fs::remove_file(disk)?;
    let _ = std::fs::remove_file(volume_record(volume));
    Ok(())
}

/// Where a volume's labels and creation time are kept beside its disk.
pub fn volume_record(volume: &str) -> std::path::PathBuf {
    paths::home().join("volumes").join(format!("{volume}.json"))
}

/// A volume's disk, made empty when it is not there, and its labels kept.
pub fn create_volume(volume: &str, labels: &BTreeMap<String, String>) -> Result<()> {
    if !machines::valid_name(volume) {
        bail!("{volume} is not a volume name");
    }
    let disk_path = machines::volume_disk(volume);
    if !disk_path.is_file() {
        disk::clone(&base::blank_volume()?, &disk_path)?;
    }
    if !volume_record(volume).is_file() {
        let record = serde_json::json!({ "Labels": labels, "CreatedAt": crate::times::rfc3339(now()) });
        std::fs::write(volume_record(volume), serde_json::to_vec_pretty(&record)?)?;
    }
    Ok(())
}

/// Takes an image's name away. As docker, an image a machine was made from stays unless forced; the machine keeps
/// working either way, since its disk is a copy of its own.
pub fn remove_image(name: &str, force: bool) -> Result<()> {
    let image = images::find(name)?.ok_or_else(|| Refusal::NoSuchImage(name.to_string()))?;
    // A tag of an image another tag still names is only taken off, as docker does, so containers using the image
    // keep it; only a removal that would delete the image is refused while one uses it.
    let deletes = name.starts_with("sha256:") || images::tags()?.values().filter(|id| **id == image.id).count() <= 1;
    if !force
        && deletes
        && let Some(user) = list()?.into_iter().find(|c| c.image_id == image.id)
    {
        return Err(Refusal::ImageInUse { name: name.to_string(), container: user.name, id: image.id }.into());
    }
    images::remove(name)?;
    Ok(())
}

/// The machine process's word for a container that is not running, as a refusal.
pub fn not_running(config: &Config) -> anyhow::Error {
    Refusal::NotRunning(config.id.clone()).into()
}

/// A connection to a running machine, or the refusal that it is not running.
pub fn connect(config: &Config) -> Result<crate::local::UnixStream> {
    machines::connect(config).ok_or_else(|| not_running(config))
}

/// Parses `--cpus` as docker gives it.
pub fn cpus(text: &str) -> Result<f64> {
    text.parse::<f64>().map_err(|_| anyhow!("--cpus {text} is not a number")).context("--cpus")
}
