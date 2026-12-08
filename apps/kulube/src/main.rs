//! kulube: bot computers as small Linux virtual machines.

mod apart;
mod api;
mod arch;
mod args;
mod attach;
mod base;
mod build;
mod copy;
mod daemon;
mod defaults;
mod disk;
mod docker;
mod dockerfile;
mod engine;
mod guest;
mod images;
mod initramfs;
mod listing;
mod local;
mod machines;
mod neighbors;
mod oci;
mod once;
mod output;
mod paths;
mod ports;
mod reclaim;
mod refusal;
mod rootfs;
mod selftest;
mod terminal;
mod times;
mod vm;

const USAGE: &str = "usage:
  kulube serve [--socket PATH]
                           serve docker's Engine API, for docker's command line and compose
                           (DOCKER_HOST=unix://PATH; DOCKER_BUILDKIT=0 for docker build)
  kulube run [-d] [-i] [-t] [--rm] [--name NAME] [--network NETWORK] [-p [IP:]HOST:PORT] [-v VOLUME:/FOLDER]
             [-e K=V] [-w FOLDER] [--label K=V] [--hostname H] [--memory 2g] [--cpus N] [--pids-limit N]
             [--shm-size 1g] [--entrypoint PROGRAM] IMAGE [COMMAND...]
                           make a container and start it, as `docker run`
  kulube create ...        make a container without starting it; the flags of run
  kulube start [-a] NAME | stop [--time N] NAME | rm [-f] NAME | wait NAME | attach NAME
  kulube ps [-a] [-q] [--filter K=V] [--format FORMAT]
  kulube logs [-f] [-t] [--tail N] [--since T] [--until T] NAME
  kulube exec [-i] [-t] [-w FOLDER] [-e K=V] [-u USER] NAME COMMAND...
  kulube cp NAME:PATH PATH | cp PATH NAME:PATH
  kulube inspect [--type container|image] [--format FORMAT] NAME
  kulube images [-q] [--format FORMAT] | tag IMAGE TAG | rmi [-f] IMAGE...
  kulube pull IMAGE        pull an image's layers and list what it holds
  kulube build [--pull] --tag TAG [--memory MB] [--cpus N] DIR
                           build an image from DIR/Dockerfile
  kulube image inspect --format FORMAT IMAGE
  kulube volume rm [--force] VOLUME
  kulube reclaim NAME      give the memory the guest does not use back to the host now
  kulube version [--format '{{.Server.Version}}']
  kulube base IMAGE        make (or find) the ext4 disk an image's builds start from
  kulube run-once IMAGE [COMMAND...]
                           run one command in a throwaway machine made from IMAGE
  kulube selftest IMAGE    check the agent on one machine that stays up

Networks are made with docker's command line through kulube serve: docker network create NAME.
KULUBE_KERNEL, KULUBE_AGENT and KULUBE_HOME name the kernel, the agent and the data folder.";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or(&[]);
    // What follows a subcommand's own word, as in `image ls ARGS`.
    let after = rest.get(1..).unwrap_or(&[]);
    if matches!(args.first().map(String::as_str), Some("help" | "--help" | "-h")) {
        println!("{USAGE}");
        return;
    }
    let done = match args.first().map(String::as_str) {
        Some("base") => make_base(rest),
        Some("build") => build(rest),
        Some("selftest") => selftest::run(rest),
        Some("run-once") => once::run(rest).map(|code| std::process::exit(code)),
        Some("run") => docker::run(rest).map(|code| std::process::exit(code)),
        Some("create") => docker::create(rest),
        Some("start") => docker::start(rest).map(|code| std::process::exit(code)),
        Some("ps") => listing::ps(rest),
        Some("container") if rest.first().is_some_and(|w| w == "ls" || w == "list" || w == "ps") => listing::ps(after),
        Some("images") => listing::images(rest),
        Some("image") if rest.first().is_some_and(|w| w == "ls" || w == "list") => listing::images(after),
        Some("tag") => listing::tag(rest),
        Some("image") if rest.first().map(String::as_str) == Some("tag") => listing::tag(after),
        Some("logs") => attach::logs(rest),
        Some("cp") => copy::cp(rest),
        Some("serve") => api::serve(rest),
        Some("wait") => attach::wait(rest),
        Some("attach") => attach::attach(rest).map(|code| std::process::exit(code)),
        Some("stop") => docker::stop(rest),
        Some("rm") => docker::rm(rest),
        Some("inspect") => docker::inspect(rest),
        Some("exec") => docker::exec(rest).map(|code| std::process::exit(code)),
        Some("volume") => docker::volume(rest),
        Some("reclaim") => docker::reclaim(rest),
        Some("machine-process") => daemon::run(rest.first().map(String::as_str).unwrap_or("")),
        Some("version") => docker::version(rest),
        Some("image") if rest.first().map(String::as_str) == Some("inspect") => inspect(after),
        Some("image") if rest.first().map(String::as_str) == Some("rm") => docker::rmi(after),
        Some("rmi") => docker::rmi(rest),
        Some("pull") => pull(rest),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = done {
        if let Some(refusal) = refusal::of(&e) {
            eprintln!("Error response from daemon: {refusal}");
            std::process::exit(refusal.exit_code());
        }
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
