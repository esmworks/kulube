//! kulube: bot computers as small Linux virtual machines.
//!
//! For now one command, `kulube try`, which boots a machine with the agent as its first process, reaches it over vsock
//! and reports how long that took and how fast the link is.

mod initramfs;
#[cfg(target_os = "macos")]
mod trial;
#[cfg(target_os = "macos")]
mod vm;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.first().map(String::as_str) {
        #[cfg(target_os = "macos")]
        Some("try") => trial::run(&args[1..]),
        _ => {
            eprintln!(
                "usage: kulube try --kernel <Image> --agent <kulube-agent> [--memory-mb N] [--cpus N] [--hold-secs N]"
            );
            std::process::exit(2);
        }
    };
    if let Err(e) = done {
        eprintln!("kulube: {e:#}");
        std::process::exit(1);
    }
}
