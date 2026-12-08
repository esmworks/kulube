//! An image's files, put together from its layers in memory. A layer is a tar archive that adds and replaces files and
//! removes lower ones with "whiteout" entries; applying them in order gives the root file system, which is written out
//! as part of a ramdisk so the machine can copy it onto its own disk.

use crate::initramfs::{Archive, Meta, kind};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::Path;

#[derive(Clone)]
pub enum Kind {
    Dir,
    File { data: Vec<u8>, link_group: Option<u32> },
    Symlink(String),
    Char(u32, u32),
    Block(u32, u32),
    Fifo,
}

#[derive(Clone)]
pub struct Node {
    pub kind: Kind,
    /// Permission bits, with setuid, setgid and sticky.
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: u32,
}

#[derive(Default)]
pub struct Tree {
    /// By path, without a leading or trailing slash.
    nodes: BTreeMap<String, Node>,
    next_group: u32,
    /// Extended attributes the ramdisk cannot carry (file capabilities, for one), counted to be reported.
    pub dropped_xattrs: usize,
}

const WHITEOUT: &str = ".wh.";
const OPAQUE: &str = ".wh..wh..opq";

impl Tree {
    pub fn from_layers(layers: &[impl AsRef<Path>]) -> Result<Tree> {
        let mut tree = Tree::default();
        for layer in layers {
            let layer = layer.as_ref();
            tree.apply(open_layer(layer)?).with_context(|| format!("layer {} cannot be read", layer.display()))?;
        }
        Ok(tree)
    }

    pub fn contains(&self, path: &str) -> bool {
        self.nodes.contains_key(path)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Applies one layer: its whiteouts remove lower files first, then its entries are added, so that an opaque
    /// directory keeps what this same layer puts in it.
    pub fn apply(&mut self, layer: impl Read) -> Result<()> {
        let mut archive = tar::Archive::new(layer);
        let mut added: Vec<(String, Entry)> = Vec::new();
        let mut removed: Vec<String> = Vec::new();
        let mut emptied: Vec<String> = Vec::new();
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = normalize(&entry.path_bytes());
            if path.is_empty() {
                continue;
            }
            let (dir, name) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
            if name == OPAQUE {
                emptied.push(dir.to_string());
                continue;
            }
            if let Some(hidden) = name.strip_prefix(WHITEOUT) {
                removed.push(if dir.is_empty() { hidden.to_string() } else { format!("{dir}/{hidden}") });
                continue;
            }
            if let Some(pax) = entry.pax_extensions()? {
                self.dropped_xattrs +=
                    pax.filter_map(|e| e.ok()).filter(|e| e.key_bytes().starts_with(b"SCHILY.xattr.")).count();
            }
            let header = entry.header();
            let meta = (
                header.mode()? & 0o7777,
                header.uid()? as u32,
                header.gid()? as u32,
                header.mtime().unwrap_or(0) as u32,
            );
            let entry = match header.entry_type() {
                tar::EntryType::Directory => Entry::Node(Kind::Dir, meta),
                tar::EntryType::Regular | tar::EntryType::Continuous => {
                    let mut data = Vec::with_capacity(entry.size() as usize);
                    entry.read_to_end(&mut data)?;
                    Entry::Node(Kind::File { data, link_group: None }, meta)
                }
                tar::EntryType::Symlink => {
                    let target = entry.link_name_bytes().context("a symlink without a target")?;
                    Entry::Node(Kind::Symlink(String::from_utf8_lossy(&target).into_owned()), meta)
                }
                tar::EntryType::Link => {
                    let target = entry.link_name_bytes().context("a hard link without a target")?;
                    Entry::Link(normalize(&target))
                }
                tar::EntryType::Char => {
                    Entry::Node(Kind::Char(dev(header.device_major()?), dev(header.device_minor()?)), meta)
                }
                tar::EntryType::Block => {
                    Entry::Node(Kind::Block(dev(header.device_major()?), dev(header.device_minor()?)), meta)
                }
                tar::EntryType::Fifo => Entry::Node(Kind::Fifo, meta),
                other => bail!("{path}: tar entries of type {other:?} are not supported"),
            };
            added.push((path, entry));
        }
        for dir in emptied {
            let under = format!("{dir}/");
            self.nodes.retain(|p, _| !(dir.is_empty() || p.starts_with(&under)));
        }
        for path in removed {
            self.remove(&path);
        }
        for (path, entry) in added {
            self.make_parents(&path);
            match entry {
                Entry::Node(kind, (mode, uid, gid, mtime)) => {
                    if !matches!(kind, Kind::Dir) {
                        self.remove(&path);
                    }
                    self.nodes.insert(path, Node { kind, mode, uid, gid, mtime });
                }
                Entry::Link(target) => {
                    let group = self.next_group;
                    let Some(node) = self.nodes.get_mut(&target) else {
                        bail!("{path} links to {target}, which is missing")
                    };
                    let Kind::File { link_group, .. } = &mut node.kind else {
                        bail!("{path} links to {target}, which is not a file")
                    };
                    if link_group.is_none() {
                        *link_group = Some(group);
                        self.next_group += 1;
                    }
                    let copy = node.clone();
                    self.remove(&path);
                    self.nodes.insert(path, copy);
                }
            }
        }
        Ok(())
    }

    fn remove(&mut self, path: &str) {
        self.nodes.remove(path);
        let under = format!("{path}/");
        let children: Vec<String> = self
            .nodes
            .range(under.clone()..)
            .take_while(|(p, _)| p.starts_with(&under))
            .map(|(p, _)| p.clone())
            .collect();
        for child in children {
            self.nodes.remove(&child);
        }
    }

