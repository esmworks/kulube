//! kulube: bot computers as small Linux virtual machines.

#[cfg(target_os = "macos")]
mod base;
#[cfg(target_os = "macos")]
mod build;
#[cfg(target_os = "macos")]
mod daemon;
#[cfg(target_os = "macos")]
mod docker;
mod dockerfile;
#[cfg(target_os = "macos")]
mod guest;
mod images;
mod initramfs;
#[cfg(target_os = "macos")]
mod machines;
mod oci;
#[cfg(target_os = "macos")]
mod once;
mod paths;
#[cfg(target_os = "macos")]
mod reclaim;
mod rootfs;
#[cfg(target_os = "macos")]
mod selftest;
#[cfg(target_os = "macos")]
mod vm;

const USAGE: &str = "usage:
  kulube pull IMAGE        pull an image's layers and list what it holds
  kulube base IMAGE        make (or find) the ext4 disk an image's builds start from
  kulube build [--pull] --tag TAG [--memory MB] [--cpus N] DIR
                           build an image from DIR/Dockerfile
  kulube image inspect --format FORMAT IMAGE
                           {{.Id}} or {{index .Config.Labels \"KEY\"}}
  kulube run -d --name NAME [--label K=V] [--network bridge|none] [-v VOLUME:/FOLDER] [--hostname H]
             [--memory 2g] [--cpus N] [--shm-size 1g] [-e K=V] IMAGE [COMMAND...]
                           make a machine and start it in the background, as `docker run -d`
  kulube start NAME | stop [--time N] NAME | rm [-f] NAME
  kulube inspect --type container --format '{{.State.Running}} {{.Config.Image}}' NAME
  kulube exec [-i] [-w FOLDER] [-e K=V] NAME COMMAND...
  kulube volume rm [--force] VOLUME
  kulube rmi [-f] IMAGE...                 (also: kulube image rm)
  kulube reclaim NAME                      give the memory the guest does not use back to the Mac now
  kulube version [--format '{{.Server.Version}}']
  kulube run-once IMAGE [COMMAND...]
                           run one command in a throwaway machine made from IMAGE
  kulube selftest IMAGE    check the agent on one machine that stays up

KULUBE_KERNEL, KULUBE_AGENT and KULUBE_HOME name the kernel, the agent and the data folder.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]);
    let done = match args.first().map(String::as_str) {
        #[cfg(target_os = "macos")]
        Some("base") => make_base(rest),
        #[cfg(target_os = "macos")]
        Some("build") => build(rest),
        #[cfg(target_os = "macos")]
        Some("selftest") => selftest::run(rest),
        #[cfg(target_os = "macos")]
        Some("run-once") => once::run(rest).map(|code| std::process::exit(code)),
        #[cfg(target_os = "macos")]
        Some("run") => docker::run(rest),
        #[cfg(target_os = "macos")]
        Some("start") => docker::start(rest),
        #[cfg(target_os = "macos")]
        Some("stop") => docker::stop(rest),
        #[cfg(target_os = "macos")]
        Some("rm") => docker::rm(rest),
        #[cfg(target_os = "macos")]
        Some("inspect") => docker::inspect(rest),
        #[cfg(target_os = "macos")]
        Some("exec") => docker::exec(rest).map(|code| std::process::exit(code)),
        #[cfg(target_os = "macos")]
        Some("volume") => docker::volume(rest),
        #[cfg(target_os = "macos")]
        #[cfg(target_os = "macos")]
        Some("reclaim") => docker::reclaim(rest),
        #[cfg(target_os = "macos")]
        Some("machine-process") => daemon::run(rest.first().map(String::as_str).unwrap_or("")),
        Some("version") => docker::version(rest),
        Some("image") if rest.first().map(String::as_str) == Some("inspect") => inspect(&rest[1..]),
        #[cfg(target_os = "macos")]
        Some("image") if rest.first().map(String::as_str) == Some("rm") => docker::rmi(&rest[1..]),
        #[cfg(target_os = "macos")]
        Some("rmi") => docker::rmi(rest),
        Some("pull") => pull(rest),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = done {
        eprintln!("kulube: {e:#}");
        std::process::exit(1);
    }
}

fn pull(args: &[String]) -> anyhow::Result<()> {
    let text = args.first().map(String::as_str).unwrap_or("debian:bookworm-slim");
    let reference = oci::Reference::parse(text)?;
    let pulled = oci::pull(&reference, &paths::home().join("blobs"))?;
    let tree = rootfs::Tree::from_layers(&pulled.layers)?;
    println!("{text}: {} ({} layers, {} entries)", pulled.digest, pulled.layers.len(), tree.len());
    println!("config: {}", serde_json::to_string(&pulled.config)?);
    if tree.dropped_xattrs > 0 {
        println!("extended attributes a ramdisk cannot carry: {}", tree.dropped_xattrs);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn make_base(args: &[String]) -> anyhow::Result<()> {
    let text = args.first().map(String::as_str).unwrap_or("debian:bookworm-slim");
    let began = std::time::Instant::now();
    let base = base::get(text)?;
    println!("{text}: {} in {:.1} s", base.disk.display(), began.elapsed().as_secs_f64());
    Ok(())
}

/// The value of `--name VALUE` (or `-n VALUE` when `short` is given), and whether a bare flag is there.
fn flag(args: &[String], long: &str, short: Option<&str>) -> Option<String> {
    let at = args.iter().position(|a| a == long || Some(a.as_str()) == short)?;
    args.get(at + 1).cloned()
}

#[cfg(target_os = "macos")]
fn build(args: &[String]) -> anyhow::Result<()> {
    use anyhow::Context;
    let tag = flag(args, "--tag", Some("-t")).context("--tag is needed")?;
    let memory_mb = flag(args, "--memory", None).map_or(Ok(4096), |v| v.parse()).context("--memory")?;
    let cpus = flag(args, "--cpus", None).map_or(Ok(4), |v| v.parse()).context("--cpus")?;
    let context = args.last().filter(|a| !a.starts_with('-')).context("the build needs a folder")?;
    let began = std::time::Instant::now();
    let request = build::Request { context: std::path::Path::new(context), tag: &tag, memory_mb, cpus };
    let id = build::build(&request)?;
    eprintln!("kulube: built {tag} in {:.0} s", began.elapsed().as_secs_f64());
    println!("{id}");
    Ok(())
}

fn inspect(args: &[String]) -> anyhow::Result<()> {
    use anyhow::{Context, bail};
    let format = flag(args, "--format", Some("-f")).context("--format is needed")?;
    let name = args.last().context("image inspect needs an image")?;
    let Some(image) = images::find(name)? else {
        eprintln!("Error: No such image: {name}");
        std::process::exit(1);
    };
    let format = format.trim();
    if format == "{{.Id}}" {
        println!("{}", image.id);
        return Ok(());
    }
    let label = format.strip_prefix("{{index .Config.Labels \"").and_then(|rest| rest.strip_suffix("\"}}"));
    match label {
        Some(key) => {
            println!("{}", image.config.labels.as_ref().and_then(|l| l.get(key)).map(String::as_str).unwrap_or(""))
        }
        None => bail!("the format {format} is not supported"),
    }
    Ok(())
}
