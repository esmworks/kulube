//! The image routes: listed, inspected, pulled, tagged, removed and built, in docker's shapes. A build runs kulube's own
//! builder as a child process and passes its words on as docker's build stream.

use super::After;
use super::containers::{filters, labels_pass};
use super::http::{Connection, Request};
use crate::images::{self, Image};
use crate::refusal::Refusal;
use crate::{engine, times};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, Read};

fn size(id: &str) -> u64 {
    let Ok(meta) = std::fs::metadata(images::disk_path(id)) else { return 0 };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.blocks() * 512
    }
    #[cfg(not(unix))]
    {
        meta.len()
    }
}

/// Every kept image with the tags that name it.
fn tagged() -> Result<BTreeMap<String, (Image, Vec<String>)>> {
    let mut by_id: BTreeMap<String, (Image, Vec<String>)> = BTreeMap::new();
    for (tag, id) in images::tags()? {
        if let Some(entry) = by_id.get_mut(&id) {
            entry.1.push(tag);
        } else if let Some(image) = images::by_id(&id)? {
            by_id.insert(id, (image, vec![tag]));
        }
    }
    Ok(by_id)
}

fn labels(image: &Image) -> BTreeMap<String, String> {
    image.config.labels.clone().unwrap_or_default()
}

pub fn list(c: &mut Connection, r: &Request) -> Result<After> {
    let filters = filters(r)?;
    let mut out = Vec::new();
    for (id, (image, tags)) in tagged()? {
        let reference_ok = filters.get("reference").is_none_or(|wanted| {
            wanted.iter().any(|w| tags.iter().any(|t| t == w || t.rsplit_once(':').is_some_and(|(repo, _)| repo == w)))
        });
        if !reference_ok || !labels_pass(&labels(&image), filters.get("label")) {
            continue;
        }
        let size = size(&id);
        out.push(json!({
            "Id": id,
            "ParentId": "",
            "RepoTags": tags,
            "RepoDigests": [],
            "Created": image.created,
            "Size": size,
            "VirtualSize": size,
            "SharedSize": -1,
            "Labels": labels(&image),
            "Containers": -1,
        }));
    }
    c.json_answer(200, &Value::Array(out))?;
    Ok(After::KeepOpen)
}

pub fn inspect(c: &mut Connection, name: &str) -> Result<After> {
    let image = images::find(name)?.ok_or_else(|| Refusal::NoSuchImage(name.to_string()))?;
    let tags: Vec<String> = images::tags()?.into_iter().filter(|(_, id)| *id == image.id).map(|(t, _)| t).collect();
    let config = &image.config;
    let exposed: Map<String, Value> =
        config.exposed_ports.clone().unwrap_or_default().into_keys().map(|k| (k, json!({}))).collect();
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    };
    c.json_answer(
        200,
        &json!({
            "Id": image.id,
            "RepoTags": tags,
            "RepoDigests": [],
            "Parent": "",
            "Comment": "",
            "Created": times::rfc3339(image.created),
            "DockerVersion": "",
            "Author": "",
            "Config": {
                "Env": config.env,
                "Cmd": config.cmd,
                "Entrypoint": config.entrypoint,
                "WorkingDir": config.working_dir.clone().unwrap_or_default(),
                "Labels": labels(&image),
                "ExposedPorts": exposed,
                "User": config.user.clone().unwrap_or_default(),
                "Volumes": null,
                "OnBuild": null,
            },
            "Architecture": arch,
            "Os": "linux",
            "Size": size(&image.id),
            "GraphDriver": { "Name": "kulube", "Data": null },
            "RootFS": { "Type": "layers", "Layers": [] },
            "Metadata": { "LastTagTime": "0001-01-01T00:00:00Z" },
        }),
    )?;
    Ok(After::KeepOpen)
}

/// `fromImage` with `tag` as docker's clients send them: `alpine` and `3.20`, or a digest as the tag.
fn reference(r: &Request) -> Result<String> {
    let image = r.param("fromImage").filter(|i| !i.is_empty()).context("fromImage is missing")?;
    Ok(match r.param("tag").filter(|t| !t.is_empty()) {
        Some(digest) if digest.starts_with("sha256:") => format!("{image}@{digest}"),
        Some(tag) => format!("{image}:{tag}"),
        None if image.rsplit_once(':').is_some_and(|(_, t)| !t.contains('/')) => image.to_string(),
        None => format!("{image}:latest"),
    })
}

