//! `ps`, `images` and `tag`: lists as docker prints them, as a table or through `--format` with the fields docker's
//! templates name, so that scripts written for docker read them.

use crate::args::Args;
use crate::machines::Config;
use crate::{engine, images, output, ports, times};
use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// One row: docker's template fields by name, in the order of the default table.
type Row = Vec<(&'static str, String)>;

/// The header docker prints for a field in a `table` format.
fn header(field: &str) -> String {
    match field {
        "ID" => "CONTAINER ID".into(),
        "RunningFor" => "CREATED".into(),
        "CreatedAt" => "CREATED AT".into(),
        "CreatedSince" => "CREATED".into(),
        "Repository" => "REPOSITORY".into(),
        "Digest" => "DIGEST".into(),
        other => other.to_ascii_uppercase(),
    }
}

/// Prints rows through a docker format: `table` with or without fields, `json`, or a template of `{{.Field}}`s.
fn print(rows: &[Row], format: Option<&str>, default_fields: &[&str], first_header: &str) -> Result<()> {
    let format = format.map(|f| f.replace("\\t", "\t").replace("\\n", "\n"));
    match format.as_deref().map(str::trim) {
        None | Some("table") => {
            let template: Vec<String> = default_fields.iter().map(|f| format!("{{{{.{f}}}}}")).collect();
            table(rows, &template.join("\t"), first_header)
        }
        Some("json") => {
            for row in rows {
                println!("{}", json_of(row));
            }
            Ok(())
        }
        Some(f) if f.starts_with("table ") => table(rows, f.trim_start_matches("table ").trim_start(), first_header),
        Some(f) => {
            for row in rows {
                println!("{}", fill(f, row)?);
            }
            Ok(())
        }
    }
}

fn json_of(row: &Row) -> String {
    let map: Map<String, Value> = row.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    Value::Object(map).to_string()
}

/// A template with each `{{.Field}}`, `{{json .}}` and `{{.Label "key"}}` filled from the row.
fn fill(template: &str, row: &Row) -> Result<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        out.push_str(&rest[..open]);
        let close = rest[open..].find("}}").ok_or_else(|| anyhow!("the format {template} is not closed"))? + open;
        let action = rest[open + 2..close].trim();
        if action == "json ." {
            out.push_str(&json_of(row));
        } else if let Some(key) = action.strip_prefix(".Label ") {
            let key = key.trim().trim_matches('"');
            let labels = row.iter().find(|(k, _)| *k == "Labels").map(|(_, v)| v.as_str()).unwrap_or("");
            let value = labels.split(',').find_map(|pair| pair.strip_prefix(&format!("{key}="))).unwrap_or("");
            out.push_str(value);
        } else if let Some(field) = action.strip_prefix('.') {
            let value = row.iter().find(|(k, _)| *k == field).map(|(_, v)| v.as_str());
            out.push_str(value.ok_or_else(|| anyhow!("the field {field} is not supported in a format"))?);
        } else {
            bail!("the format action {{{{{action}}}}} is not supported");
        }
        rest = &rest[close + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Rows in columns three spaces apart, under a header, as docker's tables are laid out.
fn table(rows: &[Row], template: &str, first_header: &str) -> Result<()> {
    let fields: Vec<String> = template.split('\t').map(str::to_string).collect();
    let names: Vec<String> = fields
        .iter()
        .map(|f| {
            let field = f.trim().trim_start_matches("{{").trim_end_matches("}}").trim().trim_start_matches('.');
            if field == "ID" { first_header.to_string() } else { header(field) }
        })
        .collect();
    let columns = names.len();
    let mut lines = vec![names];
    for row in rows {
        lines.push(fields.iter().map(|f| fill(f, row)).collect::<Result<_>>()?);
    }
    let widths: Vec<usize> = (0..columns)
        .map(|c| lines.iter().map(|l| l.get(c).map_or(0, |v| v.chars().count())).max().unwrap_or(0))
        .collect();
    for line in lines {
        let mut text = String::new();
        for (c, (value, width)) in line.iter().zip(&widths).enumerate() {
            text.push_str(value);
            if c + 1 < columns {
                text.push_str(&" ".repeat(width - value.chars().count() + 3));
            }
        }
        println!("{}", text.trim_end());
    }
    Ok(())
}

/// `"sleep 600"`, cut to docker's width.
fn command(config: &Config) -> String {
    let text = config.argv.join(" ");
    let cut: String =
        if text.chars().count() > 20 { format!("{}…", text.chars().take(19).collect::<String>()) } else { text };
    format!("\"{cut}\"")
}

fn status(config: &Config, running: bool, state: &output::State, now_ns: u64) -> (String, &'static str) {
    let ago = |ns: u64| times::human(now_ns.saturating_sub(ns) / 1_000_000_000);
    // A machine kulube 0.1.0 started has no start time to count from.
    if running && state.started_ns == 0 {
        ("Up".into(), "running")
    } else if running {
        (format!("Up {}", ago(state.started_ns)), "running")
    } else if state.started_ns == 0 {
        ("Created".into(), "created")
    } else {
        let code = state.exit_code.unwrap_or(137);
        let _ = config;
        (format!("Exited ({code}) {} ago", ago(state.finished_ns.max(state.started_ns))), "exited")
    }
}

fn labels(labels: &BTreeMap<String, String>) -> String {
    labels.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(",")
}

/// Whether a container passes `--filter`s, as docker reads `label=k`, `label=k=v`, `name=`, `id=` and `status=`.
fn passes(config: &Config, state_name: &str, filters: &[String]) -> Result<bool> {
    for filter in filters {
        let (key, value) = filter.split_once('=').ok_or_else(|| anyhow!("the filter {filter} has no value"))?;
        let ok = match key {
            "label" => match value.split_once('=') {
                Some((k, v)) => config.labels.get(k).is_some_and(|have| have == v),
                None => config.labels.contains_key(value),
            },
            "name" => config.name.contains(value.trim_start_matches('/')),
            "id" => config.id.starts_with(value),
            "status" => state_name == value,
            "ancestor" => config.image == value || config.image_id == value,
            _ => bail!("the filter {key} is not supported"),
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn ps(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--format", "--filter", "-f", "-n", "--last"])?;
    let all = args.has(&["-a", "--all"]);
    let quiet = args.has(&["-q", "--quiet"]);
    let whole = args.has(&["--no-trunc"]);
    let filters = args.all(&["--filter", "-f"]);
    let now_ns = output::now_ns();
    let mut rows = Vec::new();
    for config in engine::list()? {
        let running = engine::up(&config);
        let state = output::state(&config.name);
        let (status, state_name) = status(&config, running, &state, now_ns);
        if (!all && !running) || !passes(&config, state_name, &filters)? {
            continue;
        }
        let id = if whole { config.id.clone() } else { config.id[..12].to_string() };
        if quiet {
            println!("{id}");
            continue;
        }
        let published = if running {
            state.ports.iter().map(ports::describe).collect::<Vec<_>>().join(", ")
        } else {
            String::new()
        };
        rows.push(vec![
            ("ID", id),
            ("Image", config.image.clone()),
            ("Command", if whole { format!("\"{}\"", config.argv.join(" ")) } else { command(&config) }),
            ("RunningFor", format!("{} ago", times::human(engine::now().saturating_sub(config.created)))),
            ("Status", status),
            ("Ports", published),
            ("Names", config.name.clone()),
            ("State", state_name.to_string()),
            ("CreatedAt", times::rfc3339(config.created)),
            ("Labels", labels(&config.labels)),
            ("Mounts", config.volumes.iter().map(|(v, _)| v.clone()).collect::<Vec<_>>().join(",")),
            ("Networks", if config.network { "bridge".into() } else { "none".into() }),
            ("Size", String::new()),
        ]);
    }
    if quiet {
        return Ok(());
    }
    print(
        &rows,
        args.one(&["--format"]).as_deref(),
        &["ID", "Image", "Command", "RunningFor", "Status", "Ports", "Names"],
        "CONTAINER ID",
    )
}

/// A size as docker prints one: three significant digits in powers of 1000.
pub fn size(bytes: u64) -> String {
    let units = ["B", "kB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < units.len() {
        value /= 1000.0;
        unit += 1;
    }
    let digits = if value >= 100.0 {
        0
    } else if value >= 10.0 {
        1
    } else {
        2
    };
    let text = format!("{value:.digits$}");
    let text = if text.contains('.') { text.trim_end_matches('0').trim_end_matches('.').to_string() } else { text };
    // The loop stops inside the table; the largest unit is the fallback that cannot be reached.
    format!("{text}{}", units.get(unit).copied().unwrap_or("TB"))
}

/// The bytes a file takes on the disk: an image's disk is sparse, so its length says little.
fn on_disk(path: &std::path::Path) -> u64 {
    let Ok(meta) = std::fs::metadata(path) else { return 0 };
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

pub fn images(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--format", "--filter", "-f"])?;
    let quiet = args.has(&["-q", "--quiet"]);
    let whole = args.has(&["--no-trunc"]);
    let wanted = args.rest.first().cloned();
    let mut rows = Vec::new();
    for (tag, id) in images::tags()? {
        let (repository, version) =
            tag.rsplit_once(':').map(|(r, t)| (r.to_string(), t.to_string())).unwrap_or((tag.clone(), "latest".into()));
        if wanted.as_ref().is_some_and(|w| *w != repository && *w != tag) {
            continue;
        }
        let Some(image) = images::by_id(&id)? else { continue };
        let short = id.trim_start_matches("sha256:")[..12].to_string();
        let shown = if whole { id.clone() } else { short };
        if quiet {
            println!("{shown}");
            continue;
        }
        rows.push(vec![
            ("Repository", repository),
            ("Tag", version),
            ("ID", shown),
            ("CreatedSince", format!("{} ago", times::human(engine::now().saturating_sub(image.created)))),
            ("Size", size(on_disk(&images::disk_path(&id)))),
            ("CreatedAt", times::rfc3339(image.created)),
            ("Digest", "<none>".into()),
        ]);
    }
    if quiet {
        return Ok(());
    }
    print(&rows, args.one(&["--format"]).as_deref(), &["Repository", "Tag", "ID", "CreatedSince", "Size"], "IMAGE ID")
}

/// `tag SOURCE TARGET`: another name for an image.
pub fn tag(args: &[String]) -> Result<()> {
    let [source, target] = args else { bail!("tag needs a source image and a target name") };
    let image = images::find(source)?.ok_or_else(|| crate::refusal::Refusal::NoSuchImage(source.clone()))?;
    images::name(&image.id, target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_printed_as_docker_prints_them() {
        assert_eq!(size(7_800_000), "7.8MB");
        assert_eq!(size(123_456_789), "123MB");
        assert_eq!(size(999), "999B");
        assert_eq!(size(2_000_000_000), "2GB");
    }

    #[test]
    fn templates_fill_fields_labels_and_json() {
        let row: Row = vec![("ID", "abc".into()), ("Names", "web".into()), ("Labels", "a=1,b=2".into())];
        assert_eq!(fill("{{.Names}}:{{.ID}}", &row).unwrap(), "web:abc");
        assert_eq!(fill("{{.Label \"b\"}}", &row).unwrap(), "2");
        assert!(fill("{{.Nope}}", &row).is_err());
        assert!(fill("{{json .}}", &row).unwrap().contains("\"Names\":\"web\""));
    }
}
