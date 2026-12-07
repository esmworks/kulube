//! The docker commands that make, run and remove containers and volumes, answered the way docker answers them: the same
//! flags, the same output and, through `crate::refusal`, the same error words that programs driving docker match on
//! ("Error response from daemon", "No such container", "is not running").

use crate::args::Args;
use crate::engine::{self, Create};
use crate::machines::{self, Control};
use crate::paths;
use crate::refusal::{self, Refusal};
use anyhow::{Context, Result, anyhow, bail};
use kulube_protocol::{Exec, frame, read_frame, write_frame};
use std::io::{Read, Write};

/// The version, once kulube can make machines: the question a caller asks to learn whether the engine is there, as
/// `docker version` fails while docker's daemon is down.
pub fn version(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--format", "-f"])?;
    crate::vm::Machine::check()?;
    paths::kernel()?;
    paths::agent()?;
    let version = env!("CARGO_PKG_VERSION");
    match args.one(&["--format", "-f"]).as_deref().map(str::trim) {
        None | Some("{{.Server.Version}}") | Some("{{.Client.Version}}") => println!("{version}"),
        Some(other) => bail!("the format {other} is not supported"),
    }
    Ok(())
}

/// The flags of `run` and `create` that take a value.
pub const RUN_VALUES: &[&str] = &[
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
    "--entrypoint",
];

/// What `run` and `create` were asked to make, from their flags.
pub fn create_spec(args: &Args) -> Result<Create> {
    let (image, command) = args.rest.split_first().context("an image is needed")?;
    let mut env = Vec::new();
    for pair in args.all(&["-e", "--env"]) {
        env.push(if pair.contains('=') { pair } else { format!("{pair}={}", std::env::var(&pair).unwrap_or_default()) });
    }
    let mut volumes = Vec::new();
    for spec in args.all(&["-v", "--volume"]) {
        let (volume, folder) =
            spec.split_once(':').with_context(|| format!("-v {spec}: a volume name and a folder"))?;
        let folder = folder.split(':').next().unwrap_or(folder);
        if volume.starts_with('/') || volume.starts_with('.') {
            bail!("-v {spec}: only named volumes are supported, not folders of the host");
        }
        volumes.push((volume.to_string(), folder.to_string()));
    }
    let labels = args.all(&["--label", "-l"]).into_iter().map(|l| match l.split_once('=') {
        Some((k, v)) => (k.to_string(), v.to_string()),
        None => (l, String::new()),
    });
    Ok(Create {
        name: args.one(&["--name"]),
        image: image.clone(),
        command: (!command.is_empty()).then(|| command.to_vec()),
        entrypoint: args.one(&["--entrypoint"]).map(|e| if e.is_empty() { Vec::new() } else { vec![e] }),
        env,
        labels: labels.collect(),
        hostname: args.one(&["--hostname", "-h"]),
        memory_mb: args.one(&["--memory", "-m"]).map(|m| machines::megabytes(&m)).transpose()?,
        cpus: args.one(&["--cpus"]).map(|c| engine::cpus(&c)).transpose()?,
        shm: args.one(&["--shm-size"]),
        network: !matches!(args.one(&["--network", "--net"]).as_deref(), Some("none")),
        workdir: args.one(&["-w", "--workdir"]),
        volumes,
    })
}

pub fn run(args: &[String]) -> Result<()> {
    let args = Args::parse(args, RUN_VALUES)?;
    let unsupported: Vec<&String> = args
        .switches
        .iter()
        .filter(|s| !["-d", "--detach", "--init", "--rm", "-i", "-t", "-it"].contains(&s.as_str()))
        .collect();
    if let Some(flag) = unsupported.first() {
        bail!("{flag} is not supported");
    }
    let config = engine::create(create_spec(&args)?)?;
    if let Err(e) = engine::start(&config) {
        let _ = std::fs::remove_dir_all(machines::dir(&config.name));
        return Err(e);
    }
    println!("{}", config.id);
    Ok(())
}

/// Runs `each` for every name, as docker does when given several: a refusal is said and the rest still run, and the
/// command fails at the end.
fn for_each(names: &[String], mut each: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let mut failed = None;
    for name in names {
        if let Err(e) = each(name) {
            match refusal::of(&e) {
                Some(refusal) => {
                    eprintln!("Error response from daemon: {refusal}");
                    failed = Some(refusal.exit_code());
                }
                None => return Err(e),
            }
        }
    }
    match failed {
        Some(code) => std::process::exit(code),
        None => Ok(()),
    }
}

pub fn start(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    for_each(&args.rest, |name| {
        engine::start(&engine::find(name)?)?;
        println!("{name}");
        Ok(())
    })
}

pub fn stop(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--time", "-t", "--signal", "-s"])?;
    let grace: u32 = args.one(&["--time", "-t"]).map_or(Ok(10), |t| t.parse()).context("--time")?;
    for_each(&args.rest, |name| {
        engine::stop(&engine::find(name)?, grace)?;
        println!("{name}");
        Ok(())
    })
}

pub fn reclaim(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    for_each(&args.rest, |name| {
        let mut stream = engine::connect(&engine::find(name)?)?;
        machines::send(&mut stream, &Control::Reclaim)?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        print!("{name}: {answer}");
        Ok(())
    })
}

/// `rmi` and `image rm`.
pub fn rmi(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    let force = args.has(&["-f", "--force"]);
    for_each(&args.rest, |name| {
        engine::remove_image(name, force)?;
        println!("Untagged: {name}");
        Ok(())
    })
}

pub fn rm(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    let force = args.has(&["-f", "--force"]);
    for_each(&args.rest, |name| {
        let config = match engine::find(name) {
            Err(e) if force && matches!(refusal::of(&e), Some(Refusal::NoSuchContainer(_))) => return Ok(()),
            found => found?,
        };
        engine::remove(&config, force)?;
        println!("{name}");
        Ok(())
    })
}

pub fn volume(args: &[String]) -> Result<()> {
    let (what, rest) = args.split_first().context("volume needs a command")?;
    if what != "rm" && what != "remove" {
        bail!("volume {what} is not supported");
    }
    let args = Args::parse(rest, &[])?;
    let force = args.has(&["-f", "--force"]);
    for_each(&args.rest, |volume| {
        match engine::remove_volume(volume) {
            Err(e) if force && matches!(refusal::of(&e), Some(Refusal::NoSuchVolume(_))) => return Ok(()),
            done => done?,
        }
        println!("{volume}");
        Ok(())
    })
}

pub fn inspect(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--type", "--format", "-f"])?;
    if let Some(kind) = args.one(&["--type"]).filter(|t| t != "container") {
        bail!("inspect --type {kind} is not supported");
    }
    let format = args.one(&["--format", "-f"]).context("inspect needs --format")?;
    for_each(&args.rest, |name| {
        let config = engine::find(name)?;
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
        Ok(())
    })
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
    let config = engine::find(name)?;
    let mut stream = engine::connect(&config)?;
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