    fn make_parents(&mut self, path: &str) {
        let mut at = 0;
        while let Some(i) = path[at..].find('/') {
            let parent = &path[..at + i];
            self.nodes.entry(parent.to_string()).or_insert(Node {
                kind: Kind::Dir,
                mode: 0o755,
                uid: 0,
                gid: 0,
                mtime: 0,
            });
            at += i + 1;
        }
    }

    /// Writes every node into `archive` under `prefix` (no slashes around it). Hard-linked files share an inode, and
    /// only the first of them carries the bytes, as the kernel's ramdisk reader expects.
    pub fn write_into(&self, archive: &mut Archive, prefix: &str) {
        let mut members: HashMap<u32, u32> = HashMap::new();
        for node in self.nodes.values() {
            if let Kind::File { link_group: Some(g), .. } = node.kind {
                *members.entry(g).or_default() += 1;
            }
        }
        let mut inodes: HashMap<u32, (u32, bool)> = HashMap::new();
        for (path, node) in &self.nodes {
            let path = if prefix.is_empty() { path.clone() } else { format!("{prefix}/{path}") };
            let mut meta = Meta { mode: node.mode, uid: node.uid, gid: node.gid, mtime: node.mtime, ..Meta::default() };
            match &node.kind {
                Kind::Dir => archive.push(&path, Meta { mode: kind::DIR | meta.mode, nlink: 2, ..meta }, &[]),
                Kind::File { data, link_group } => {
                    meta.mode |= kind::FILE;
                    let shared = link_group.and_then(|g| members.get(&g).filter(|n| **n > 1).map(|n| (g, *n)));
                    let Some((group, links)) = shared else {
                        archive.push(&path, meta, data);
                        continue;
                    };
                    let (inode, written) = *inodes.entry(group).or_insert_with(|| (archive.reserve_inode(), false));
                    meta.inode = Some(inode);
                    meta.nlink = links;
                    archive.push(&path, meta, if written { &[] } else { data });
                    inodes.insert(group, (inode, true));
                }
                Kind::Symlink(target) => {
                    archive.push(&path, Meta { mode: kind::SYMLINK | 0o777, ..meta }, target.as_bytes())
                }
                Kind::Char(major, minor) => archive.push(
                    &path,
                    Meta { mode: kind::CHAR_DEVICE | meta.mode, rdev: (*major, *minor), ..meta },
                    &[],
                ),
                Kind::Block(major, minor) => archive.push(
                    &path,
                    Meta { mode: kind::BLOCK_DEVICE | meta.mode, rdev: (*major, *minor), ..meta },
                    &[],
                ),
                Kind::Fifo => archive.push(&path, Meta { mode: kind::FIFO | meta.mode, ..meta }, &[]),
            }
        }
    }
}

enum Entry {
    Node(Kind, (u32, u32, u32, u32)),
    Link(String),
}

fn dev(n: Option<u32>) -> u32 {
    n.unwrap_or(0)
}

fn normalize(path: &[u8]) -> String {
    let text = String::from_utf8_lossy(path);
    text.split('/').filter(|part| !part.is_empty() && *part != ".").collect::<Vec<_>>().join("/")
}

/// A layer's tar stream, uncompressed when it is gzipped.
fn open_layer(path: &Path) -> Result<Box<dyn Read>> {
    let mut file = std::fs::File::open(path)?;
    let mut magic = [0u8; 4];
    let n = file.read(&mut magic)?;
    let file = std::io::Cursor::new(magic.iter().take(n).copied().collect::<Vec<u8>>()).chain(file);
    match magic {
        [0x1f, 0x8b, ..] => Ok(Box::new(flate2::read::GzDecoder::new(file))),
        [0x28, 0xb5, 0x2f, 0xfd] => bail!("zstd-compressed layers are not supported yet"),
        _ => Ok(Box::new(file)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(build: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        build(&mut b);
        b.into_inner().unwrap()
    }

    fn file(b: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8]) {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(0);
        h.set_entry_type(tar::EntryType::Regular);
        b.append_data(&mut h, path, data).unwrap();
    }

    #[test]
    fn whiteouts_remove_lower_files_and_opaque_dirs_keep_only_their_own_layer() {
        let mut tree = Tree::default();
        tree.apply(
            &layer(|b| {
                file(b, "etc/a", b"1");
                file(b, "etc/b", b"2");
                file(b, "opt/x/old", b"3");
            })[..],
        )
        .unwrap();
        tree.apply(
            &layer(|b| {
                file(b, "etc/.wh.a", b"");
                file(b, "opt/x/.wh..wh..opq", b"");
                file(b, "opt/x/new", b"4");
            })[..],
        )
        .unwrap();
        assert!(!tree.contains("etc/a") && tree.contains("etc/b"));
        assert!(!tree.contains("opt/x/old") && tree.contains("opt/x/new"));
        assert!(tree.contains("opt") && tree.contains("etc"));
    }

    #[test]
    fn hard_links_share_one_inode_and_carry_the_bytes_once() {
        let mut tree = Tree::default();
        tree.apply(
            &layer(|b| {
                file(b, "usr/bin/perl", b"PERL");
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(tar::EntryType::Link);
                h.set_size(0);
                h.set_mode(0o644);
                h.set_uid(0);
                h.set_gid(0);
                h.set_mtime(0);
                b.append_link(&mut h, "usr/bin/perl5", "usr/bin/perl").unwrap();
            })[..],
        )
        .unwrap();
        let mut archive = Archive::new();
        tree.write_into(&mut archive, "base");
        let bytes = archive.finish();
        let text = String::from_utf8_lossy(&bytes);
        assert_eq!(text.matches("PERL").count(), 1);
        assert!(text.contains("base/usr/bin/perl5\0"));
    }
}
