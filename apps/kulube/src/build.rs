//! Building an image from a Dockerfile: the base image's disk is cloned, a machine boots with it as its root and the
//! internet through the host, and each step runs there through the agent. The disk it leaves is the image.

use crate::dockerfile::{self, Step, substitute};
use crate::guest::Guest;
use crate::images::{self, Image};
use crate::oci::{Config, hex};
use crate::{base, disk, initramfs, paths, vm};
use anyhow::{Context, Result, anyhow, bail};
use kulube_protocol::Exec;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_PATH: &str = "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub struct Request<'a> {
    pub context: &'a Path,
    pub tag: &'a str,
    pub memory_mb: u64,
    pub cpus: usize,
}

/// Builds the image and returns its id.
pub fn build(request: &Request) -> Result<String> {
    let text = std::fs::read_to_string(request.context.join("Dockerfile")).context("no Dockerfile in the context")?;
    let file = dockerfile::parse(&text)?;
    eprintln!("kulube: FROM {}", file.from);
    let base = base::get(&file.from)?;
    let id = format!("sha256:{}", identity(&base.pulled.digest, &text, request.context)?);
    if images::by_id(&id)?.is_some() {
        eprintln!("kulube: the same base, Dockerfile and files made {id} before; it is named {}", request.tag);
        images::name(&id, request.tag)?;
        return Ok(id);
    }

    let scratch = base::tempfile_dir()?;
    let disk = scratch.join(format!("disk.{}", disk::EXT));
    disk::clone(&base.disk, &disk)?;
    let initrd = scratch.join("initrd.cpio");
    initramfs::write_with_agent(&paths::agent()?, &initrd)?;
    let result = run_steps(request, &file, base.pulled.config.clone(), &initrd, &disk);
    let config = match result {
        Ok(config) => config,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&scratch);
            return Err(e);
        }
    };
    let created = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let image = Image { id: id.clone(), base: base.pulled.digest.clone(), config, created };
    images::keep(&image, &disk, request.tag)?;
    let _ = std::fs::remove_dir_all(&scratch);
    Ok(id)
}

fn run_steps(
    request: &Request,
    file: &dockerfile::Dockerfile,
    mut config: Config,
    initrd: &Path,
    disk: &Path,
) -> Result<Config> {
    let kernel = paths::kernel()?;
    let disks = [vm::Disk { path: disk, read_only: false }];
    let spec = vm::Spec {
        kernel: &kernel,
        initrd,
        command_line: &vm::command_line(1, &format!("ip=dhcp kulube.root={} kulube.shm=1g", vm::disk_name(0))),
        memory_mb: request.memory_mb,
        cpus: request.cpus,
        disks: &disks,
        network: true,
        mac: None,
    };
    let machine = vm::Machine::new(&spec)?;
    machine.start()?;
    let guest = match Guest::wait(&machine, Duration::from_secs(60)) {
        Ok(guest) => guest,
        Err(e) => {
            let _ = machine.stop();
            return Err(e);
        }
    };
    let mut args: BTreeMap<String, String> = BTreeMap::new();
    let total = file.steps.len();
    for (index, (line, step)) in file.steps.iter().enumerate() {
        eprintln!("kulube: step {}/{total}: {}", index + 1, first_line(line));
        let done = apply(&guest, request.context, step, &mut config, &mut args);
        if let Err(e) = done {
            let _ = guest.shut_down();
            return Err(e.context(format!("step {} failed: {}", index + 1, first_line(line))));
        }
    }
    guest.shut_down()?;
    Ok(config)
}

fn apply(
    guest: &Guest,
    context: &Path,
    step: &Step,
    config: &mut Config,
    args: &mut BTreeMap<String, String>,
) -> Result<()> {
    let values = variables(config, args);
    let workdir = config.working_dir.clone().filter(|w| !w.is_empty()).unwrap_or_else(|| "/".into());
    match step {
        Step::Arg(name, value) => {
            args.insert(name.clone(), value.clone().unwrap_or_default());
        }
        Step::Env(pairs) => {
            let env = config.env.get_or_insert_with(Vec::new);
            for (key, value) in pairs {
                let value = substitute(value, &values);
                env.retain(|e| e.split_once('=').map(|(k, _)| k) != Some(key));
                env.push(format!("{key}={value}"));
            }
        }
        Step::Label(pairs) => {
            let labels = config.labels.get_or_insert_with(BTreeMap::new);
            for (key, value) in pairs {
                labels.insert(key.clone(), substitute(value, &values));
            }
        }
        Step::Cmd(argv) => config.cmd = Some(argv.clone()),
        Step::Entrypoint(argv) => config.entrypoint = Some(argv.clone()),
        Step::Workdir(path) => {
            let path = absolute(&workdir, &substitute(path, &values));
            guest.run(exec(vec!["mkdir".into(), "-p".into(), path.clone()], config, args, "/"), None)?;
            config.working_dir = Some(path);
        }
        Step::Run(argv) => guest.run(exec(argv.clone(), config, args, &workdir), None)?,
        Step::Copy { sources, dest } => {
            let dest = absolute(&workdir, &substitute(dest, &values));
            for source in sources {
                let (archive, into) = copy_archive(context, &substitute(source, &values), &dest)?;
                // GNU tar keeps a folder that is a link (merged /usr) and the folders it finds; busybox tar, as in
                // Alpine, knows neither option and keeps both anyway.
                let script = "mkdir -p \"$1\" && if tar --version 2>/dev/null | grep -q GNU; \
                              then tar -x -p --keep-directory-symlink --no-overwrite-dir -f - -C \"$1\"; \
                              else tar -x -p -f - -C \"$1\"; fi";
                let argv = vec!["/bin/sh".into(), "-c".into(), script.into(), "sh".into(), into];
                guest.run(exec(argv, config, args, "/"), Some(Box::new(std::io::Cursor::new(archive))))?;
            }
        }
    }
    Ok(())
}

