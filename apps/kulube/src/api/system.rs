//! `/_ping`, `/version` and `/info`: how a client learns there is a daemon, which API it speaks and what it holds.

use super::http::{Connection, Request};
use super::{API_VERSION, After, MIN_API_VERSION};
use crate::{engine, images};
use anyhow::Result;
use serde_json::json;
use std::io::Write;

pub fn ping(c: &mut Connection, r: &Request) -> Result<After> {
    c.started = true;
    let body: &[u8] = if r.method == "HEAD" { b"" } else { b"OK" };
    write!(
        c.writer,
        "HTTP/1.1 200 OK\r\nApi-Version: {API_VERSION}\r\nOstype: linux\r\nDocker-Experimental: false\r\nBuilder-Version: 1\r\nCache-Control: no-cache, no-store, must-revalidate\r\nPragma: no-cache\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: 2\r\n\r\n"
    )?;
    c.writer.write_all(body)?;
    c.writer.flush()?;
    Ok(After::KeepOpen)
}

fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    }
}

pub fn version(c: &mut Connection) -> Result<After> {
    let version = env!("CARGO_PKG_VERSION");
    c.json_answer(
        200,
        &json!({
            "Platform": { "Name": "kulube" },
            "Components": [{ "Name": "Engine", "Version": version, "Details": { "ApiVersion": API_VERSION, "MinAPIVersion": MIN_API_VERSION, "Os": "linux", "Arch": arch() } }],
            "Version": version,
            "ApiVersion": API_VERSION,
            "MinAPIVersion": MIN_API_VERSION,
            "GitCommit": "",
            "GoVersion": "",
            "Os": "linux",
            "Arch": arch(),
            "KernelVersion": "6.18",
            "BuildTime": "",
        }),
    )?;
    Ok(After::KeepOpen)
}

pub fn info(c: &mut Connection) -> Result<After> {
    let all = engine::list()?;
    let running = all.iter().filter(|config| engine::up(config)).count();
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    c.json_answer(
        200,
        &json!({
            "ID": "kulube",
            "Containers": all.len(),
            "ContainersRunning": running,
            "ContainersPaused": 0,
            "ContainersStopped": all.len() - running,
            "Images": images::tags()?.len(),
            "Driver": "kulube",
            "DriverStatus": [],
            "Plugins": { "Volume": ["local"], "Network": ["bridge", "null"], "Authorization": null, "Log": ["kulube"] },
            "MemoryLimit": true,
            "SwapLimit": false,
            "CpuCfsPeriod": false,
            "CpuCfsQuota": false,
            "KernelVersion": "6.18",
            "OperatingSystem": "kulube",
            "OSType": "linux",
            "OSVersion": "",
            "Architecture": arch(),
            "NCPU": cpus,
            "MemTotal": 0,
            "IndexServerAddress": "https://index.docker.io/v1/",
            "RegistryConfig": { "IndexConfigs": {}, "InsecureRegistryCIDRs": [], "Mirrors": [] },
            "DockerRootDir": crate::paths::home(),
            "Name": "kulube",
            "Labels": [],
            "ExperimentalBuild": false,
            "ServerVersion": env!("CARGO_PKG_VERSION"),
            "Runtimes": { "kulube": { "path": "kulube" } },
            "DefaultRuntime": "kulube",
            "Swarm": { "LocalNodeState": "inactive", "ControlAvailable": false, "NodeID": "", "NodeAddr": "" },
            "LiveRestoreEnabled": false,
            "Isolation": "",
            "SecurityOptions": [],
            "Warnings": [],
            "SystemTime": crate::times::rfc3339_nanos(crate::output::now_ns()),
        }),
    )?;
    Ok(After::KeepOpen)
}
