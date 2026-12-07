//! `kulube run IMAGE [COMMAND...]`: a throwaway machine from an image, which runs one command and is deleted. It is
//! how a built image is checked until machines that last are made in the next phase.

use crate::guest::{Guest, print};
use crate::images;
use crate::{base, disk, initramfs, paths, vm};
use anyhow::{Context, Result};
use kulube_protocol::Exec;
use std::time::Duration;

pub fn run(args: &[String]) -> Result<i32> {
    let (name, command) = args.split_first().context("kulube run needs an image")?;
    let image = match images::find(name)? {
        Some(image) => image,
        None => crate::engine::import(name)?,
    };
    let argv: Vec<String> = if command.is_empty() {
        let config = &image.config;
        config.entrypoint.iter().flatten().chain(config.cmd.iter().flatten()).cloned().collect()
    } else {
        command.to_vec()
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
        command_line: &vm::command_line(1, &format!("ip=dhcp kulube.root={}", vm::disk_name(0))),
        memory_mb: 2048,
        cpus: 2,
        disks: &disks,
        network: true,
        mac: None,
    };
    let result = (|| -> Result<i32> {
        let machine = vm::Machine::new(&spec)?;
        machine.start()?;
        let guest = Guest::wait(&machine, Duration::from_secs(60))?;
        let mut env = image.config.env.clone().unwrap_or_default();
        if !env.iter().any(|e| e.starts_with("PATH=")) {
            env.push("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
        }
        let cwd = image.config.working_dir.clone().filter(|w| !w.is_empty()).unwrap_or_else(|| "/".into());
        let code = guest.exec(Exec { argv, env, cwd, ..Exec::default() }, None, &mut print);
        guest.shut_down()?;
        code
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}
