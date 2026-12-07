//! `kulube selftest IMAGE`: checks on one machine that stays up what a throwaway machine would hide: a process ends
//! when the host goes away, programs that cannot be started leave the agent working, and orphans do not pile up.

use crate::guest::Guest;
use crate::images;
use crate::{base, disk, initramfs, paths, vm};
use anyhow::{Context, Result, bail};
use kulube_protocol::{Exec, Request};
use std::time::Duration;

pub fn run(args: &[String]) -> Result<()> {
    let name = args.first().context("kulube selftest needs an image")?;
    let image = match images::find(name)? {
        Some(image) => image,
        None => crate::engine::import(name)?,
    };
    let scratch = base::tempfile_dir()?;
    let disk = scratch.join(format!("disk.{}", disk::EXT));
    disk::clone(&images::disk_path(&image.id), &disk)?;
    let initrd = scratch.join("initrd.cpio");
    initramfs::write_with_agent(&paths::agent()?, &initrd)?;
    let kernel = paths::kernel()?;
    let disks = [vm::Disk { path: &disk, read_only: false }];
    let spec = vm::Spec {
        kernel: &kernel,
        initrd: &initrd,
        command_line: &vm::command_line(1, &format!("kulube.root={}", vm::disk_name(0))),
        memory_mb: 1024,
        cpus: 2,
        disks: &disks,
        network: false,
        mac: None,
    };
    let machine = vm::Machine::new(&spec)?;
    machine.start()?;
    let result = (|| -> Result<()> {
        let guest = Guest::wait(&machine, Duration::from_secs(60))?;
        checks(&guest)?;
        guest.shut_down()
    })();
    if result.is_err() {
        let _ = machine.stop();
    }
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn checks(guest: &Guest) -> Result<()> {
    let output = |argv: &[&str]| -> Result<(i32, String)> {
        let mut text = Vec::new();
        let exec = exec(argv);
        let code = guest.exec(exec, None, &mut |_, bytes| text.extend_from_slice(bytes))?;
        Ok((code, String::from_utf8_lossy(&text).into_owned()))
    };

    let stream = guest.open(&Request::Exec(exec(&["sleep", "1000"])))?;
    std::thread::sleep(Duration::from_millis(500));
    let (_, before) = output(&["sh", "-c", "pgrep -x sleep | wc -l"])?;
    drop(stream);
    std::thread::sleep(Duration::from_millis(500));
    let (_, after) = output(&["sh", "-c", "pgrep -x sleep | wc -l"])?;
    report(
        "a process ends when the host goes away",
        before.trim() == "1" && after.trim() == "0",
        &format!("{} → {}", before.trim(), after.trim()),
    )?;

    let mut failures = 0;
    for _ in 0..30 {
        if guest.exec(exec(&["no-such-program"]), None, &mut |_, _| {}).is_err() {
            failures += 1;
        }
    }
    let (code, text) = output(&["echo", "still here"])?;
    report(
        "missing programs leave the agent working",
        failures == 30 && code == 0 && text.trim() == "still here",
        &format!("{failures}/30 refused"),
    )?;

    output(&["sh", "-c", "for i in 1 2 3 4 5; do sleep 0.1 & done; exit 0"])?;
    std::thread::sleep(Duration::from_millis(600));
    let (_, zombies) = output(&["sh", "-c", "ps -eo stat= | grep -c '^Z' || true"])?;
    report("orphans are collected", zombies.trim() == "0", &format!("{} zombies", zombies.trim()))?;

    let (code, _) = output(&["sh", "-c", "exit 42"])?;
    report("exit codes come back", code == 42, &code.to_string())
}

fn exec(argv: &[&str]) -> Exec {
    let env = vec!["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string()];
    Exec { argv: argv.iter().map(|s| s.to_string()).collect(), env, cwd: "/".into(), ..Exec::default() }
}

fn report(what: &str, passed: bool, detail: &str) -> Result<()> {
    println!("{} {what} ({detail})", if passed { "ok  " } else { "FAIL" });
    if !passed {
        bail!("{what}: {detail}");
    }
    Ok(())
}
