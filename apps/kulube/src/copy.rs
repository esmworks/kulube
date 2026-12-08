//! Files between the host and a running container, as tar archives the agent makes and unpacks: `docker cp` here, and
//! the Engine API's archive routes.

use crate::args::Args;
use crate::engine;
use crate::machines::{self, Config, Control};
use crate::refusal::Refusal;
use anyhow::{Context, Result, anyhow, bail};
use kulube_protocol::{PathStat, Request, frame, read_frame, write_frame};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

fn open(config: &Config, request: Request) -> Result<crate::local::UnixStream> {
    let mut stream = engine::connect(config)?;
    machines::send(&mut stream, &Control::Files { request })?;
    Ok(stream)
}

/// Reads the agent's answer: output frames go to `out`, and the exit or the failure ends it.
fn answer(stream: &mut crate::local::UnixStream, out: &mut dyn Write) -> Result<()> {
    loop {
        match read_frame(stream)? {
            Some((frame::STDOUT, bytes)) => out.write_all(&bytes)?,
            Some((frame::EXIT, _)) => return Ok(()),
            Some((frame::FAILED, why)) => bail!("{}", String::from_utf8_lossy(&why)),
            Some(_) => {}
            None => bail!("the machine stopped during the copy"),
        }
    }
}

/// What is at a path in the container; an error naming the path when nothing is there.
pub fn stat(config: &Config, path: &str) -> Result<PathStat> {
    let mut stream = open(config, Request::Stat { path: path.to_string() })?;
    let mut json = Vec::new();
    if let Err(e) = answer(&mut stream, &mut json) {
        if e.to_string().contains("No such file") {
            return Err(Refusal::NoSuchPath(config.name.clone(), path.to_string()).into());
        }
        return Err(e);
    }
    Ok(serde_json::from_slice(&json)?)
}

/// What is at a path in the container, as a tar archive written to `out`.
pub fn archive(config: &Config, path: &str, out: &mut dyn Write) -> Result<()> {
    let mut stream = open(config, Request::Archive { path: path.to_string() })?;
    answer(&mut stream, out)
}

/// Unpacks the tar archive `input` gives into the container's folder at `path`.
pub fn extract(config: &Config, path: &str, input: &mut dyn Read) -> Result<()> {
    let mut stream = open(config, Request::Extract { path: path.to_string() })?;
    let mut to = stream.try_clone()?;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            write_frame(&mut to, frame::STDIN_END, &[])?;
            break;
        }
        let data = buf.get(..n).context("the input read more than its buffer")?;
        write_frame(&mut to, frame::STDIN, data)?;
    }
    answer(&mut stream, &mut std::io::sink())
}

pub fn is_dir(stat: &PathStat) -> bool {
    stat.mode & 0o170000 == 0o040000
}

/// `cp CONTAINER:PATH DEST` or `cp SOURCE CONTAINER:PATH`, as docker copies: into a folder that is there, or to a new
/// name where nothing is.
pub fn cp(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &[])?;
    let [from, to] = args.rest.as_slice() else { bail!("cp needs a source and a destination") };
    match (
        from.split_once(':').filter(|(c, _)| !c.is_empty() && !c.contains('/')),
        to.split_once(':').filter(|(c, _)| !c.is_empty() && !c.contains('/')),
    ) {
        (Some((name, path)), None) => out_of(&engine::find(name)?, path, Path::new(to)),
        (None, Some((name, path))) => into(Path::new(from), &engine::find(name)?, path),
        _ => bail!("cp copies between the host and a container: one of the two must be CONTAINER:PATH"),
    }
}

fn out_of(config: &Config, path: &str, dest: &Path) -> Result<()> {
    let source = stat(config, path)?;
    let mut tar = Vec::new();
    archive(config, path, &mut tar)?;
    let (folder, rename) = if dest.is_dir() {
        (dest.to_path_buf(), None)
    } else {
        let parent = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if !parent.is_dir() {
            bail!("{} is not a folder", parent.display());
        }
        (parent.to_path_buf(), Some(dest.file_name().context("the destination has no name")?.to_owned()))
    };
    let scratch = folder.join(format!(".kulube-cp-{}", std::process::id()));
    std::fs::create_dir_all(&scratch)?;
    let unpacked = tar::Archive::new(&tar[..]).unpack(&scratch);
    let moved = unpacked.map_err(anyhow::Error::from).and_then(|()| {
        let name = rename.unwrap_or_else(|| source.name.clone().into());
        let target = folder.join(name);
        if target.is_dir() && is_dir(&source) {
            merge(&scratch.join(&source.name), &target)
        } else {
            std::fs::rename(scratch.join(&source.name), &target).map_err(Into::into)
        }
    });
    let _ = std::fs::remove_dir_all(&scratch);
    moved
}

/// Moves what is in `from` into the folder `to`, over what is there.
fn merge(from: &Path, to: &Path) -> Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() && target.is_dir() {
            merge(&entry.path(), &target)?;
        } else {
            if target.is_dir() {
                std::fs::remove_dir_all(&target)?;
            } else if target.exists() {
                std::fs::remove_file(&target)?;
            }
            std::fs::rename(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn into(source: &Path, config: &Config, path: &str) -> Result<()> {
    let meta = std::fs::symlink_metadata(source).with_context(|| format!("{} cannot be read", source.display()))?;
    let (folder, name) = match stat(config, path) {
        Ok(target) if is_dir(&target) => {
            let name = source.file_name().ok_or_else(|| anyhow!("{} has no name", source.display()))?;
            (path.to_string(), name.to_string_lossy().into_owned())
        }
        Ok(_) if meta.is_dir() => bail!("cannot copy a folder over the file {path}"),
        _ => {
            let target = PathBuf::from(path);
            let parent = target.parent().map(|p| p.to_string_lossy().into_owned()).filter(|p| !p.is_empty());
            let name = target.file_name().ok_or_else(|| anyhow!("{path} has no name"))?;
            (parent.unwrap_or_else(|| "/".into()), name.to_string_lossy().into_owned())
        }
    };
    let mut builder = tar::Builder::new(Vec::new());
    builder.follow_symlinks(false);
    if meta.is_dir() {
        builder.append_dir_all(&name, source)?;
    } else {
        builder.append_path_with_name(source, &name)?;
    }
    let tar = builder.into_inner()?;
    extract(config, &folder, &mut &tar[..])
}
