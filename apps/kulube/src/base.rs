//! The disk an image's build starts from: the pulled image's files on an ext4 file system. macOS has no tool that
//! writes ext4, so a machine does it with the image's own `mke2fs`: it boots with the files in its ramdisk (under
//! `/base`, beside the agent) and formats its empty disk from them. The disk is made once per image digest and kept.

use crate::guest::Guest;
use crate::oci::{self, Pulled};
use crate::rootfs::Tree;
use crate::{initramfs, paths, vm};
use anyhow::{Context, Result, bail};
use kulube_protocol::Exec;
use std::path::PathBuf;
use std::time::Duration;

/// The size the file system can grow to. The disk file is sparse, so only what is written takes room on the Mac.
pub const DISK_BYTES: u64 = 64 << 30;

pub struct Base {
    pub disk: PathBuf,
    pub pulled: Pulled,
}

/// The base disk of `reference`, made unless it is kept already.
pub fn get(reference: &str) -> Result<Base> {
    let reference = oci::Reference::parse(reference)?;
    let home = paths::home();
    let pulled = oci::pull(&reference, &home.join("blobs"))?;
    let name = pulled.digest.trim_start_matches("sha256:").to_string();
    let disk = home.join("bases").join(format!("{name}.raw"));
    if disk.is_file() {
        return Ok(Base { disk, pulled });
    }
    std::fs::create_dir_all(disk.parent().expect("a base disk has a folder"))?;
    let partial = disk.with_extension("partial");
    let made = format(&pulled, &partial);
    if made.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    made?;
    std::fs::rename(&partial, &disk)?;
    Ok(Base { disk, pulled })
}

fn format(pulled: &Pulled, disk: &std::path::Path) -> Result<()> {
    let tree = Tree::from_layers(&pulled.layers)?;
    if !tree.contains("usr/sbin/mke2fs") {
        bail!("the image has no mke2fs to make its own disk with");
    }
    if tree.dropped_xattrs > 0 {
        eprintln!("kulube: {} extended attributes of the image are not kept", tree.dropped_xattrs);
    }
    let mut archive = initramfs::start_with_agent(&std::fs::read(paths::agent()?)?);
    archive.dir("base");
    tree.write_into(&mut archive, "base");
    let scratch = tempfile_dir()?;
    let initrd = scratch.join("initrd.cpio");
    std::fs::write(&initrd, archive.finish())?;
    std::fs::File::create(disk)?.set_len(DISK_BYTES)?;

    let kernel = paths::kernel()?;
    let disks = [vm::Disk { path: disk, read_only: false }];
    let spec = vm::Spec {
        kernel: &kernel,
        initrd: &initrd,
        command_line: "console=hvc0 loglevel=4",
        memory_mb: 1024,
        cpus: 2,
        disks: &disks,
        network: false,
    };
    let machine = vm::Machine::new(&spec)?;
    machine.start()?;
    let result = (|| -> Result<()> {
        let guest = Guest::wait(&machine, Duration::from_secs(60))?;
        let libs = "/base/usr/lib/aarch64-linux-gnu";
        let argv = [
            &format!("{libs}/ld-linux-aarch64.so.1"),
            "--library-path",
            libs,
            "/base/usr/sbin/mke2fs",
            "-q",
            "-F",
            "-t",
            "ext4",
            "-L",
            "kulube",
            "-E",
            "lazy_itable_init=1,lazy_journal_init=1,root_owner=0:0",
            "-d",
            "/base",
            "/dev/vda",
        ];
        let exec = Exec { argv: argv.iter().map(|s| s.to_string()).collect(), cwd: "/".into(), ..Exec::default() };
        guest.run(exec, None).context("the disk could not be formatted")?;
        guest.shut_down()
    })();
    if result.is_err() {
        let _ = machine.stop();
    }
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

pub fn tempfile_dir() -> Result<PathBuf> {
    let dir = paths::home().join("tmp").join(format!("{}-{}", std::process::id(), unique()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn unique() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}
