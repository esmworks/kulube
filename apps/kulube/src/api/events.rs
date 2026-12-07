//! `/events`: what happened to containers, images, volumes and networks, as a stream. kulube keeps no event log; it
//! looks at what is kept (each container's record and state, the image tags, the volume disks and the network records)
//! and says what changed. Events since a past time come from the containers' times, so a client that asks from just
//! before it started a container (as compose does) still hears its start; the others are only heard as they happen.

use super::After;
use super::containers::{filters, labels_pass};
use super::http::{Connection, Request};
use super::{networks, volumes};
use crate::machines::Config;
use crate::{engine, images, output};
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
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

/// Everything one look sees. Only names and ids are read, as this is asked four times a second for each listener.
#[derive(Default)]
struct World {
    containers: BTreeMap<String, Seen>,
    /// Each image's id with its tags.
    images: BTreeMap<String, BTreeSet<String>>,
    volumes: BTreeSet<String>,
    networks: BTreeSet<String>,
}

fn look() -> Result<World> {
    let mut world = World::default();
    for config in engine::list()? {
        let state = output::state(&config.name);
        world.containers.insert(
            config.id.clone(),
            Seen { started_ns: state.started_ns, finished_ns: state.finished_ns, exit_code: state.exit_code, config },
        );
    }
    for (tag, id) in images::tags()? {
        world.images.entry(id).or_default().insert(tag);
    }
    world.volumes = volumes::names().into_iter().collect();
    world.networks = networks::names().into_iter().collect();
    Ok(world)
}

/// One event, in the words docker uses for its kind.
struct Event {
    time_ns: u64,
    kind: &'static str,
    action: &'static str,
    id: String,
    attributes: BTreeMap<String, String>,
    /// For a container, its image as it was asked for and as its id.
    image: Option<(String, String)>,
}

impl Event {
    fn of_container(time_ns: u64, action: &'static str, seen: &Seen) -> Event {
        let config = &seen.config;
        let mut attributes = config.labels.clone();
        attributes.insert("image".into(), config.image.clone());
        attributes.insert("name".into(), config.name.clone());
        if action == "die" {
            attributes.insert("exitCode".into(), seen.exit_code.unwrap_or(137).to_string());
        }
        Event {
            time_ns,
            kind: "container",
            action,
            id: config.id.clone(),
            attributes,
            image: Some((config.image.clone(), config.image_id.clone())),
        }
    }

    fn of(kind: &'static str, action: &'static str, id: &str, attributes: &[(&str, &str)]) -> Event {
        Event {
            time_ns: output::now_ns(),
            kind,
            action,
            id: id.to_string(),
            attributes: attributes.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            image: None,
        }
    }

    /// Whether the event's name is `v`: a container's name or id, an image's tag or id, a volume's name, a network's
    /// name or id. An id may be given by its start.
    fn named(&self, v: &str) -> bool {
        self.id == v || self.id.starts_with(v) || self.attributes.get("name").is_some_and(|name| name == v)
    }

    fn json(&self) -> Value {
        let mut event = json!({
            "Type": self.kind,
            "Action": self.action,
            "Actor": { "ID": self.id, "Attributes": self.attributes },
            "scope": "local",
            "time": self.time_ns / 1_000_000_000,
            "timeNano": self.time_ns,
        });
        // Docker's older fields, which clients still read, are on container and image events only.
        if let Some(fields) = event.as_object_mut()
            && (self.kind == "container" || self.kind == "image")
        {
            fields.insert("status".into(), json!(self.action));
            fields.insert("id".into(), json!(self.id));
            if let Some((image, _)) = &self.image {
                fields.insert("from".into(), json!(image));
            }
        }
        event
    }
}

/// The events a container's times hold at or after `since_ns`.
fn past(seen: &Seen, since_ns: u64) -> Vec<Event> {
    let created_ns = seen.config.created * 1_000_000_000;
    let mut events = Vec::new();
    for (time_ns, action) in [(created_ns, "create"), (seen.started_ns, "start"), (seen.finished_ns, "die")] {
        if time_ns != 0 && time_ns >= since_ns {
            events.push(Event::of_container(time_ns, action, seen));
        }
    }
    events
}

fn container_changes(before: &BTreeMap<String, Seen>, after: &BTreeMap<String, Seen>, events: &mut Vec<Event>) {
    for (id, seen) in after {
        match before.get(id) {
            None => events.extend(past(seen, 0)),
            Some(old) => {
                if seen.started_ns != old.started_ns && seen.started_ns != 0 {
                    events.push(Event::of_container(seen.started_ns, "start", seen));
                }
                if seen.finished_ns != old.finished_ns && seen.finished_ns != 0 {
                    events.push(Event::of_container(seen.finished_ns, "die", seen));
                }
            }
        }
    }
    for (id, old) in before {
        if !after.contains_key(id) {
            events.push(Event::of_container(output::now_ns(), "destroy", old));
        }
    }
}

/// A tag that comes is `tag`, one that goes is `untag`, and an image whose last tag went is `delete`, as docker says.
fn image_changes(
    before: &BTreeMap<String, BTreeSet<String>>,
    after: &BTreeMap<String, BTreeSet<String>>,
) -> Vec<Event> {
    let none = BTreeSet::new();
    let mut events = Vec::new();
    for (id, tags) in after {
        for tag in tags.difference(before.get(id).unwrap_or(&none)) {
            events.push(Event::of("image", "tag", id, &[("name", tag)]));
        }
    }
    for (id, tags) in before {
        let kept = after.get(id).unwrap_or(&none);
        for tag in tags.difference(kept) {
            events.push(Event::of("image", "untag", id, &[("name", tag)]));
        }
        if kept.is_empty() {
            events.push(Event::of("image", "delete", id, &[("name", id)]));
        }
    }
    events
}

