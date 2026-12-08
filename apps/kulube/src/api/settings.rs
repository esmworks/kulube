//! A machine's size: the one new machines get when none is named (`/kulube/defaults`, kulube's own route), and one
//! container's, changed with docker's `update`. A machine's memory and CPUs are fixed while it runs, so a change to a
//! running one is kept for its next start, and the answer says so.

use super::After;
use super::http::{Connection, Request};
use crate::defaults::{self, Size};
use crate::{engine, machines};
use anyhow::Result;
use serde_json::{Value, json};

fn size_json(size: Size) -> Value {
    json!({ "Memory": size.memory_mb << 20, "NanoCpus": size.cpus as u64 * 1_000_000_000 })
}

/// The size `body` names over `size`: docker's `Memory` in bytes and `NanoCpus`; a 0 or a missing one keeps it.
fn named(body: &Value, size: Size) -> Size {
    let number = |key: &str| body.get(key).and_then(Value::as_u64).filter(|n| *n > 0);
    Size {
        memory_mb: number("Memory").map_or(size.memory_mb, |bytes| bytes >> 20),
        cpus: number("NanoCpus").map_or(size.cpus, defaults::cpus_of_nanos),
    }
}

pub fn get_defaults(c: &mut Connection) -> Result<After> {
    let size = defaults::load();
    let mut answer = size_json(size);
    if let Some(fields) = answer.as_object_mut() {
        fields.insert("HostCpus".to_string(), json!(defaults::host_cpus()));
    }
    c.json_answer(200, &answer)?;
    Ok(After::KeepOpen)
}

pub fn set_defaults(c: &mut Connection, r: &Request) -> Result<After> {
    let body = c.json(r)?;
    let size = named(&body, defaults::load());
    if let Err(e) = defaults::save(size) {
        c.error(400, &format!("{e:#}"))?;
        return Ok(After::KeepOpen);
    }
    c.json_answer(200, &size_json(size))?;
    Ok(After::KeepOpen)
}

/// `POST /containers/{id}/update`: the container's memory and CPUs. A restart policy other than none is refused, as
/// kulube does not start a machine again by itself.
pub fn update(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let body = c.json(r)?;
    let policy = body.pointer("/RestartPolicy/Name").and_then(Value::as_str).unwrap_or("");
    if !matches!(policy, "" | "no") {
        c.error(
            400,
            &format!("kulube does not start containers again by itself, so the restart policy {policy} cannot be set"),
        )?;
        return Ok(After::KeepOpen);
    }
    let mut config = engine::find(id)?;
    let size = named(&body, Size { memory_mb: config.memory_mb, cpus: config.cpus });
    if let Err(e) = defaults::check(size) {
        c.error(400, &format!("{e:#}"))?;
        return Ok(After::KeepOpen);
    }
    let changed = size.memory_mb != config.memory_mb || size.cpus != config.cpus;
    config.memory_mb = size.memory_mb;
    config.cpus = size.cpus;
    machines::save(&config)?;
    let warnings: Vec<String> = if changed && machines::running(&config) {
        vec![format!("{} keeps its old size until it starts again", config.name)]
    } else {
        Vec::new()
    };
    c.json_answer(200, &json!({ "Warnings": warnings }))?;
    Ok(After::KeepOpen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_update_body_changes_only_what_it_names() {
        let before = Size { memory_mb: 2048, cpus: 2 };
        let after = named(&json!({ "Memory": 536_870_912u64, "NanoCpus": 0, "MemorySwap": 0 }), before);
        assert_eq!(after, Size { memory_mb: 512, cpus: 2 });
        assert_eq!(named(&json!({ "NanoCpus": 1_000_000_000u64 }), before), Size { memory_mb: 2048, cpus: 1 });
        assert_eq!(named(&Value::Null, before), before);
    }
}
