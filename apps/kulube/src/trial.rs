//! `kulube try`: boots one machine and measures it, to decide whether this way of running bot computers holds up.

use crate::{initramfs, vm};
use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The port the agent listens on.
const AGENT_PORT: u32 = 1024;

pub fn run(args: &[String]) -> Result<()> {
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let kernel = PathBuf::from(value("--kernel").context("--kernel is needed")?);
    let agent = PathBuf::from(value("--agent").context("--agent is needed")?);
    let memory_mb: u64 = value("--memory-mb")
        .map_or(Ok(1024), |v| v.parse())
        .context("--memory-mb")?;
    let cpus: usize = value("--cpus")
        .map_or(Ok(2), |v| v.parse())
        .context("--cpus")?;
    let hold = Duration::from_secs(
        value("--hold-secs")
            .map_or(Ok(0), |v| v.parse())
            .context("--hold-secs")?,
    );

    if !vm::Machine::supported() {
        bail!("this Mac cannot run virtual machines");
    }
    let dir = tempdir()?;
    let initrd = dir.join("initrd.cpio");
    initramfs::write_with_agent(&agent, &initrd).context("the ramdisk could not be written")?;

    let spec = vm::Spec {
        kernel: &kernel,
        initrd: &initrd,
        command_line: "console=hvc0 loglevel=4",
        memory_mb,
        cpus,
    };
    let machine = vm::Machine::new(&spec)?;
    let began = Instant::now();
    machine.start()?;
    let started = began.elapsed();

    let stream = loop {
        match machine.connect(AGENT_PORT) {
            Ok(fd) => break File::from(fd),
            Err(_) if began.elapsed() < Duration::from_secs(30) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(e) => return Err(e.context("the agent never answered")),
        }
    };
    let reached = began.elapsed();
    let (round_trip, throughput) = measure(stream)?;

    println!(
        "started in {:.0} ms; agent answered {:.0} ms after the start",
        ms(started),
        ms(reached)
    );
    println!(
        "round trip (64 bytes): {:.0} µs on average; throughput: {throughput:.0} MB/s",
        round_trip.as_secs_f64() * 1e6
    );
    println!(
        "machine pid for measuring: look for com.apple.Virtualization.VirtualMachine; holding {} s",
        hold.as_secs()
    );
    std::io::stdout().flush()?;
    std::thread::sleep(hold);

    let stopping = Instant::now();
    machine.stop()?;
    println!("stopped in {:.0} ms", ms(stopping.elapsed()));
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// The average round trip of a small message and the throughput of a large one, both echoed by the agent.
fn measure(mut stream: File) -> Result<(Duration, f64)> {
    let small = [7u8; 64];
    let mut back = [0u8; 64];
    let rounds = 1000;
    let began = Instant::now();
    for _ in 0..rounds {
        stream.write_all(&small)?;
        stream.read_exact(&mut back)?;
    }
    let round_trip = began.elapsed() / rounds;

    let chunk = vec![1u8; 1024 * 1024];
    let total = 128;
    let mut reader = stream.try_clone()?;
    let echoed = std::thread::spawn(move || -> std::io::Result<usize> {
        let mut buf = vec![0u8; 1024 * 1024];
        let mut got = 0;
        while got < total * 1024 * 1024 {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            got += n;
        }
        Ok(got)
    });
    let began = Instant::now();
    for _ in 0..total {
        stream.write_all(&chunk)?;
    }
    let got = echoed
        .join()
        .map_err(|_| anyhow::anyhow!("the reader stopped"))??;
    let seconds = began.elapsed().as_secs_f64();
    Ok((round_trip, got as f64 / 1e6 / seconds))
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn tempdir() -> Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("kulube-try-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
