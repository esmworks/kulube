//! The volume routes. A volume is a disk of its own that machines mount; its labels, which compose reads to tell its
//! volumes from others, are kept beside it.

use super::After;
use super::containers::{filters, labels_pass};
use super::http::{Connection, Request};
use crate::refusal::Refusal;
use crate::{engine, machines};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn record(name: &str) -> (BTreeMap<String, String>, String) {
    let value: Value = std::fs::read(engine::volume_record(name))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null);
    let labels = value
        .get("Labels")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default();
    (labels, value.get("CreatedAt").and_then(Value::as_str).unwrap_or("").to_string())
}

fn describe(name: &str) -> Value {
    let (labels, created) = record(name);
    json!({
        "Name": name,
        "Driver": "local",
        "Mountpoint": machines::volume_disk(name),
        "CreatedAt": created,
        "Labels": labels,
        "Scope": "local",
        "Options": {},
    })
}

/// Every volume's name, sorted.
pub(super) fn names() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(crate::paths::home().join("volumes")) else { return Vec::new() };
    let ext = format!(".{}", crate::disk::EXT);
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(&ext)).map(str::to_string))
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

pub fn list(c: &mut Connection, r: &Request) -> Result<After> {
    let filters = filters(r)?;
    let volumes: Vec<Value> = names()
        .into_iter()
        .filter(|name| labels_pass(&record(name).0, filters.get("label")))
        .filter(|name| filters.get("name").is_none_or(|wanted| wanted.iter().any(|w| name.contains(w.as_str()))))
        .map(|name| describe(&name))
        .collect();
    c.json_answer(200, &json!({ "Volumes": volumes, "Warnings": [] }))?;
    Ok(After::KeepOpen)
}

pub fn create(c: &mut Connection, r: &Request) -> Result<After> {
    let body = c.json(r)?;
    let name = match body.get("Name").and_then(Value::as_str).filter(|n| !n.is_empty()) {
        Some(name) => name.to_string(),
        None => machines::new_id()?,
    };
    let labels: BTreeMap<String, String> = body
        .get("Labels")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default();
    engine::create_volume(&name, &labels)?;
    c.json_answer(201, &describe(&name))?;
    Ok(After::KeepOpen)
}

pub fn inspect(c: &mut Connection, name: &str) -> Result<After> {
    if !machines::valid_name(name) || !machines::volume_disk(name).is_file() {
        return Err(Refusal::NoSuchVolume(name.to_string()).into());
    }
    c.json_answer(200, &describe(name))?;
    Ok(After::KeepOpen)
}

pub fn remove(c: &mut Connection, r: &Request, name: &str) -> Result<After> {
    match engine::remove_volume(name) {
        Err(e) if r.flag("force") && matches!(crate::refusal::of(&e), Some(Refusal::NoSuchVolume(_))) => {}
        done => done?,
    }
    c.empty(204)?;
    Ok(After::KeepOpen)
}
