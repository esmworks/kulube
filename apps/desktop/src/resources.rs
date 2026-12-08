//! The images, volumes and networks the app shows, read from the Engine API's lists, and the words docker uses for
//! their sizes and ages.

use crate::model::Container;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub id: String,
    /// Its names, `repository:tag`, in name order; none for an image that only its id names.
    pub tags: Vec<String>,
    pub size: u64,
    /// Seconds since 1970.
    pub created: i64,
}

impl Image {
    /// What the image is called in a list: its first tag, else the start of its id.
    pub fn name(&self) -> String {
        self.tags.first().cloned().unwrap_or_else(|| short_id(&self.id))
    }

    /// The images of a list answer (`GET /images/json`), by name.
    pub fn list(value: &Value) -> Vec<Image> {
        let mut list: Vec<Image> = value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let mut tags: Vec<String> = v
                    .get("RepoTags")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|t| *t != "<none>:<none>")
                    .map(str::to_owned)
                    .collect();
                tags.sort();
                Some(Image {
                    id: v.get("Id")?.as_str()?.to_string(),
                    tags,
                    size: v.get("Size").and_then(Value::as_u64).unwrap_or(0),
                    created: v.get("Created").and_then(Value::as_i64).unwrap_or(0),
                })
            })
            .collect();
        list.sort_by_key(Image::name);
        list
    }

    pub fn users<'a>(&self, containers: &'a [Container]) -> Vec<&'a Container> {
        containers.iter().filter(|c| c.image_id == self.id).collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Volume {
    pub name: String,
    /// When it was made, as the server wrote it (RFC 3339); empty when unknown.
    pub created: String,
    /// The compose project that made it, from compose's label.
    pub project: Option<String>,
}

impl Volume {
    /// The volumes of a list answer (`GET /volumes`), by name.
    pub fn list(value: &Value) -> Vec<Volume> {
        let mut list: Vec<Volume> = value
            .get("Volumes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| {
                Some(Volume {
                    name: v.get("Name")?.as_str()?.to_string(),
                    created: v.get("CreatedAt").and_then(Value::as_str).unwrap_or("").to_string(),
                    project: v.pointer("/Labels/com.docker.compose.project").and_then(Value::as_str).map(str::to_owned),
                })
            })
            .collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    pub fn users<'a>(&self, containers: &'a [Container]) -> Vec<&'a Container> {
        containers.iter().filter(|c| c.volumes.contains(&self.name)).collect()
    }
}

/// The networks docker always has; they cannot be removed.
pub const BUILT_IN_NETWORKS: [&str; 3] = ["bridge", "host", "none"];

#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub id: String,
    pub name: String,
    pub driver: String,
    /// Whether its containers reach only each other, not the internet.
    pub internal: bool,
    pub project: Option<String>,
}

impl Network {
    /// The networks of a list answer (`GET /networks`): docker's own first, then the others by name.
    pub fn list(value: &Value) -> Vec<Network> {
        let mut list: Vec<Network> = value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                Some(Network {
                    id: v.get("Id")?.as_str()?.to_string(),
                    name: v.get("Name")?.as_str()?.to_string(),
                    driver: v.get("Driver").and_then(Value::as_str).unwrap_or("").to_string(),
                    internal: v.get("Internal").and_then(Value::as_bool).unwrap_or(false),
                    project: v.pointer("/Labels/com.docker.compose.project").and_then(Value::as_str).map(str::to_owned),
                })
            })
            .collect();
        list.sort_by_key(|n| (!n.built_in(), n.name.clone()));
        list
    }

    pub fn built_in(&self) -> bool {
        BUILT_IN_NETWORKS.contains(&self.name.as_str())
    }

    pub fn users<'a>(&self, containers: &'a [Container]) -> Vec<&'a Container> {
        containers.iter().filter(|c| c.networks.contains(&self.name)).collect()
    }
}

/// An id as docker shows it: twelve characters, without `sha256:`.
pub fn short_id(id: &str) -> String {
    id.trim_start_matches("sha256:").chars().take(12).collect()
}

/// A size as docker prints it: in powers of 1000, with three significant digits (`87.4MB`, `5.21GB`).
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let digits = if unit == 0 || value >= 100.0 {
        0
    } else if value >= 10.0 {
        1
    } else {
        2
    };
    // The loop stops inside the table; the largest unit is the fallback that cannot be reached.
    format!("{value:.digits$}{}", UNITS.get(unit).copied().unwrap_or("TB"))
}

/// How long ago a time was, in docker's words ("About a minute ago", "3 days ago").
pub fn ago(now: i64, then: i64) -> String {
    if then <= 0 {
        return String::new();
    }
    let seconds = (now - then).max(0);
    let (minutes, hours, days) = (seconds / 60, seconds / 3600, seconds / 86400);
    let words = match () {
        _ if seconds < 1 => "Less than a second".to_string(),
        _ if seconds < 60 => format!("{seconds} seconds"),
        _ if minutes == 1 => "About a minute".to_string(),
        _ if minutes < 60 => format!("{minutes} minutes"),
        _ if hours == 1 => "About an hour".to_string(),
        _ if hours < 48 => format!("{hours} hours"),
        _ if days < 14 => format!("{days} days"),
        _ if days < 60 => format!("{} weeks", days / 7),
        _ if days < 730 => format!("{} months", days / 30),
        _ => format!("{} years", days / 365),
    };
    format!("{words} ago")
}

/// Seconds since 1970 now.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_read_as_images_volumes_and_networks() {
        let images = Image::list(&json!([
            { "Id": "sha256:b2", "RepoTags": ["redis:7"], "Size": 41_000_000, "Created": 10 },
            { "Id": "sha256:a1c2e3f4a5b6c7d8", "RepoTags": [], "Size": 5, "Created": 20 },
        ]));
        assert_eq!(images.iter().map(Image::name).collect::<Vec<_>>(), ["a1c2e3f4a5b6", "redis:7"]);
        let volumes = Volume::list(&json!({ "Volumes": [
            { "Name": "shop_data", "CreatedAt": "2026-12-07T10:00:00Z", "Labels": {"com.docker.compose.project": "shop"} },
        ]}));
        assert_eq!(volumes[0].project.as_deref(), Some("shop"));
        let networks = Network::list(&json!([
            { "Id": "n2", "Name": "shop_default", "Driver": "bridge", "Internal": true },
            { "Id": "n1", "Name": "none", "Driver": "null" },
        ]));
        assert_eq!(networks.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["none", "shop_default"]);
        assert!(networks[0].built_in() && networks[1].internal);
    }

    #[test]
    fn sizes_and_ages_read_as_docker_writes_them() {
        assert_eq!(size(512), "512B");
        assert_eq!(size(87_400_448), "87.4MB");
        assert_eq!(size(5_210_000_000), "5.21GB");
        assert_eq!(size(123_000_000), "123MB");
        assert_eq!(ago(1000, 970), "30 seconds ago");
        assert_eq!(ago(1000, 920), "About a minute ago");
        assert_eq!(ago(10 * 86400, 7 * 86400), "3 days ago");
        assert_eq!(ago(1000, 0), "");
    }
}