pub fn pull(c: &mut Connection, r: &Request) -> Result<After> {
    let _ = c.body(r)?;
    if r.param("fromSrc").is_some() {
        return Err(Refusal::Unsupported("importing an image from a file".into()).into());
    }
    let name = reference(r)?;
    c.stream(200, "application/json")?;
    let tag = name.rsplit_once([':', '@']).map(|(_, t)| t).unwrap_or("latest");
    c.json_chunk(
        &json!({ "status": format!("Pulling from {}", name.split([':', '@']).next().unwrap_or(&name)), "id": tag }),
    )?;
    let had = images::find(&name)?.is_some();
    match if had { Ok(()) } else { engine::import(&name).map(|_| ()) } {
        Ok(()) => {
            let status = if had {
                format!("Status: Image is up to date for {name}")
            } else {
                format!("Status: Downloaded newer image for {name}")
            };
            c.json_chunk(&json!({ "status": status }))?;
        }
        Err(e) => {
            let message = format!("{e:#}");
            c.json_chunk(&json!({ "errorDetail": { "message": message }, "error": message }))?;
        }
    }
    c.end()?;
    Ok(After::KeepOpen)
}

pub fn tag(c: &mut Connection, r: &Request, name: &str) -> Result<After> {
    let image = images::find(name)?.ok_or_else(|| Refusal::NoSuchImage(name.to_string()))?;
    let repo = r.param("repo").filter(|r| !r.is_empty()).context("repo is missing")?;
    let tag = r.param("tag").filter(|t| !t.is_empty()).unwrap_or("latest");
    images::name(&image.id, &format!("{repo}:{tag}"))?;
    c.empty(201)?;
    Ok(After::KeepOpen)
}

pub fn remove(c: &mut Connection, r: &Request, name: &str) -> Result<After> {
    engine::remove_image(name, r.flag("force"))?;
    c.json_answer(200, &json!([{ "Untagged": name }]))?;
    Ok(After::KeepOpen)
}

/// Unpacks a build context, plain or gzipped tar, into a folder.
fn unpack(body: &mut dyn Read, into: &std::path::Path) -> Result<()> {
    let mut bytes = Vec::new();
    body.read_to_end(&mut bytes)?;
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut plain = Vec::new();
        flate2::read::GzDecoder::new(&bytes[..]).read_to_end(&mut plain)?;
        bytes = plain;
    }
    tar::Archive::new(&bytes[..]).unpack(into).context("the build context is not a tar archive")
}

pub fn build(c: &mut Connection, r: &Request) -> Result<After> {
    let tags = r.params("t");
    let dockerfile = r.param("dockerfile").filter(|d| !d.is_empty()).unwrap_or("Dockerfile").to_string();
    let context = crate::base::tempfile_dir()?;
    let unpacked = {
        let mut body = c.body_reader(r);
        unpack(&mut body, &context)
    };
    let result = unpacked.and_then(|()| {
        if dockerfile != "Dockerfile" {
            std::fs::copy(context.join(&dockerfile), context.join("Dockerfile"))
                .with_context(|| format!("no {dockerfile} in the context"))?;
        }
        Ok(())
    });
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&context);
        return Err(e);
    }
    c.stream(200, "application/json")?;
    if r.param("buildargs").is_some_and(|a| a != "{}" && !a.is_empty()) {
        c.json_chunk(&json!({ "stream": "kulube: build arguments are not passed on yet; ARG defaults are used\n" }))?;
    }
    let first = tags.first().cloned().unwrap_or_else(|| format!("kulube-build-{}", std::process::id()));
    let mut child = std::process::Command::new(std::env::current_exe()?)
        .args(["build", "--tag", &first])
        .arg(&context)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let errors = child.stderr.take().context("the build's error output")?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let tx_err = tx.clone();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(errors).lines().map_while(Result::ok) {
            let _ = tx_err.send(line);
        }
    });
    let output = child.stdout.take().context("the build's output")?;
    let mut id = String::new();
    let (id_tx, id_rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(output).lines().map_while(Result::ok) {
            if line.starts_with("sha256:") {
                let _ = id_tx.send(line);
            } else {
                let _ = tx.send(line);
            }
        }
    });
    for line in rx {
        c.json_chunk(&json!({ "stream": format!("{line}\n") }))?;
    }
    if let Ok(built) = id_rx.try_recv() {
        id = built;
    }
    let status = child.wait()?;
    let _ = std::fs::remove_dir_all(&context);
    if !status.success() || id.is_empty() {
        let message = "the build failed".to_string();
        c.json_chunk(&json!({ "errorDetail": { "message": message }, "error": message }))?;
        c.end()?;
        return Ok(After::KeepOpen);
    }
    for tag in tags.iter().skip(1) {
        images::name(&id, tag)?;
    }
    c.json_chunk(&json!({ "aux": { "ID": id } }))?;
    c.json_chunk(&json!({ "stream": format!("Successfully built {}\n", &id.trim_start_matches("sha256:")[..12]) }))?;
    for tag in &tags {
        c.json_chunk(&json!({ "stream": format!("Successfully tagged {tag}\n") }))?;
    }
    c.end()?;
    Ok(After::KeepOpen)
}
