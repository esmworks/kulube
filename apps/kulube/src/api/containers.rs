//! The `/containers` routes: containers made, listed, inspected, started, stopped, waited on, joined, read from and
//! removed, in the shapes docker's clients decode.

use super::After;
use super::http::{Connection, Request};
use crate::engine::{self, Create};
use crate::machines::{self, Config, Control, Port};
use crate::output;
use crate::refusal::Refusal;
use crate::{copy, times};
use anyhow::{Context, Result, bail};
use kulube_protocol::{frame, read_frame, write_frame};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long an attach made before the container starts waits for the start.
const ATTACH_WAIT: Duration = Duration::from_secs(300);

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    match value? {
        Value::Array(items) => Some(items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()),
        Value::String(text) => Some(vec![text.clone()]),
        _ => None,
    }
}

/// The networks docker means by a network mode or none: the default bridge.
pub fn default_network(mode: Option<&str>) -> Option<&str> {
    match mode {
        None | Some("" | "default" | "bridge") => Some("bridge"),
        Some("none") => None,
        Some(other) => Some(other),
    }
}

/// What a create request's body asks for.
fn spec(name: Option<String>, body: &Value) -> Result<Create> {
    let host = body.get("HostConfig").cloned().unwrap_or(Value::Null);
    let image = body.get("Image").and_then(Value::as_str).context("Image is missing")?.to_string();
    let mut volumes = Vec::new();
    for bind in strings(host.get("Binds")).unwrap_or_default() {
        let mut parts = bind.split(':');
        let (source, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        if source.starts_with('/') || source.starts_with('.') || source.contains('\\') {
            return Err(Refusal::Unsupported(format!("mounting the host's folder {source}")).into());
        }
        volumes.push((source.to_string(), target.to_string()));
    }
    for mount in host.get("Mounts").and_then(Value::as_array).cloned().unwrap_or_default() {
        let kind = mount.get("Type").and_then(Value::as_str).unwrap_or("volume");
        let source = mount.get("Source").and_then(Value::as_str).unwrap_or("");
        let target = mount.get("Target").and_then(Value::as_str).unwrap_or("");
        match kind {
            "volume" if !source.is_empty() => volumes.push((source.to_string(), target.to_string())),
            "volume" | "tmpfs" => {}
            other => return Err(Refusal::Unsupported(format!("a {other} mount of {source}")).into()),
        }
    }
    let mut ports = Vec::new();
    if let Some(bindings) = host.get("PortBindings").and_then(Value::as_object) {
        for (key, list) in bindings {
            let (number, protocol) = key.split_once('/').unwrap_or((key, "tcp"));
            if protocol != "tcp" {
                return Err(Refusal::Unsupported(format!("publishing the {protocol} port {number}")).into());
            }
            let port: u16 = number.parse().with_context(|| format!("{key} is not a port"))?;
            for binding in list.as_array().cloned().unwrap_or_default() {
                let host_ip = binding.get("HostIp").and_then(Value::as_str).filter(|ip| !ip.is_empty());
                let host_port = binding.get("HostPort").and_then(Value::as_str).filter(|p| !p.is_empty());
                ports.push(Port {
                    host_ip: host_ip.unwrap_or("0.0.0.0").to_string(),
                    host_port: host_port.map(str::parse).transpose().context("HostPort")?.unwrap_or(0),
                    port,
                });
            }
        }
    }
    if host.get("PublishAllPorts").and_then(Value::as_bool) == Some(true)
        && let Some(exposed) = body.get("ExposedPorts").and_then(Value::as_object)
    {
        for key in exposed.keys() {
            let (number, protocol) = key.split_once('/').unwrap_or((key, "tcp"));
            if protocol == "tcp"
                && let Ok(port) = number.parse()
                && !ports.iter().any(|p: &Port| p.port == port)
            {
                ports.push(Port { host_ip: "0.0.0.0".into(), host_port: 0, port });
            }
        }
    }
    let mode = host.get("NetworkMode").and_then(Value::as_str);
    let mut networks: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(network) = default_network(mode) {
        networks.insert(network.to_string(), Vec::new());
    }
    if let Some(endpoints) = body.pointer("/NetworkingConfig/EndpointsConfig").and_then(Value::as_object) {
        for (network, endpoint) in endpoints {
            networks.insert(network.clone(), strings(endpoint.get("Aliases")).unwrap_or_default());
        }
    }
    let nano_cpus = host.get("NanoCpus").and_then(Value::as_u64).filter(|n| *n > 0);
    let quota = host.get("CpuQuota").and_then(Value::as_i64).filter(|q| *q > 0);
    let period = host.get("CpuPeriod").and_then(Value::as_i64).filter(|p| *p > 0).unwrap_or(100_000);
    let cpus = nano_cpus.map(|n| n as f64 / 1e9).or(quota.map(|q| q as f64 / period as f64));
    let memory = host.get("Memory").and_then(Value::as_u64).filter(|m| *m > 0).map(|m| m >> 20);
    let shm = host.get("ShmSize").and_then(Value::as_u64).filter(|s| *s > 0).map(|s| format!("{}m", s >> 20));
    let labels = body
        .get("Labels")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default();
    Ok(Create {
        name,
        image,
        command: strings(body.get("Cmd")),
        entrypoint: strings(body.get("Entrypoint")),
        env: strings(body.get("Env")).unwrap_or_default(),
        labels,
        hostname: body.get("Hostname").and_then(Value::as_str).map(str::to_string),
        memory_mb: memory,
        cpus,
        shm,
        network: !networks.is_empty(),
        workdir: body.get("WorkingDir").and_then(Value::as_str).filter(|w| !w.is_empty()).map(str::to_string),
        volumes,
        tty: body.get("Tty").and_then(Value::as_bool).unwrap_or(false),
        stdin: body.get("OpenStdin").and_then(Value::as_bool).unwrap_or(false),
        ports,
        auto_remove: host.get("AutoRemove").and_then(Value::as_bool).unwrap_or(false),
        networks,
    })
}

pub fn create(c: &mut Connection, r: &Request) -> Result<After> {
    let body = c.json(r)?;
    let name = r.param("name").filter(|n| !n.is_empty()).map(|n| n.trim_start_matches('/').to_string());
    let image = body.get("Image").and_then(Value::as_str).unwrap_or("").to_string();
    if crate::images::find(&image)?.is_none() {
        return Err(Refusal::NoSuchImage(image).into());
    }
    let config = engine::create(spec(name, &body)?)?;
    c.json_answer(201, &json!({ "Id": config.id, "Warnings": [] }))?;
    Ok(After::KeepOpen)
}

fn port_map(ports: &[Port]) -> Value {
    let mut map = Map::new();
    for port in ports {
        let entry = map.entry(format!("{}/tcp", port.port)).or_insert_with(|| json!([]));
        if let Some(list) = entry.as_array_mut() {
            list.push(json!({ "HostIp": port.host_ip, "HostPort": port.host_port.to_string() }));
        }
    }
    Value::Object(map)
}

fn status_of(config: &Config, running: bool, state: &output::State) -> (&'static str, String) {
    let now = output::now_ns();
    let ago = |ns: u64| times::human(now.saturating_sub(ns) / 1_000_000_000);
    // A machine kulube 0.1.0 started has no start time to count from.
    if running && state.started_ns == 0 {
        ("running", "Up".into())
    } else if running {
        ("running", format!("Up {}", ago(state.started_ns)))
    } else if state.started_ns == 0 {
        ("created", "Created".into())
    } else {
        let _ = config;
        (
            "exited",
            format!("Exited ({}) {} ago", state.exit_code.unwrap_or(137), ago(state.finished_ns.max(state.started_ns))),
        )
    }
}

fn networks_json(config: &Config) -> Value {
    let mut map = Map::new();
    for (network, aliases) in &config.networks {
        map.insert(
            network.clone(),
            json!({
                "Aliases": aliases,
                "NetworkID": crate::api::networks::id_of(network),
                "EndpointID": "",
                "Gateway": "",
                "IPAddress": config.address.clone().unwrap_or_default(),
                "IPPrefixLen": if config.address.is_some() { 16 } else { 0 },
                "MacAddress": machines::mac(config),
                "DNSNames": aliases,
            }),
        );
    }
    Value::Object(map)
}

fn summary(config: &Config) -> Value {
    let running = engine::up(config);
    let state = output::state(&config.name);
    let (status_name, status) = status_of(config, running, &state);
    let ports: Vec<Value> = if running { &state.ports } else { &config.ports }
        .iter()
        .map(|p| json!({ "IP": p.host_ip, "PrivatePort": p.port, "PublicPort": p.host_port, "Type": "tcp" }))
        .collect();
    json!({
        "Id": config.id,
        "Names": [format!("/{}", config.name)],
        "Image": config.image,
        "ImageID": config.image_id,
        "Command": config.argv.join(" "),
        "Created": config.created,
        "Ports": ports,
        "Labels": config.labels,
        "State": status_name,
        "Status": status,
        "HostConfig": { "NetworkMode": config.networks.keys().next().cloned().unwrap_or_else(|| "none".into()) },
        "NetworkSettings": { "Networks": networks_json(config) },
        "Mounts": mounts(config),
        "Internet": { "Switch": !config.offline, "Reaches": machines::online(config) },
    })
}

fn mounts(config: &Config) -> Vec<Value> {
    config
        .volumes
        .iter()
        .map(|(volume, folder)| {
            json!({ "Type": "volume", "Name": volume, "Source": machines::volume_disk(volume), "Destination": folder, "Driver": "local", "Mode": "", "RW": true, "Propagation": "" })
        })
        .collect()
}

/// Docker's list filters: `{"label":["a=b"],"status":["running"]}`, or the older `{"label":{"a=b":true}}`.
pub fn filters(r: &Request) -> Result<BTreeMap<String, Vec<String>>> {
    let Some(text) = r.param("filters").filter(|t| !t.is_empty()) else { return Ok(BTreeMap::new()) };
    let value: Value = serde_json::from_str(text).context("filters is not JSON")?;
    let mut out = BTreeMap::new();
    for (key, values) in value.as_object().cloned().unwrap_or_default() {
        let list = match values {
            Value::Array(items) => items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            Value::Object(map) => map.keys().cloned().collect(),
            _ => Vec::new(),
        };
        out.insert(key, list);
    }
    Ok(out)
}

/// Whether labels pass `label` filters: each value is `key` or `key=value`, and all must hold.
pub fn labels_pass(labels: &BTreeMap<String, String>, wanted: Option<&Vec<String>>) -> bool {
    wanted.is_none_or(|wanted| {
        wanted.iter().all(|w| match w.split_once('=') {
            Some((k, v)) => labels.get(k).is_some_and(|have| have == v),
            None => labels.contains_key(w),
        })
    })
}

pub fn list(c: &mut Connection, r: &Request) -> Result<After> {
    let all = r.flag("all");
    let filters = filters(r)?;
    let mut out = Vec::new();
    for config in engine::list()? {
        let running = engine::up(&config);
        let state = output::state(&config.name);
        let (status_name, _) = status_of(&config, running, &state);
        let any = |key: &str, test: &dyn Fn(&str) -> bool| {
            filters.get(key).is_none_or(|values| values.iter().any(|v| test(v)))
        };
        let passes = (all || running || filters.contains_key("status"))
            && labels_pass(&config.labels, filters.get("label"))
            && any("name", &|v| config.name.contains(v.trim_start_matches('/')))
            && any("id", &|v| config.id.starts_with(v))
            && any("status", &|v| v == status_name)
            && any("ancestor", &|v| v == config.image || v == config.image_id)
            && any("network", &|v| config.networks.contains_key(v));
        if passes {
            out.push(summary(&config));
        }
    }
    c.json_answer(200, &Value::Array(out))?;
    Ok(After::KeepOpen)
}

pub fn inspect(c: &mut Connection, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let running = engine::up(&config);
    let state = output::state(&config.name);
    let (status_name, _) = status_of(&config, running, &state);
    let ports = if running { &state.ports } else { &config.ports };
    let exposed: Map<String, Value> = config.ports.iter().map(|p| (format!("{}/tcp", p.port), json!({}))).collect();
    let stamp = |ns: u64| if ns == 0 { "0001-01-01T00:00:00Z".to_string() } else { times::rfc3339_nanos(ns) };
    let network_mode = config.networks.keys().next().cloned().unwrap_or_else(|| "none".into());
    let (path, args) = config.argv.split_first().map(|(p, a)| (p.clone(), a.to_vec())).unwrap_or_default();
    let value = json!({
        "Id": config.id,
        "Created": times::rfc3339(config.created),
        "Path": path,
        "Args": args,
        "State": {
            "Status": status_name,
            "Running": running,
            "Paused": false,
            "Restarting": false,
            "OOMKilled": false,
            "Dead": false,
            "Pid": 0,
            "ExitCode": if running { 0 } else { state.exit_code.unwrap_or(0) },
            "Error": "",
            "StartedAt": stamp(state.started_ns),
            "FinishedAt": if running { stamp(0) } else { stamp(state.finished_ns) },
        },
        "Image": config.image_id,
        "ResolvConfPath": "",
        "HostnamePath": "",
        "HostsPath": "",
        "LogPath": output::log_path(&config.name),
        "Name": format!("/{}", config.name),
        "RestartCount": 0,
        "Driver": "kulube",
        "Platform": "linux",
        "MountLabel": "",
        "ProcessLabel": "",
        "AppArmorProfile": "",
        "HostConfig": {
            "Binds": config.volumes.iter().map(|(v, f)| format!("{v}:{f}")).collect::<Vec<_>>(),
            "NetworkMode": network_mode,
            "PortBindings": port_map(&config.ports),
            "AutoRemove": config.auto_remove,
            "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 },
            "Memory": config.memory_mb << 20,
            "NanoCpus": config.cpus as u64 * 1_000_000_000,
            "ShmSize": machines::megabytes(&config.shm).unwrap_or(64) << 20,
            "LogConfig": { "Type": "json-file", "Config": {} },
            "Privileged": false,
            "Init": false,
        },
        "GraphDriver": { "Name": "kulube", "Data": null },
        "Internet": { "Switch": !config.offline, "Reaches": machines::online(&config) },
        "Mounts": mounts(&config),
        "Config": {
            "Hostname": config.hostname,
            "Domainname": "",
            "User": "",
            "AttachStdin": false,
            "AttachStdout": false,
            "AttachStderr": false,
            "ExposedPorts": exposed,
            "Tty": config.tty,
            "OpenStdin": config.stdin,
            "StdinOnce": false,
            "Env": config.env,
            "Cmd": config.argv,
            "Image": config.image,
            "Volumes": null,
            "WorkingDir": config.workdir,
            "Entrypoint": null,
            "OnBuild": null,
            "Labels": config.labels,
        },
        "NetworkSettings": {
            "Bridge": "",
            "SandboxID": "",
            "Ports": port_map(ports),
            "SandboxKey": "",
            "IPAddress": config.address.clone().unwrap_or_default(),
            "IPPrefixLen": if config.address.is_some() { 16 } else { 0 },
            "Gateway": "",
            "MacAddress": machines::mac(&config),
            "Networks": networks_json(&config),
        },
    });
    c.json_answer(200, &value)?;
    Ok(After::KeepOpen)
}

pub fn start(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let _ = c.body(r)?;
    let config = engine::find(id)?;
    if engine::up(&config) {
        c.empty(304)?;
    } else {
        engine::start(&config)?;
        c.empty(204)?;
    }
    Ok(After::KeepOpen)
}

fn grace(r: &Request) -> u32 {
    r.param("t").or(r.param("timeout")).and_then(|t| t.parse::<i64>().ok()).map_or(10, |t| t.max(0) as u32)
}

pub fn stop(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    if !engine::up(&config) {
        c.empty(304)?;
    } else {
        engine::stop(&config, grace(r))?;
        c.empty(204)?;
    }
    Ok(After::KeepOpen)
}

pub fn restart(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    engine::stop(&config, grace(r))?;
    engine::start(&config)?;
    c.empty(204)?;
    Ok(After::KeepOpen)
}

/// A kill ends the machine at once; the signal is not passed on, since the machine ends with its process anyway.
pub fn kill(c: &mut Connection, _r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    if !engine::up(&config) {
        return Err(Refusal::NotRunning(config.id).into());
    }
    engine::stop(&config, 0)?;
    c.empty(204)?;
    Ok(After::KeepOpen)
}

pub fn remove(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    engine::remove(&config, r.flag("force"))?;
    c.empty(204)?;
    Ok(After::KeepOpen)
}

/// Answers once the container has stopped (`not-running`, the default), stopped after running (`next-exit`), or is
/// gone (`removed`). The head goes out at once, as docker's does, so a client knows the wait has begun.
pub fn wait(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let condition = r.param("condition").unwrap_or("not-running").to_string();
    let began = output::state(&config.name).started_ns;
    c.stream(200, "application/json")?;
    let mut seen_running = false;
    let mut last = output::state(&config.name);
    loop {
        let here = machines::load(&config.name)?.is_some();
        let running = here && engine::up(&config);
        if here {
            last = output::state(&config.name);
        }
        seen_running |= running;
        let done = !here
            || match condition.as_str() {
                "removed" => false,
                "next-exit" => !running && (seen_running || last.started_ns != began) && last.exit_code.is_some(),
                _ => !running,
            };
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    c.json_chunk(&json!({ "StatusCode": last.exit_code.unwrap_or(0), "Error": null }))?;
    c.end()?;
    Ok(After::KeepOpen)
}

/// A frame of docker's multiplexed stream: the stream's kind, three zeros, the length and the bytes.
pub fn mux(kind: u8, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + bytes.len());
    out.push(kind);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
    out
}

/// The bytes the client sent after the request's head, and the connection to read the rest from: the hijacked
/// connection's input.
pub fn hijacked_input(c: &mut Connection) -> Result<impl Read + Send + use<>> {
    let buffered = c.reader.buffer().to_vec();
    c.reader.consume(buffered.len());
    Ok(std::io::Cursor::new(buffered).chain(c.reader.get_ref().try_clone()?))
}

/// Passes a joined process's frames to a hijacked connection until the process's exit, and the client's input to it
/// through `input_to`, the one writer every sender of frames to the process shares.
pub fn pump(
    c: &mut Connection,
    mut from: crate::local::UnixStream,
    input_to: Option<Arc<Mutex<crate::local::UnixStream>>>,
    tty: bool,
    mut on_exit: impl FnMut(i32),
) -> Result<()> {
    if let Some(to) = input_to {
        let mut input = hijacked_input(c)?;
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match input.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let mut to = to.lock().unwrap_or_else(|p| p.into_inner());
                        let _ = write_frame(&mut *to, frame::STDIN_END, &[]);
                        // A terminal's input ends only when the terminal closes, which hangs up what runs in it: the
                        // process would otherwise wait at its prompt with nobody to see it, as nothing it writes fails.
                        if tty {
                            let _ = to.shutdown(std::net::Shutdown::Write);
                        }
                        return;
                    }
                    Ok(n) => {
                        let mut to = to.lock().unwrap_or_else(|p| p.into_inner());
                        let Some(data) = buf.get(..n) else { return };
                        if write_frame(&mut *to, frame::STDIN, data).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
    loop {
        match read_frame(&mut from) {
            Ok(Some((kind @ (frame::STDOUT | frame::STDERR), bytes))) => {
                let out = if tty { bytes } else { mux(kind, &bytes) };
                if c.writer.write_all(&out).is_err() {
                    break;
                }
            }
            Ok(Some((frame::EXIT, code))) => {
                on_exit(code.try_into().map(i32::from_be_bytes).unwrap_or(0));
                break;
            }
            Ok(Some((frame::FAILED, why))) => {
                let message = format!("{}\r\n", String::from_utf8_lossy(&why));
                let bytes = if tty { message.into_bytes() } else { mux(frame::STDERR, message.as_bytes()) };
                let _ = c.writer.write_all(&bytes);
                on_exit(126);
                break;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
    let _ = c.writer.flush();
    let _ = c.writer.shutdown(std::net::Shutdown::Both);
    Ok(())
}

fn content_type(tty: bool) -> &'static str {
    if tty { "application/vnd.docker.raw-stream" } else { "application/vnd.docker.multiplexed-stream" }
}

pub fn attach(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let (stdin, stream, logs) = (r.flag("stdin"), r.flag("stream"), r.flag("logs"));
    let (_, end) = output::read_from(&config.name, 0)?;
    c.hijack(r, content_type(config.tty))?;
    if !stream {
        if logs {
            for record in output::read_from(&config.name, 0)?.0 {
                let bytes = if config.tty { record.bytes } else { mux(record.kind, &record.bytes) };
                c.writer.write_all(&bytes)?;
            }
        }
        let _ = c.writer.shutdown(std::net::Shutdown::Both);
        return Ok(After::Close);
    }
    let began = std::time::Instant::now();
    // The machine, not its process: a process that ends at once still has its output to give while the machine waits.
    while !machines::running(&config) {
        if began.elapsed() > ATTACH_WAIT || machines::load(&config.name)?.is_none() {
            let _ = c.writer.shutdown(std::net::Shutdown::Both);
            return Ok(After::Close);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut daemon = engine::connect(&config)?;
    machines::send(&mut daemon, &Control::Attach { stdin, from: Some(if logs { 0 } else { end }) })?;
    let input_to = if stdin { Some(Arc::new(Mutex::new(daemon.try_clone()?))) } else { None };
    pump(c, daemon, input_to, config.tty, |_| {})?;
    Ok(After::Close)
}

pub fn resize(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let rows = r.param("h").and_then(|h| h.parse().ok()).unwrap_or(24);
    let cols = r.param("w").and_then(|w| w.parse().ok()).unwrap_or(80);
    if let Some(mut daemon) = machines::connect(&config) {
        let _ = machines::send(&mut daemon, &Control::Resize { rows, cols });
    }
    c.empty(200)?;
    Ok(After::KeepOpen)
}

pub fn logs(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let (want_out, want_err) = (r.flag("stdout"), r.flag("stderr"));
    let (follow, stamps) = (r.flag("follow"), r.flag("timestamps"));
    let tail = r.param("tail").filter(|t| *t != "all").and_then(|t| t.parse::<usize>().ok());
    let since_ns = r.param("since").and_then(|s| s.parse::<f64>().ok()).map(|s| (s * 1e9) as u64).unwrap_or(0);
    c.stream(200, content_type(config.tty))?;
    let send = |c: &mut Connection, records: Vec<output::Record>| -> Result<()> {
        for record in records {
            let wanted = if record.kind == frame::STDERR { want_err } else { want_out };
            if !wanted || record.time_ns < since_ns {
                continue;
            }
            let mut bytes = Vec::new();
            if stamps {
                for line in record.bytes.split_inclusive(|b| *b == b'\n') {
                    bytes.extend_from_slice(format!("{} ", times::rfc3339_nanos(record.time_ns)).as_bytes());
                    bytes.extend_from_slice(line);
                }
            } else {
                bytes = record.bytes;
            }
            c.chunk(&if config.tty { bytes } else { mux(record.kind, &bytes) })?;
        }
        Ok(())
    };
    let (records, mut offset) = output::read_from(&config.name, 0)?;
    send(c, crate::attach::lines(records, tail))?;
    if follow {
        loop {
            let running = engine::up(&config);
            let (records, next) = output::read_from(&config.name, offset)?;
            offset = next;
            send(c, records)?;
            if !running {
                break;
            }
            if c.hung_up(Duration::from_millis(100)) {
                return Ok(After::Close);
            }
        }
    }
    c.end()?;
    Ok(After::KeepOpen)
}

/// Docker's stat of a path, as the `X-Docker-Container-Path-Stat` header carries it: JSON in base64, with Go's file
/// mode bits.
fn path_stat_header(stat: &kulube_protocol::PathStat) -> String {
    let kind = stat.mode & 0o170000;
    let mut mode = stat.mode & 0o777;
    if kind == 0o040000 {
        mode |= 1 << 31;
    } else if kind == 0o120000 {
        mode |= 1 << 27;
    }
    let value = json!({
        "name": stat.name,
        "size": stat.size,
        "mode": mode,
        "mtime": times::rfc3339(stat.mtime.max(0) as u64),
        "linkTarget": stat.link_target,
    });
    base64(&serde_json::to_vec(&value).unwrap_or_default())
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let n = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for i in 0..4 {
            if i <= chunk.len() {
                // The index is masked to six bits, so it is inside the 64-entry table.
                out.extend(TABLE.get((n >> (18 - 6 * i) & 63) as usize).map(|b| *b as char));
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn stat_answer(c: &mut Connection, status: u16, stat: &kulube_protocol::PathStat, content_type: &str) -> Result<()> {
    c.started = true;
    write!(
        c.writer,
        "HTTP/1.1 {status} OK\r\nApi-Version: {}\r\nX-Docker-Container-Path-Stat: {}\r\nContent-Type: {content_type}\r\n",
        super::API_VERSION,
        path_stat_header(stat)
    )?;
    Ok(())
}

fn path_param(r: &Request) -> Result<String> {
    r.param("path").map(str::to_string).filter(|p| !p.is_empty()).ok_or_else(|| anyhow::anyhow!("path is missing"))
}

pub fn archive_stat(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let stat = copy::stat(&config, &path_param(r)?)?;
    stat_answer(c, 200, &stat, "application/json")?;
    c.writer.write_all(b"Content-Length: 0\r\n\r\n")?;
    c.writer.flush()?;
    Ok(After::KeepOpen)
}

pub fn archive_get(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let path = path_param(r)?;
    let stat = copy::stat(&config, &path)?;
    let mut tar = Vec::new();
    copy::archive(&config, &path, &mut tar)?;
    stat_answer(c, 200, &stat, "application/x-tar")?;
    write!(c.writer, "Content-Length: {}\r\n\r\n", tar.len())?;
    c.writer.write_all(&tar)?;
    c.writer.flush()?;
    Ok(After::KeepOpen)
}

pub fn archive_put(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let config = engine::find(id)?;
    let path = path_param(r)?;
    let target = copy::stat(&config, &path)?;
    if !copy::is_dir(&target) {
        let _ = c.body(r);
        bail!("{path} is not a folder");
    }
    let mut body = c.body_reader(r);
    copy::extract(&config, &path, &mut body)?;
    drop(body);
    c.empty(200)?;
    Ok(After::KeepOpen)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads_as_the_standard_says() {
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn a_create_body_reads_as_docker_sends_it() {
        let body = json!({
            "Image": "alpine:3.20",
            "Cmd": ["sh", "-c", "echo hi"],
            "Env": ["A=1"],
            "Tty": true,
            "OpenStdin": true,
            "Labels": { "com.docker.compose.service": "web" },
            "HostConfig": {
                "Binds": ["data:/data:rw"],
                "PortBindings": { "80/tcp": [{ "HostIp": "", "HostPort": "8080" }] },
                "NanoCpus": 1_500_000_000u64,
                "Memory": 536_870_912u64,
                "NetworkMode": "app_default",
                "AutoRemove": true
            },
            "NetworkingConfig": { "EndpointsConfig": { "app_default": { "Aliases": ["web"] } } }
        });
        let spec = spec(Some("web-1".into()), &body).unwrap();
        assert_eq!(spec.command.as_deref(), Some(&["sh".to_string(), "-c".into(), "echo hi".into()][..]));
        assert_eq!(spec.volumes, vec![("data".to_string(), "/data".to_string())]);
        assert_eq!(spec.ports, vec![Port { host_ip: "0.0.0.0".into(), host_port: 8080, port: 80 }]);
        assert_eq!((spec.cpus, spec.memory_mb), (Some(1.5), Some(512)));
        assert_eq!(spec.networks["app_default"], vec!["web".to_string()]);
        assert!(spec.tty && spec.stdin && spec.auto_remove && spec.network);
        assert!(super::spec(None, &json!({ "Image": "x", "HostConfig": { "Binds": ["/etc:/etc"] } })).is_err());
    }
}