/// The environment a step's process gets: the image's, then the build arguments, as Docker gives them to `RUN`.
fn exec(argv: Vec<String>, config: &Config, args: &BTreeMap<String, String>, cwd: &str) -> Exec {
    let mut env: Vec<String> = config.env.clone().unwrap_or_default();
    let has = |env: &[String], key: &str| env.iter().any(|e| e.split_once('=').is_some_and(|(k, _)| k == key));
    for (key, value) in args {
        if !has(&env, key) {
            env.push(format!("{key}={value}"));
        }
    }
    if !has(&env, "PATH") {
        env.push(DEFAULT_PATH.into());
    }
    if !has(&env, "HOME") {
        env.push("HOME=/root".into());
    }
    Exec { argv, env, cwd: cwd.into(), ..Exec::default() }
}

fn variables(config: &Config, args: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut values = args.clone();
    for pair in config.env.iter().flatten() {
        if let Some((k, v)) = pair.split_once('=') {
            values.insert(k.into(), v.into());
        }
    }
    values
}

fn absolute(workdir: &str, path: &str) -> String {
    if path.starts_with('/') { path.to_string() } else { format!("{}/{path}", workdir.trim_end_matches('/')) }
}

/// A tar archive of one `COPY` source, owned by root, and the folder in the machine it unpacks into. A folder's
/// contents go into the destination; a file goes into it when the destination ends with `/`, or becomes it otherwise.
fn copy_archive(context: &Path, source: &str, dest: &str) -> Result<(Vec<u8>, String)> {
    let path = context.join(source.trim_start_matches('/'));
    let context = context.canonicalize()?;
    let real = path.canonicalize().with_context(|| format!("COPY {source}: not in the context"))?;
    if !real.starts_with(&context) {
        bail!("COPY {source} reaches outside the context");
    }
    let mut builder = tar::Builder::new(Vec::new());
    builder.mode(tar::HeaderMode::Deterministic);
    builder.follow_symlinks(false);
    let into = if real.is_dir() {
        builder.append_dir_all(".", &real)?;
        dest.to_string()
    } else {
        let name = real.file_name().ok_or_else(|| anyhow!("COPY {source}: no file name"))?;
        let (folder, file_name) = if dest.ends_with('/') {
            (dest.trim_end_matches('/').to_string(), PathBuf::from(name))
        } else {
            let (folder, file) = dest.rsplit_once('/').unwrap_or(("", dest));
            (folder.to_string(), PathBuf::from(file))
        };
        builder.append_path_with_name(&real, file_name)?;
        if folder.is_empty() { "/".into() } else { folder }
    };
    Ok((as_docker_on_windows(builder.into_inner()?)?, into))
}

/// Windows files carry no execute bit, so every file of a context packed there would lose it and a copied script
/// would not run. Docker gives every file it sends from Windows `rwxr-xr-x` for this reason; kulube does the same.
#[cfg(windows)]
fn as_docker_on_windows(archive: Vec<u8>) -> Result<Vec<u8>> {
    let mut out = tar::Builder::new(Vec::new());
    for entry in tar::Archive::new(archive.as_slice()).entries()? {
        let entry = entry?;
        let path = entry.path()?.into_owned();
        let mut header = entry.header().clone();
        header.set_mode(0o755);
        match entry.link_name()? {
            Some(target) => out.append_link(&mut header, &path, target.into_owned())?,
            None => out.append_data(&mut header, &path, entry)?,
        }
    }
    Ok(out.into_inner()?)
}

#[cfg(not(windows))]
fn as_docker_on_windows(archive: Vec<u8>) -> Result<Vec<u8>> {
    Ok(archive)
}

/// A hash of what the image is made from: the base, the Dockerfile and every file of the context.
fn identity(base: &str, dockerfile: &str, context: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(base.as_bytes());
    hasher.update(dockerfile.as_bytes());
    let mut files = Vec::new();
    collect(context, context, &mut files)?;
    files.sort();
    for (name, bytes) in files {
        hasher.update(name.as_bytes());
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(&bytes);
    }
    Ok(hex(&hasher.finalize()))
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = std::fs::symlink_metadata(&path)?;
        let name = path.strip_prefix(root)?.to_string_lossy().into_owned();
        if meta.is_dir() {
            collect(root, &path, out)?;
        } else if meta.file_type().is_symlink() {
            out.push((name, std::fs::read_link(&path)?.to_string_lossy().into_owned().into_bytes()));
        } else {
            out.push((name, std::fs::read(&path)?));
        }
    }
    Ok(())
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or("");
    if line.chars().count() > 100 { format!("{}…", line.chars().take(100).collect::<String>()) } else { line.into() }
}