fn set_changes(
    before: &BTreeSet<String>,
    after: &BTreeSet<String>,
    event: impl Fn(&'static str, &str) -> Event,
) -> Vec<Event> {
    let made = after.difference(before).map(|name| event("create", name));
    made.chain(before.difference(after).map(|name| event("destroy", name))).collect()
}

/// What changed from one look to the next.
fn changes(before: &World, after: &World) -> Vec<Event> {
    let mut events = Vec::new();
    container_changes(&before.containers, &after.containers, &mut events);
    events.extend(image_changes(&before.images, &after.images));
    events.extend(set_changes(&before.volumes, &after.volumes, |action, name| {
        Event::of("volume", action, name, &[("driver", "local")])
    }));
    events.extend(set_changes(&before.networks, &after.networks, |action, name| {
        Event::of("network", action, &networks::id_of(name), &[("name", name), ("type", "bridge")])
    }));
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

/// Docker's filters: `type` and `event` pick kinds and actions; `container`, `image`, `volume` and `network` each
/// name actors of their kind, and leave out every event of another kind (`image` also takes a container's image);
/// `label` reads the actor's attributes.
fn passes(event: &Event, filters: &BTreeMap<String, Vec<String>>) -> bool {
    let any = |key: &str, test: &dyn Fn(&str) -> bool| filters.get(key).is_none_or(|v| v.iter().any(|v| test(v)));
    let names = |kind: &str| any(kind, &|v| event.kind == kind && event.named(v));
    let image = |v: &str| match (&event.image, event.kind) {
        (Some((image, image_id)), _) => v == image || v == image_id,
        (None, "image") => event.named(v),
        _ => false,
    };
    any("type", &|v| v == event.kind)
        && any("event", &|v| v == event.action)
        && names("container")
        && any("image", &image)
        && names("volume")
        && names("network")
        && labels_pass(&event.attributes, filters.get("label"))
}

pub fn stream(c: &mut Connection, r: &Request) -> Result<After> {
    let filters = filters(r)?;
    let now = output::now_ns();
    let since_ns = r.param("since").filter(|t| !t.is_empty()).map(parse_time).transpose()?;
    let until_ns = r.param("until").filter(|t| !t.is_empty()).map(parse_time).transpose()?;
    let mut before = look()?;
    c.stream(200, "application/json")?;
    if let Some(since_ns) = since_ns {
        let mut events: Vec<Event> = before.containers.values().flat_map(|seen| past(seen, since_ns)).collect();
        events.sort_by_key(|e| e.time_ns);
        for event in events.iter().filter(|e| until_ns.is_none_or(|until| e.time_ns <= until)) {
            if passes(event, &filters) {
                c.json_chunk(&event.json())?;
            }
        }
    }
    loop {
        if until_ns.is_some_and(|until| until <= output::now_ns().max(now)) || c.hung_up(LOOK_EVERY) {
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
    use super::*;

    #[test]
    fn reads_client_times() {
        assert_eq!(parse_time("12").unwrap(), 12_000_000_000);
        assert_eq!(parse_time("12.5").unwrap(), 12_500_000_000);
        assert_eq!(parse_time("12.000000001").unwrap(), 12_000_000_001);
        assert!(parse_time("soon").is_err());
    }

    fn filter(pairs: &[(&str, &str)]) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (k, v) in pairs {
            out.entry(k.to_string()).or_default().push(v.to_string());
        }
        out
    }

    #[test]
    fn events_tell_tags_volumes_and_networks_coming_and_going() {
        let tagged = |pairs: &[(&str, &str)]| {
            let mut images: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (id, tag) in pairs {
                images.entry(id.to_string()).or_default().insert(tag.to_string());
            }
            images
        };
        let before = World {
            images: tagged(&[("sha256:a", "alpine:3.20"), ("sha256:b", "redis:7")]),
            volumes: ["data".to_string()].into(),
            ..World::default()
        };
        let after = World {
            images: tagged(&[("sha256:a", "alpine:3.20"), ("sha256:a", "mine:1")]),
            volumes: ["cache".to_string()].into(),
            networks: ["shop".to_string()].into(),
            ..World::default()
        };
        let said: Vec<(&str, &str, String)> = changes(&before, &after)
            .iter()
            .map(|e| (e.kind, e.action, e.attributes.get("name").cloned().unwrap_or_else(|| e.id.clone())))
            .collect();
        for wanted in [
            ("image", "tag", "mine:1".to_string()),
            ("image", "untag", "redis:7".to_string()),
            ("image", "delete", "sha256:b".to_string()),
            ("volume", "create", "cache".to_string()),
            ("volume", "destroy", "data".to_string()),
            ("network", "create", "shop".to_string()),
        ] {
            assert!(said.contains(&wanted), "{wanted:?} in {said:?}");
        }
        assert_eq!(said.len(), 6, "{said:?}");
    }

    #[test]
    fn a_filter_for_one_kind_leaves_the_others_out() {
        let volume = Event::of("volume", "create", "data", &[("driver", "local")]);
        let image = Event::of("image", "tag", "sha256:a", &[("name", "alpine:3.20")]);
        assert!(passes(&volume, &filter(&[])));
        assert!(!passes(&volume, &filter(&[("type", "container")])));
        assert!(!passes(&volume, &filter(&[("container", "data")])));
        assert!(passes(&volume, &filter(&[("volume", "data")])));
        assert!(!passes(&volume, &filter(&[("image", "alpine:3.20")])));
        assert!(passes(&image, &filter(&[("image", "alpine:3.20")])));
        assert!(!passes(&image, &filter(&[("label", "com.docker.compose.project=shop")])));
    }
}
