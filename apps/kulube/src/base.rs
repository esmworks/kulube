//! The disk an image's build starts from: the pulled image's files on an ext4 file system. Neither macOS nor Windows has
//! a tool that writes ext4, so a machine does it with `mke2fs`: it boots with the files in its ramdisk (under `/base`, beside the
//! agent) and formats its empty disk from them. The image's own `mke2fs` is used when it has one; otherwise Debian's,
//! carried under `/tools`. The disk is made once per image digest and kept.
//!
//! Volumes start as clones of one empty ext4 disk, made the same way once.

use crate::guest::Guest;
use crate::oci::{self, Pulled};
use crate::rootfs::Tree;
use crate::{arch, disk, initramfs, paths, vm};
use anyhow::{Context, Result, bail};
use kulube_protocol::Exec;
use std::path::PathBuf;
use std::time::Duration;

/// The size the file system can grow to. The disk file grows as it is written, so only what is written takes room.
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
    let disk = home.join("bases").join(format!("{name}.{}", disk::EXT));
    if disk.is_file() {
        return Ok(Base { disk, pulled });
    }
    std::fs::create_dir_all(disk.parent().context("a base disk has a folder")?)?;
    let partial = disk::partial(&disk);
    let _ = std::fs::remove_file(&partial);
    let made = format(&pulled, &partial);
    if made.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    made?;
    std::fs::rename(&partial, &disk)?;
    Ok(Base { disk, pulled })
}

/// The image whose `mke2fs` formats the disks of images that have none.
const TOOLS: &str = "debian:bookworm-slim";

fn has_mke2fs(tree: &Tree) -> bool {
    tree.contains("usr/sbin/mke2fs") && tree.contains(&format!("{}/{}", arch::LIBS, arch::LOADER))
}

fn format(pulled: &Pulled, disk: &std::path::Path) -> Result<()> {
    let tree = Tree::from_layers(&pulled.layers)?;
    if tree.dropped_xattrs > 0 {
        eprintln!("kulube: {} extended attributes of the image are not kept", tree.dropped_xattrs);
    }
    format_disk(disk, Some(&tree))
}

/// An empty, formatted disk that every new volume is cloned from.
pub fn blank_volume() -> Result<PathBuf> {
    let path = paths::home().join("volumes").join(format!(".blank.{}", disk::EXT));
    if path.is_file() {
        return Ok(path);
    }
    std::fs::create_dir_all(path.parent().context("volumes have a folder")?)?;
    let partial = disk::partial(&path);
    let _ = std::fs::remove_file(&partial);
    let made = format_disk(&partial, None);
    if made.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    made?;
    std::fs::rename(&partial, &path)?;
    Ok(path)
}

/// The memory of the machine that formats a disk from an archive of `archive_bytes`. The kernel unpacks the archive
/// into a file system that may fill only half the memory, while the archive itself still takes its room, so a large
/// image (a toolchain's, say) needs more than the usual gigabyte. Only the pages the guest touches are taken.
fn format_memory_mb(archive_bytes: u64) -> u64 {
    1024 + 3 * archive_bytes.div_ceil(1 << 20)
}

/// Writes an ext4 file system onto a new empty disk at `path`, holding `contents` when given.
fn format_disk(path: &std::path::Path, contents: Option<&Tree>) -> Result<()> {
    let mut archive = initramfs::start_with_agent(&std::fs::read(paths::agent()?)?);
    if let Some(tree) = contents {
        archive.dir("base");
        tree.write_into(&mut archive, "base");
    }
    let tools = match contents {
        Some(tree) if has_mke2fs(tree) => "/base",
        _ => {
            let pulled = oci::pull(&oci::Reference::parse(TOOLS)?, &paths::home().join("blobs"))?;
            let tools = Tree::from_layers(&pulled.layers)?;
            if !has_mke2fs(&tools) {
                bail!("{TOOLS} has no mke2fs");
            }
            archive.dir("tools");
            tools.write_into(&mut archive, "tools");
            "/tools"
        }
    };
    let scratch = tempfile_dir()?;
    let initrd = scratch.join("initrd.cpio");
    let archive = archive.finish();
    let memory_mb = format_memory_mb(archive.len() as u64);
    std::fs::write(&initrd, archive)?;
    disk::create(path, DISK_BYTES)?;

    let kernel = paths::kernel()?;
    let disks = [vm::Disk { path, read_only: false }];
    let spec = vm::Spec {
        kernel: &kernel,
        initrd: &initrd,
        command_line: &vm::command_line(1, ""),
        memory_mb,
        cpus: 2,
        disks: &disks,
        network: false,
        mac: None,
    };
    let machine = vm::Machine::new(&spec)?;
    machine.start()?;
    let result = (|| -> Result<()> {
        let guest = Guest::wait(&machine, Duration::from_secs(60))?;
        let libs = format!("{tools}/{}", arch::LIBS);
        let mut argv = vec![
            format!("{libs}/{}", arch::LOADER),
            "--library-path".into(),
            libs,
            format!("{tools}/usr/sbin/mke2fs"),
            "-q".into(),
            "-F".into(),
            "-t".into(),
            "ext4".into(),
            "-L".into(),
            "kulube".into(),
            "-E".into(),
            "lazy_itable_init=1,lazy_journal_init=1,root_owner=0:0".into(),
        ];
        if contents.is_some() {
            argv.extend(["-d".into(), "/base".into()]);
        }
        argv.push(vm::sole_disk().into());
        let exec = Exec { argv, cwd: "/".into(), ..Exec::default() };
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
    let dir = paths::home().join("tmp").join(format!("{}-{}", paths::writer_tag(), unique()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn unique() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}
