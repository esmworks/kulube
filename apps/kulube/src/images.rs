//! The images kulube has built: each is an ext4 disk file and a record of its settings, named by its id, and tags point
//! at ids. Machines are later made from the disk as a copy-on-write clone.

use crate::oci::Config;
use crate::paths;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Image {
    /// `sha256:` and the hash of what the image was built from.
    pub id: String,
    /// The digest of the image it was built on.
    pub base: String,
    pub config: Config,
    /// Seconds since 1970.
    pub created: u64,
}

fn dir() -> PathBuf {
    paths::home().join("images")
}

pub fn disk_path(id: &str) -> PathBuf {
    dir().join(format!("{}.raw", id.trim_start_matches("sha256:")))
}

fn record_path(id: &str) -> PathBuf {
    dir().join(format!("{}.json", id.trim_start_matches("sha256:")))
}

fn tags_path() -> PathBuf {
    dir().join("tags.json")
}

fn tags() -> Result<BTreeMap<String, String>> {
    match std::fs::read(tags_path()) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("the image tags cannot be read"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e.into()),
    }
}

fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let partial = path.with_extension("partial");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, path)?;
    Ok(())
}

/// Tags or an image id as written on the command line: `name`, `name:tag` or an id.
fn normalize(tag: &str) -> String {
    if tag.starts_with("sha256:") || tag.rsplit_once(':').is_some_and(|(_, t)| !t.contains('/')) {
        tag.to_string()
    } else {
        format!("{tag}:latest")
    }
}

/// The image a tag or an id names.
pub fn find(name: &str) -> Result<Option<Image>> {
    let id = if name.starts_with("sha256:") { Some(name.to_string()) } else { tags()?.get(&normalize(name)).cloned() };
    let Some(id) = id else { return Ok(None) };
    match std::fs::read(record_path(&id)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).context("an image record cannot be read")?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Keeps a built image: moves its disk in, writes its record and points `tag` at it. The image the tag named before
/// is deleted when no other tag names it, since nothing else can reach it and it holds gigabytes.
pub fn keep(image: &Image, disk: &std::path::Path, tag: &str) -> Result<()> {
    std::fs::create_dir_all(dir())?;
    std::fs::rename(disk, disk_path(&image.id))?;
    write_atomically(&record_path(&image.id), &serde_json::to_vec_pretty(image)?)?;
    name(&image.id, tag)
}

/// The image of this id, when it is kept with its disk.
pub fn by_id(id: &str) -> Result<Option<Image>> {
    if !disk_path(id).is_file() {
        return Ok(None);
    }
    match std::fs::read(record_path(id)) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Takes a name away: a tag, or an id with every tag that names it. The image itself goes once no tag names it.
/// Gives the id the name stood for, or `None` when it named nothing.
pub fn remove(name: &str) -> Result<Option<String>> {
    let mut tags = tags()?;
    let id = if name.starts_with("sha256:") {
        let id = name.to_string();
        tags.retain(|_, kept| *kept != id);
        id
    } else {
        match tags.remove(&normalize(name)) {
            Some(id) => id,
            None => return Ok(None),
        }
    };
    write_atomically(&tags_path(), &serde_json::to_vec_pretty(&tags)?)?;
    let known = disk_path(&id).is_file() || record_path(&id).is_file();
    if !tags.values().any(|kept| *kept == id) {
        let _ = std::fs::remove_file(disk_path(&id));
        let _ = std::fs::remove_file(record_path(&id));
    }
    Ok(known.then_some(id))
}

/// Points the tag at a kept image; the image it named before goes when no other tag names it.
pub fn name(id: &str, tag: &str) -> Result<()> {
    let mut tags = tags()?;
    let previous = tags.insert(normalize(tag), id.to_owned());
    write_atomically(&tags_path(), &serde_json::to_vec_pretty(&tags)?)?;
    if let Some(old) = previous.filter(|old| old != id && !tags.values().any(|kept| kept == old)) {
        let _ = std::fs::remove_file(disk_path(&old));
        let _ = std::fs::remove_file(record_path(&old));
    }
    Ok(())
}
