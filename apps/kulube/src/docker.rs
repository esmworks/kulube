//! The commands openrustbot gives Docker, answered the way Docker answers them: the same flags, the same output and
//! the same error words where openrustbot reads them ("Error response from daemon", "No such container", "is not
//! running"). Only what openrustbot uses is here; anything else is refused.

use crate::machines::{self, Config, Control};
use crate::{base, build, images, paths};
use anyhow::{Context, Result, anyhow, bail};
use kulube_protocol::{Exec, frame, read_frame, write_frame};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long `start` waits for the machine to boot and start its process.
const START: Duration = Duration::from_secs(90);

/// Arguments split into flags and the rest, as Docker reads them: flags come before the first word that is not one.
struct Args {
    values: BTreeMap<String, Vec<String>>,
    switches: Vec<String>,
    rest: Vec<String>,
}

impl Args {
    /// `with_value` lists the flags that take a value; every other flag is a switch.
    fn parse(args: &[String], with_value: &[&str]) -> Result<Args> {
        let mut parsed = Args { values: BTreeMap::new(), switches: Vec::new(), rest: Vec::new() };
        let mut words = args.iter();
        while let Some(word) = words.next() {
            if !word.starts_with('-') || word == "-" {
                parsed.rest.push(word.clone());
                parsed.rest.extend(words.cloned());
                break;
            }
            let (flag, inline) = match word.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => (flag.to_string(), Some(value.to_string())),
                _ => (word.clone(), None),
            };
            if with_value.contains(&flag.as_str()) {
                let value = match inline {
                    Some(value) => value,
                    None => words.next().cloned().with_context(|| format!("{flag} needs a value"))?,
                };
                parsed.values.entry(flag).or_default().push(value);
            } else {
                parsed.switches.push(flag);
            }
        }
        Ok(parsed)
    }

    fn one(&self, names: &[&str]) -> Option<String> {
        names.iter().find_map(|n| self.values.get(*n).and_then(|v| v.last().cloned()))
    }

    fn all(&self, names: &[&str]) -> Vec<String> {
        names.iter().flat_map(|n| self.values.get(*n).cloned().unwrap_or_default()).collect()
    }

    fn has(&self, names: &[&str]) -> bool {
        names.iter().any(|n| self.switches.iter().any(|s| s == n))
    }
}

