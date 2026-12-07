//! The `/containers/{id}/stats` route: what a container's machine uses, in the shape `docker stats` decodes. The
//! numbers are its guest's, for the guest's memory and CPU time are held by the system's virtual machine service, not
//! by kulube's own processes.

use super::After;
use super::http::{Connection, Request};
use crate::machines::{self, Config, Usage};
use crate::{engine, output, times};
use anyhow::Result;
use serde_json::{Value, json};
use std::time::Duration;

/// How often a streamed answer reads the machine again, as docker does.
const EVERY: Duration = Duration::from_secs(1);

struct Sample {
    read_ns: u64,
    usage: Option<Usage>,
}

fn sample(config: &Config) -> Sample {
    Sample { read_ns: output::now_ns(), usage: machines::usage(config).ok().flatten() }
}

fn cpu(sample: Option<&Sample>) -> Value {
    let usage = sample.and_then(|s| s.usage);
    json!({
        "cpu_usage": {
            "total_usage": usage.and_then(|u| u.cpu_ns).unwrap_or(0),
            "usage_in_kernelmode": 0,
            "usage_in_usermode": 0,
        },
        "system_cpu_usage": usage.and_then(|u| u.system_ns).unwrap_or(0),
        "online_cpus": usage.map_or(0, |u| u.cpus),
        "throttling_data": { "periods": 0, "throttled_periods": 0, "throttled_time": 0 },
    })
}

fn answer(config: &Config, now: &Sample, before: Option<&Sample>) -> Value {
    let stamp = |ns: u64| if ns == 0 { "0001-01-01T00:00:00Z".to_string() } else { times::rfc3339_nanos(ns) };
    let memory = now.usage.map_or(json!({}), |u| json!({ "usage": u.memory, "limit": u.memory_limit, "stats": {} }));
    json!({
        "read": stamp(if now.usage.is_some() { now.read_ns } else { 0 }),
        "preread": stamp(before.filter(|b| b.usage.is_some()).map_or(0, |b| b.read_ns)),
        "id": config.id,
        "name": format!("/{}", config.name),
        "num_procs": 0,
        "pids_stats": {},
        "blkio_stats": {},
        "storage_stats": {},
        "networks": {},
        "memory_stats": memory,
        "cpu_stats": cpu(Some(now)),
        "precpu_stats": cpu(before),
    })
}

pub fn stats(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let stream = r.param("stream").is_none_or(|v| matches!(v, "1" | "true" | "True"));
    if !stream {
        let before = (!r.flag("one-shot") && engine::up(&config)).then(|| sample(&config));
        if before.is_some() {
            std::thread::sleep(EVERY);
        }
        c.json_answer(200, &answer(&config, &sample(&config), before.as_ref()))?;
        return Ok(After::KeepOpen);
    }
    c.stream(200, "application/json")?;
    let mut before: Option<Sample> = None;
    loop {
        let now = sample(&config);
        c.json_chunk(&answer(&config, &now, before.as_ref()))?;
        before = Some(now);
        if c.hung_up(EVERY) {
            break;
        }
    }
    c.end()?;
    Ok(After::Close)
}
