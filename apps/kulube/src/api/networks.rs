//! The network routes. A network is kept as a record with its labels, which compose reads; containers name the
//! networks they are on. `bridge`, `host` and `none` are always there, as in docker.

use super::After;
use super::containers::{filters, labels_pass};
use super::http::{Connection, Request};
use crate::refusal::Refusal;
use crate::{engine, machines, paths, times};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

const BUILT_IN: [&str; 3] = ["bridge", "host", "none"];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Network {
    name: String,
    id: String,
    labels: BTreeMap<String, String>,
    created: u64,
    #[serde(default)]
    internal: bool,
}

fn dir() -> PathBuf {
    paths::home().join("networks")
}

fn path(name: &str) -> PathBuf {
    dir().join(format!("{name}.json"))
}

/// Whether the network is internal, keeping the containers on it off the internet. A name with no record is not.
pub fn internal(name: &str) -> bool {
    !BUILT_IN.contains(&name)
        && std::fs::read(path(name))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Network>(&bytes).ok())
            .is_some_and(|network| network.internal)
}

/// A network's id: made from its name, so that the built-in ones keep theirs and a name always finds the same.
pub fn id_of(name: &str) -> String {
    use sha2::{Digest, Sha256};
    crate::oci::hex(&Sha256::digest(name.as_bytes()))
}

fn all() -> Result<Vec<Network>> {
    let mut networks: Vec<Network> = BUILT_IN
        .iter()
        .map(|name| Network {
            name: name.to_string(),
            id: id_of(name),
            labels: BTreeMap::new(),
            created: 0,
            internal: false,
        })
        .collect();
    if let Ok(entries) = std::fs::read_dir(dir()) {
        for entry in entries.flatten() {
            if let Ok(bytes) = std::fs::read(entry.path())
                && let Ok(network) = serde_json::from_slice::<Network>(&bytes)
            {
                networks.push(network);
            }
        }
    }
    Ok(networks)
}

/// Every network's name, the built-in ones first: read from the records' file names alone, so it is cheap to ask often.
pub(super) fn names() -> Vec<String> {
    let mut names: Vec<String> = BUILT_IN.iter().map(|n| n.to_string()).collect();
    if let Ok(entries) = std::fs::read_dir(dir()) {
        let mut kept: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".json")).map(str::to_string))
            .collect();
        kept.sort();
        names.extend(kept);
    }
    names
}

/// The name of the network a name or an id means; refused as docker refuses when there is none.
pub fn name_of(reference: &str) -> Result<String> {
    Ok(find(reference)?.name)
}

fn find(reference: &str) -> Result<Network> {
    all()?
        .into_iter()
        .find(|n| n.name == reference || n.id == reference || (reference.len() >= 12 && n.id.starts_with(reference)))
        .ok_or_else(|| Refusal::NoSuchNetwork(reference.to_string()).into())
}

fn describe(network: &Network) -> Result<Value> {
    let mut containers = Map::new();
    for config in engine::list()? {
        if config.networks.contains_key(&network.name) && engine::up(&config) {
            containers.insert(
                config.id.clone(),
                json!({ "Name": config.name, "EndpointID": "", "MacAddress": machines::mac(&config), "IPv4Address": "", "IPv6Address": "" }),
            );
        }
    }
    let driver = match network.name.as_str() {
        "host" => "host",
        "none" => "null",
        _ => "bridge",
    };
    Ok(json!({
        "Name": network.name,
        "Id": network.id,
        "Created": times::rfc3339(network.created),
        "Scope": "local",
        "Driver": driver,
        "EnableIPv4": true,
        "EnableIPv6": false,
        "IPAM": { "Driver": "default", "Options": null, "Config": [] },
        "Internal": network.internal,
        "Attachable": false,
        "Ingress": false,
        "ConfigFrom": { "Network": "" },
        "ConfigOnly": false,
        "Containers": containers,
        "Options": {},
        "Labels": network.labels,
    }))
}

pub fn list(c: &mut Connection, r: &Request) -> Result<After> {
    let filters = filters(r)?;
    let mut out = Vec::new();
    for network in all()? {
        let any = |key: &str, test: &dyn Fn(&str) -> bool| {
            filters.get(key).is_none_or(|values| values.iter().any(|v| test(v)))
        };
        if labels_pass(&network.labels, filters.get("label"))
            && any("name", &|v| network.name.contains(v))
            && any("id", &|v| network.id.starts_with(v))
        {
            out.push(describe(&network)?);
        }
    }
    c.json_answer(200, &Value::Array(out))?;
    Ok(After::KeepOpen)
}

pub fn create(c: &mut Connection, r: &Request) -> Result<After> {
    let body = c.json(r)?;
    let name = body.get("Name").and_then(Value::as_str).context("Name is missing")?.to_string();
    if !machines::valid_name(&name) {
        anyhow::bail!("{name} is not a network name");
    }
    if find(&name).is_ok() {
        c.error(409, &format!("network with name {name} already exists"))?;
        return Ok(After::KeepOpen);
    }
    let labels = body
        .get("Labels")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect())
        .unwrap_or_default();
    let network = Network {
        id: id_of(&name),
        name,
        labels,
        created: engine::now(),
        internal: body.get("Internal").and_then(Value::as_bool).unwrap_or(false),
    };
    std::fs::create_dir_all(dir())?;
    std::fs::write(path(&network.name), serde_json::to_vec_pretty(&network)?)?;
    c.json_answer(201, &json!({ "Id": network.id, "Warning": "" }))?;
    Ok(After::KeepOpen)
}

pub fn inspect(c: &mut Connection, id: &str) -> Result<After> {
    let value = describe(&find(id)?)?;
    c.json_answer(200, &value)?;
    Ok(After::KeepOpen)
}

pub fn remove(c: &mut Connection, id: &str) -> Result<After> {
    let network = find(id)?;
    if BUILT_IN.contains(&network.name.as_str()) {
        c.error(403, &format!("{} is a pre-defined network and cannot be removed", network.name))?;
        return Ok(After::KeepOpen);
    }
    std::fs::remove_file(path(&network.name))?;
    c.empty(204)?;
    Ok(After::KeepOpen)
}

fn change(r: &Request, c: &mut Connection, id: &str, join: bool) -> Result<After> {
    let body = c.json(r)?;
    let network = find(id)?;
    let container = body.get("Container").and_then(Value::as_str).context("Container is missing")?;
    let mut config = engine::find(container)?;
    if join {
        let aliases = body
            .pointer("/EndpointConfig/Aliases")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        config.networks.insert(network.name.clone(), aliases);
    } else {
        config.networks.remove(&network.name);
    }
    machines::save(&config)?;
    crate::neighbors::changed();
    // The container is on its networks either way; that its internet follows them is said in the log when it cannot.
    if let Err(e) = machines::apply_internet(&config) {
        eprintln!("kulube: {}'s internet does not follow its networks: {e:#}", config.name);
    }
    c.empty(200)?;
    Ok(After::KeepOpen)
}

pub fn connect(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    change(r, c, id, true)
}

pub fn disconnect(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    change(r, c, id, false)
}

/// Switches a container's internet on or off (`{"On": bool}`), at once when it runs and from its next start in any
/// case. Its networks and its peers stay as they are.
pub fn internet(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let body = c.json(r)?;
    let on = body.get("On").and_then(Value::as_bool).context("On is missing")?;
    let mut config = engine::find(id)?;
    config.offline = !on;
    machines::apply_internet(&config)?;
    machines::save(&config)?;
    c.json_answer(200, &json!({ "Switch": on, "Reaches": machines::online(&config) }))?;
    Ok(After::KeepOpen)
}
