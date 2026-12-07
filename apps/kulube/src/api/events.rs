//! `/events`: what happened to containers, as a stream. kulube keeps no event log; it reads each container's record
//! and state (when it was made, started and ended) and says what changed. Events since a past time come from those
//! times, so a client that asks from just before it started a container (as compose does) still hears its start.

use super::After;
use super::containers::{filters, labels_pass};
use super::http::{Connection, Request};
use crate::machines::Config;
use crate::{engine, output};
use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::time::Duration;

const LOOK_EVERY: Duration = Duration::from_millis(250);

/// What is known of one container at one look.
#[derive(Clone)]
struct Seen {
    config: Config,
    started_ns: u64,
    finished_ns: u64,
    exit_code: Option<i32>,
}

fn look() -> Result<BTreeMap<String, Seen>> {
    let mut seen = BTreeMap::new();
    for config in engine::list()? {
        let state = output::state(&config.name);
        seen.insert(
            config.id.clone(),
            Seen { started_ns: state.started_ns, finished_ns: state.finished_ns, exit_code: state.exit_code, config },
        );
    }
    Ok(seen)
}

struct Event {
    time_ns: u64,
    action: &'static str,
    seen: Seen,
}

impl Event {
    fn json(&self) -> Value {
        let config = &self.seen.config;
        let mut attributes: Map<String, Value> =
            config.labels.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
        attributes.insert("image".into(), json!(config.image));
        attributes.insert("name".into(), json!(config.name));
        if self.action == "die" {
            attributes.insert("exitCode".into(), json!(self.seen.exit_code.unwrap_or(137).to_string()));
        }
        json!({
            "status": self.action,
            "id": config.id,
            "from": config.image,
            "Type": "container",
            "Action": self.action,
            "Actor": { "ID": config.id, "Attributes": attributes },
            "scope": "local",
            "time": self.time_ns / 1_000_000_000,
            "timeNano": self.time_ns,
        })
    }
}

/// The events a container's times hold at or after `since_ns`.
fn past(seen: &Seen, since_ns: u64) -> Vec<Event> {
    let created_ns = seen.config.created * 1_000_000_000;
    let mut events = Vec::new();
    for (time_ns, action) in [(created_ns, "create"), (seen.started_ns, "start"), (seen.finished_ns, "die")] {
        if time_ns != 0 && time_ns >= since_ns {
            events.push(Event { time_ns, action, seen: seen.clone() });
        }
    }
    events
}

/// What changed from one look to the next.
fn changes(before: &BTreeMap<String, Seen>, after: &BTreeMap<String, Seen>) -> Vec<Event> {
    let now = output::now_ns();
    let mut events = Vec::new();
    for (id, seen) in after {
        match before.get(id) {
            None => events.extend(past(seen, 0)),
            Some(old) => {
                if seen.started_ns != old.started_ns && seen.started_ns != 0 {
                    events.push(Event { time_ns: seen.started_ns, action: "start", seen: seen.clone() });
                }
                if seen.finished_ns != old.finished_ns && seen.finished_ns != 0 {
                    events.push(Event { time_ns: seen.finished_ns, action: "die", seen: seen.clone() });
                }
            }
        }
    }
    for (id, old) in before {
        if !after.contains_key(id) {
            events.push(Event { time_ns: now, action: "destroy", seen: old.clone() });
        }
    }
    events.sort_by_key(|e| e.time_ns);
    events
}

/// A time as clients send it: seconds since 1970, with nanoseconds after a point (`1733565072.123456789`).
fn parse_time(text: &str) -> Result<u64> {
    let (secs, fraction) = text.split_once('.').unwrap_or((text, ""));
    let secs: u64 = secs.parse().with_context(|| format!("{text} is not a time"))?;
    let digits: String = fraction.chars().take(9).collect();
    let nanos: u64 = if digits.is_empty() { 0 } else { format!("{digits:0<9}").parse()? };
    Ok(secs * 1_000_000_000 + nanos)
}

fn passes(event: &Event, filters: &BTreeMap<String, Vec<String>>) -> bool {
    let config = &event.seen.config;
    let any = |key: &str, test: &dyn Fn(&str) -> bool| filters.get(key).is_none_or(|v| v.iter().any(|v| test(v)));
    any("type", &|v| v == "container")
        && any("event", &|v| v == event.action)
        && any("container", &|v| v == config.name || config.id.starts_with(v))
        && any("image", &|v| v == config.image || v == config.image_id)
        && labels_pass(&config.labels, filters.get("label"))
}

/// Whether the client has hung up, waiting up to `LOOK_EVERY` to find out; this wait paces the stream.
fn hung_up(c: &mut Connection) -> bool {
    let stream = c.reader.get_ref();
    if stream.set_read_timeout(Some(LOOK_EVERY)).is_err() {
        std::thread::sleep(LOOK_EVERY);
        return false;
    }
    let mut byte = [0u8; 1];
    let gone = matches!(c.reader.read(&mut byte), Ok(0));
    let _ = c.reader.get_ref().set_read_timeout(None);
    gone
}

pub fn stream(c: &mut Connection, r: &Request) -> Result<After> {
    let filters = filters(r)?;
    let now = output::now_ns();
    let since_ns = r.param("since").filter(|t| !t.is_empty()).map(parse_time).transpose()?;
    let until_ns = r.param("until").filter(|t| !t.is_empty()).map(parse_time).transpose()?;
    let mut before = look()?;
    c.stream(200, "application/json")?;
    if let Some(since_ns) = since_ns {
        let mut events: Vec<Event> = before.values().flat_map(|seen| past(seen, since_ns)).collect();
        events.sort_by_key(|e| e.time_ns);
        for event in events.iter().filter(|e| until_ns.is_none_or(|until| e.time_ns <= until)) {
            if passes(event, &filters) {
                c.json_chunk(&event.json())?;
            }
        }
    }
    loop {
        if until_ns.is_some_and(|until| until <= output::now_ns().max(now)) || hung_up(c) {
            break;
        }
        let after = look()?;
        for event in changes(&before, &after) {
            if passes(&event, &filters) {
                c.json_chunk(&event.json())?;
            }
        }
        before = after;
    }
    c.end()?;
    Ok(After::Close)
}

#[cfg(test)]
mod tests {
    use super::parse_time;

    #[test]
    fn reads_client_times() {
        assert_eq!(parse_time("12").unwrap(), 12_000_000_000);
        assert_eq!(parse_time("12.5").unwrap(), 12_500_000_000);
        assert_eq!(parse_time("12.000000001").unwrap(), 12_000_000_001);
        assert!(parse_time("soon").is_err());
    }
}
