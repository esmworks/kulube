//! The `/containers/{id}/snapshots` routes, kulube's own: a snapshot is a copy of a container's root disk, taken while
//! it runs or not, that it can be put back to while it is stopped. Its volumes are not in it, and stay as they are.

use super::After;
use super::http::{Connection, Request};
use crate::machines::{self, Config, Control};
use crate::{disk, engine, times};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::BufRead;
use std::path::PathBuf;

#[derive(Serialize, Deserialize)]
struct Record {
    name: String,
    created: u64,
}

fn dir(config: &Config) -> PathBuf {
    machines::dir(&config.name).join("snapshots")
}

fn folder(config: &Config, name: &str) -> PathBuf {
    dir(config).join(name)
}

fn disk_of(config: &Config, name: &str) -> PathBuf {
    folder(config, name).join(format!("root.{}", disk::EXT))
}

fn all(config: &Config) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    let entries = match std::fs::read_dir(dir(config)) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(records),
        Err(e) => return Err(e.into()),
    };
    for entry in entries.flatten() {
        if let Ok(bytes) = std::fs::read(entry.path().join("snapshot.json"))
            && let Ok(record) = serde_json::from_slice::<Record>(&bytes)
        {
            records.push(record);
        }
    }
    records.sort_by_key(|r| std::cmp::Reverse(r.created));
    Ok(records)
}

fn json_of(record: &Record) -> Value {
    json!({ "Name": record.name, "Created": times::rfc3339(record.created) })
}

pub fn list(c: &mut Connection, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let records: Vec<Value> = all(&config)?.iter().map(json_of).collect();
    c.json_answer(200, &Value::Array(records))?;
    Ok(After::KeepOpen)
}

/// Has the running machine's guest write what it holds to its disks, so that a copy taken next is what it last wrote.
fn settle(config: &Config) -> Result<()> {
    let Some(mut stream) = machines::connect(config) else { return Ok(()) };
    machines::send(&mut stream, &Control::Sync)?;
    let mut answer = String::new();
    std::io::BufReader::new(stream).read_line(&mut answer)?;
    match answer.trim() {
        "" => Ok(()),
        why => anyhow::bail!("{why}"),
    }
}

pub fn take(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let body = c.json(r)?;
    let config = engine::find(id)?;
    let name = body.get("Name").and_then(Value::as_str).context("Name is missing")?.to_string();
    if !machines::valid_name(&name) {
        c.error(400, &format!("{name} is not a snapshot name"))?;
        return Ok(After::KeepOpen);
    }
    if folder(&config, &name).exists() {
        c.error(409, &format!("{} already has a snapshot {name}", config.name))?;
        return Ok(After::KeepOpen);
    }
    let running = engine::up(&config);
    if running && !disk::COPIES_WHILE_RUNNING {
        c.error(409, &format!("stop {} to take a snapshot of it", config.name))?;
        return Ok(After::KeepOpen);
    }
    if running {
        settle(&config).context("the container's disk could not be settled for its snapshot")?;
    }
    let partial = dir(&config).join(format!(".{name}.partial-{}", crate::paths::writer_tag()));
    std::fs::create_dir_all(&partial)?;
    let made = (|| -> Result<Record> {
        disk::copy(&machines::root_disk(&config.name), &partial.join(format!("root.{}", disk::EXT)))?;
        let record = Record { name: name.clone(), created: engine::now() };
        std::fs::write(partial.join("snapshot.json"), serde_json::to_vec_pretty(&record)?)?;
        std::fs::rename(&partial, folder(&config, &name))?;
        Ok(record)
    })();
    let record = match made {
        Ok(record) => record,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&partial);
            return Err(e);
        }
    };
    c.json_answer(201, &json_of(&record))?;
    Ok(After::KeepOpen)
}

pub fn restore(c: &mut Connection, id: &str, name: &str) -> Result<After> {
    let config = engine::find(id)?;
    if !machines::valid_name(name) || !folder(&config, name).is_dir() {
        c.error(404, &format!("{} has no snapshot {name}", config.name))?;
        return Ok(After::KeepOpen);
    }
    if engine::up(&config) {
        c.error(409, &format!("stop {} to put it back to a snapshot", config.name))?;
        return Ok(After::KeepOpen);
    }
    let root = machines::root_disk(&config.name);
    let partial = root.with_extension(format!("{}.partial-{}", disk::EXT, crate::paths::writer_tag()));
    if let Err(e) = disk::copy(&disk_of(&config, name), &partial).and_then(|()| Ok(std::fs::rename(&partial, &root)?)) {
        let _ = std::fs::remove_file(&partial);
        return Err(e);
    }
    c.empty(204)?;
    Ok(After::KeepOpen)
}

pub fn remove(c: &mut Connection, id: &str, name: &str) -> Result<After> {
    let config = engine::find(id)?;
    if !machines::valid_name(name) || !folder(&config, name).is_dir() {
        c.error(404, &format!("{} has no snapshot {name}", config.name))?;
        return Ok(After::KeepOpen);
    }
    std::fs::remove_dir_all(folder(&config, name))?;
    c.empty(204)?;
    Ok(After::KeepOpen)
}