fn no_such_container(name: &str) -> ! {
    eprintln!("Error response from daemon: No such container: {name}");
    std::process::exit(1);
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The version, once kulube can make machines: the question a caller asks to learn whether the engine is there, as
/// `docker version` fails while docker's daemon is down.
pub fn version(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--format", "-f"])?;
    if !crate::vm::Machine::supported() {
        bail!("this Mac cannot run virtual machines");
    }
    paths::kernel()?;
    paths::agent()?;
    let version = env!("CARGO_PKG_VERSION");
    match args.one(&["--format", "-f"]).as_deref().map(str::trim) {
        None | Some("{{.Server.Version}}") | Some("{{.Client.Version}}") => println!("{version}"),
        Some(other) => bail!("the format {other} is not supported"),
    }
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    let args = Args::parse(
        args,
        &[
            "--name",
            "--label",
            "-l",
            "--network",
            "--net",
            "-v",
            "--volume",
            "--hostname",
            "-h",
            "--memory",
            "-m",
            "--cpus",
            "--pids-limit",
            "--shm-size",
            "-e",
            "--env",
            "-w",
            "--workdir",
        ],
    )?;
    let unsupported: Vec<&String> = args
        .switches
        .iter()
        .filter(|s| !["-d", "--detach", "--init", "--rm", "-i", "-t", "-it"].contains(&s.as_str()))
        .collect();
    if let Some(flag) = unsupported.first() {
        bail!("{flag} is not supported");
    }
    let (image_name, command) = args.rest.split_first().context("run needs an image")?;
    let id = machines::new_id()?;
    let name = args.one(&["--name"]).unwrap_or_else(|| format!("kulube-{}", &id[..12]));
    if !machines::valid_name(&name) {
        bail!("Error response from daemon: Invalid container name ({name})");
    }
    if machines::load(&name)?.is_some() {
        eprintln!("Error response from daemon: Conflict. The container name \"/{name}\" is already in use.");
        std::process::exit(125);
    }
    let image = match images::find(image_name)? {
        Some(image) => image,
        None => import(image_name)?,
    };
    let mut env = image.config.env.clone().unwrap_or_default();
    for pair in args.all(&["-e", "--env"]) {
        let pair =
            if pair.contains('=') { pair } else { format!("{pair}={}", std::env::var(&pair).unwrap_or_default()) };
        let key = pair.split_once('=').map(|(k, _)| k.to_string()).unwrap_or_default();
        env.retain(|e| e.split_once('=').map(|(k, _)| k) != Some(key.as_str()));
        env.push(pair);
    }
    if !env.iter().any(|e| e.starts_with("PATH=")) {
        env.push("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    }
    let hostname = args.one(&["--hostname", "-h"]).unwrap_or_else(|| id[..12].to_string());
    env.retain(|e| !e.starts_with("HOSTNAME="));
    env.push(format!("HOSTNAME={hostname}"));
    let argv: Vec<String> = if command.is_empty() {
        image.config.entrypoint.iter().flatten().chain(image.config.cmd.iter().flatten()).cloned().collect()
    } else {
        image.config.entrypoint.iter().flatten().cloned().chain(command.iter().cloned()).collect()
    };
    if argv.is_empty() {
        bail!("Error response from daemon: no command specified");
    }
    let mut volumes = Vec::new();
    for spec in args.all(&["-v", "--volume"]) {
        let (volume, folder) =
            spec.split_once(':').with_context(|| format!("-v {spec}: a volume name and a folder"))?;
        let folder = folder.split(':').next().unwrap_or(folder);
        if volume.starts_with('/') || volume.starts_with('.') {
            bail!("-v {spec}: only named volumes are supported, not folders of the Mac");
        }
        if !machines::valid_name(volume) || !folder.starts_with('/') {
            bail!("-v {spec} is not a named volume and a folder");
        }
        volumes.push((volume.to_string(), folder.to_string()));
    }
    let network = !matches!(args.one(&["--network", "--net"]).as_deref(), Some("none"));
    let labels = args.all(&["--label", "-l"]).into_iter().map(|l| match l.split_once('=') {
        Some((k, v)) => (k.to_string(), v.to_string()),
        None => (l, String::new()),
    });
    let config = Config {
        id: id.clone(),
        name: name.clone(),
        image: image_name.clone(),
        image_id: image.id.clone(),
        labels: labels.collect(),
        hostname,
        memory_mb: args.one(&["--memory", "-m"]).map_or(Ok(2048), |m| machines::megabytes(&m))?,
        cpus: args.one(&["--cpus"]).map_or(Ok(2.0), |c| c.parse::<f64>()).context("--cpus")?.ceil().max(1.0) as usize,
        shm: args.one(&["--shm-size"]).unwrap_or_else(|| "64m".into()),
        network,
        env,
        argv,
        workdir: args
            .one(&["-w", "--workdir"])
            .or(image.config.working_dir.clone())
            .filter(|w| !w.is_empty())
            .unwrap_or_else(|| "/".into()),
        volumes,
        created: now(),
    };
    std::fs::create_dir_all(machines::dir(&name))?;
    build::clone(&images::disk_path(&image.id), &machines::root_disk(&name))?;
    machines::save(&config)?;
    if let Err(e) = boot(&config) {
        let _ = std::fs::remove_dir_all(machines::dir(&name));
        return Err(e);
    }
    println!("{id}");
    Ok(())
}

/// An image that was not built here: pulled, made into a disk and kept under its name, as `docker run` pulls.
fn import(name: &str) -> Result<images::Image> {
    eprintln!("Unable to find image '{name}' locally");
    let base = base::get(name)?;
    let image = images::Image {
        id: base.pulled.digest.clone(),
        base: base.pulled.digest.clone(),
        config: base.pulled.config.clone(),
        created: now(),
    };
    let scratch = base::tempfile_dir()?;
    let disk = scratch.join("disk.raw");
    build::clone(&base.disk, &disk)?;
    images::keep(&image, &disk, name)?;
    let _ = std::fs::remove_dir_all(scratch);
    Ok(image)
}

/// Starts the machine's background process and waits until it answers, or reports why it did not.
fn boot(config: &Config) -> Result<()> {
    use std::os::unix::process::CommandExt;
    let log = std::fs::File::create(machines::log(&config.name))?;
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .args(["machine-process", &config.name])
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0)
        .spawn()?;
    let began = std::time::Instant::now();
    loop {
        if machines::running(config) {
            return Ok(());
        }
        if let Some(status) = child.try_wait()? {
            let log = std::fs::read_to_string(machines::log(&config.name)).unwrap_or_default();
            let said: Vec<&str> = log.lines().filter(|l| l.starts_with("kulube")).collect();
            bail!("the machine did not start ({status}): {}", said.last().copied().unwrap_or("no word from it"));
        }
        if began.elapsed() > START {
            let _ = child.kill();
            bail!("the machine did not start in {} seconds", START.as_secs());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn start(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    for name in &args.rest {
        let Some(config) = machines::load(name)? else { no_such_container(name) };
        if !machines::running(&config) {
            boot(&config)?;
        }
        println!("{name}");
    }
    Ok(())
}

pub fn stop(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--time", "-t", "--signal", "-s"])?;
    let grace: u32 = args.one(&["--time", "-t"]).map_or(Ok(10), |t| t.parse()).context("--time")?;
    for name in &args.rest {
        let Some(config) = machines::load(name)? else { no_such_container(name) };
        machines::stop(&config, grace)?;
        println!("{name}");
    }
    Ok(())
}

fn not_running(config: &Config) -> ! {
    eprintln!("Error response from daemon: container {} is not running", config.id);
    std::process::exit(1);
}

pub fn reclaim(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    for name in &args.rest {
        let Some(config) = machines::load(name)? else { no_such_container(name) };
        let Some(mut stream) = machines::connect(&config) else { not_running(&config) };
        machines::send(&mut stream, &Control::Reclaim)?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        print!("{name}: {answer}");
    }
    Ok(())
}

/// `rmi` and `image rm`. As docker, an image a machine was made from stays unless forced; the machine keeps working
/// either way, since its disk is a copy of its own.
pub fn rmi(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    let force = args.has(&["-f", "--force"]);
    let mut failed = false;
    for name in &args.rest {
        let Some(image) = images::find(name)? else {
            eprintln!("Error response from daemon: No such image: {name}");
            failed = true;
            continue;
        };
        if !force && let Some(user) = machine_made_from(&image.id)? {
            eprintln!(
                "Error response from daemon: conflict: unable to remove repository reference \"{name}\" - container {user} is using its referenced image {}",
                image.id
            );
            failed = true;
            continue;
        }
        images::remove(name)?;
        println!("Untagged: {name}");
    }
    if failed {
        std::process::exit(1);
    }
    Ok(())
}

fn machine_made_from(id: &str) -> Result<Option<String>> {
    let Ok(folders) = std::fs::read_dir(paths::home().join("machines")) else { return Ok(None) };
    for folder in folders.flatten() {
        if let Some(config) = machines::load(&folder.file_name().to_string_lossy())?
            && config.image_id == id
        {
            return Ok(Some(config.name));
        }
    }
    Ok(None)
}

pub fn rm(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    let force = args.has(&["-f", "--force"]);
    for name in &args.rest {
        let Some(config) = machines::load(name)? else {
            if force {
                continue;
            }
            no_such_container(name)
        };
        if machines::running(&config) {
            if !force {
                eprintln!(
                    "Error response from daemon: cannot remove container \"/{name}\": container is running: stop the container before removing or force remove"
                );
                std::process::exit(1);
            }
            machines::stop(&config, 0)?;
        }
        std::fs::remove_dir_all(machines::dir(name))?;
        println!("{name}");
    }
    Ok(())
}

pub fn volume(args: &[String]) -> Result<()> {
    let (what, rest) = args.split_first().context("volume needs a command")?;
    if what != "rm" && what != "remove" {
        bail!("volume {what} is not supported");
    }
    let args = Args::parse(rest, &[])?;
    let force = args.has(&["-f", "--force"]);
    for volume in &args.rest {
        let disk = machines::volume_disk(volume);
        if !machines::valid_name(volume) || !disk.is_file() {
            if force {
                continue;
            }
            eprintln!("Error response from daemon: get {volume}: no such volume");
            std::process::exit(1);
        }
        if in_use(volume)? {
            eprintln!("Error response from daemon: remove {volume}: volume is in use");
            std::process::exit(1);
        }
        std::fs::remove_file(disk)?;
        println!("{volume}");
    }
    Ok(())
}

/// Whether a running machine has the volume mounted.
fn in_use(volume: &str) -> Result<bool> {
    let Ok(folders) = std::fs::read_dir(crate::paths::home().join("machines")) else { return Ok(false) };
    for entry in folders.filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(config) = machines::load(&name)?
            && config.volumes.iter().any(|(v, _)| v == volume)
            && machines::running(&config)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn inspect(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--type", "--format", "-f"])?;
    if let Some(kind) = args.one(&["--type"]).filter(|t| t != "container") {
        bail!("inspect --type {kind} is not supported");
    }
    let format = args.one(&["--format", "-f"]).context("inspect needs --format")?;
    for name in &args.rest {
        let Some(config) = machines::load(name)? else { no_such_container(name) };
        let running = machines::running(&config);
        let text = format
            .replace("{{.State.Running}}", if running { "true" } else { "false" })
            .replace("{{.State.Status}}", if running { "running" } else { "exited" })
            .replace("{{.Config.Image}}", &config.image)
            .replace("{{.Image}}", &config.image_id)
            .replace("{{.Name}}", &format!("/{}", config.name))
            .replace("{{.Id}}", &config.id);
        if text.contains("{{") {
            bail!("the format {format} is not supported");
        }
        println!("{text}");
    }
    Ok(())
}

pub fn exec(args: &[String]) -> Result<i32> {
    let args = Args::parse(args, &["-w", "--workdir", "-e", "--env", "-u", "--user"])?;
    let (name, argv) = args.rest.split_first().context("exec needs a container and a command")?;
    if argv.is_empty() {
        bail!("exec needs a command");
    }
    if args.one(&["-u", "--user"]).is_some_and(|u| u != "root" && u != "0") {
        bail!("exec --user is not supported");
    }
    let Some(config) = machines::load(name)? else { no_such_container(name) };
    let Some(mut stream) = machines::connect(&config) else { not_running(&config) };
    let mut env = config.env.clone();
    for pair in args.all(&["-e", "--env"]) {
        let key = pair.split_once('=').map(|(k, _)| k.to_string()).unwrap_or(pair.clone());
        env.retain(|e| e.split_once('=').map(|(k, _)| k) != Some(key.as_str()));
        if pair.contains('=') {
            env.push(pair);
        }
    }
    let input = args.has(&["-i", "--interactive", "-it", "-ti"]);
    let cwd = args.one(&["-w", "--workdir"]).unwrap_or_else(|| config.workdir.clone());
    machines::send(&mut stream, &Control::Exec(Exec { argv: argv.to_vec(), env, cwd, stdin: input }))?;
    if input {
        let mut to = stream.try_clone()?;
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = write_frame(&mut to, frame::STDIN_END, &[]);
                        return;
                    }
                    Ok(n) => {
                        if write_frame(&mut to, frame::STDIN, &buf[..n]).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
    let mut stdout = std::io::stdout().lock();
    let mut stderr = std::io::stderr();
    loop {
        match read_frame(&mut stream)? {
            Some((frame::STDOUT, bytes)) => {
                stdout.write_all(&bytes)?;
                stdout.flush()?;
            }
            Some((frame::STDERR, bytes)) => {
                stderr.write_all(&bytes)?;
            }
            Some((frame::EXIT, code)) => {
                return Ok(i32::from_be_bytes(code.try_into().map_err(|_| anyhow!("a broken exit frame"))?));
            }
            Some((frame::FAILED, why)) => {
                let why = String::from_utf8_lossy(&why);
                eprintln!("OCI runtime exec failed: {why}");
                return Ok(if why.contains("No such file") { 127 } else { 126 });
            }
            Some(_) => {}
            None => bail!("the machine stopped while the command ran"),
        }
    }
}
