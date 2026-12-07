//! The containers the app shows, read from the Engine API's list, and how they are grouped.

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub image_id: String,
    /// Docker's state word: `running`, `exited`, `created`, ...
    pub state: String,
    /// Docker's sentence for people: "Up 5 minutes", "Exited (0) 2 seconds ago".
    pub status: String,
    /// The compose project and service the container belongs to, from compose's labels.
    pub project: Option<String>,
    pub service: Option<String>,
    pub ports: Vec<Port>,
    pub created: i64,
    /// The named volumes it mounts.
    pub volumes: Vec<String>,
    /// The networks it is on.
    pub networks: Vec<String>,
    /// Its internet switch, and whether it reaches the internet now; `None` from a server that has no switch.
    pub internet: Option<Internet>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Internet {
    pub switch: bool,
    pub reaches: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Port {
    pub host: u16,
    pub container: u16,
}

impl Container {
    pub fn running(&self) -> bool {
        self.state == "running"
    }

    /// One container of the list answer (`GET /containers/json`).
    pub fn from_json(value: &Value) -> Option<Container> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).unwrap_or("").to_string();
        let label = |key: &str| {
            value.pointer(&format!("/Labels/{}", key.replace('/', "~1"))).and_then(Value::as_str).map(str::to_owned)
        };
        let name = value
            .get("Names")
            .and_then(Value::as_array)
            .and_then(|names| names.first())
            .and_then(Value::as_str)
            .map(|n| n.trim_start_matches('/').to_string())?;
        let mut ports: Vec<Port> = value
            .get("Ports")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let host = p.get("PublicPort").and_then(Value::as_u64).filter(|n| *n > 0)?;
                let container = p.get("PrivatePort").and_then(Value::as_u64)?;
                Some(Port { host: host as u16, container: container as u16 })
            })
            .collect();
        ports.sort_by_key(|p| (p.host, p.container));
        ports.dedup();
        let volumes = value
            .get("Mounts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|m| m.get("Type").and_then(Value::as_str) == Some("volume"))
            .filter_map(|m| m.get("Name").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let networks = value
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)
            .map(|n| n.keys().cloned().collect())
            .unwrap_or_default();
        Some(Container {
            id: text("Id"),
            name,
            image: text("Image"),
            image_id: text("ImageID"),
            state: text("State"),
            status: text("Status"),
            project: label("com.docker.compose.project"),
            service: label("com.docker.compose.service"),
            ports,
            created: value.get("Created").and_then(Value::as_i64).unwrap_or(0),
            volumes,
            networks,
            internet: value.get("Internet").and_then(|i| {
                Some(Internet {
                    switch: i.get("Switch").and_then(Value::as_bool)?,
                    reaches: i.get("Reaches").and_then(Value::as_bool)?,
                })
            }),
        })
    }

    /// The containers of a list answer, newest first, as `docker ps` shows them.
    pub fn list(value: &Value) -> Vec<Container> {
        let mut list: Vec<Container> =
            value.as_array().into_iter().flatten().filter_map(Container::from_json).collect();
        list.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name)));
        list
    }
}

/// Containers of one compose project, or the ones of none.
pub struct Group<'a> {
    pub project: Option<&'a str>,
    pub containers: Vec<&'a Container>,
}

/// The list in groups: each compose project in name order, then the containers that belong to none.
pub fn groups(containers: &[Container]) -> Vec<Group<'_>> {
    let mut projects: Vec<&str> = containers.iter().filter_map(|c| c.project.as_deref()).collect();
    projects.sort_unstable();
    projects.dedup();
    let mut groups: Vec<Group> = projects
        .into_iter()
        .map(|p| Group {
            project: Some(p),
            containers: containers.iter().filter(|c| c.project.as_deref() == Some(p)).collect(),
        })
        .collect();
    let lone: Vec<&Container> = containers.iter().filter(|c| c.project.is_none()).collect();
    if !lone.is_empty() {
        groups.push(Group { project: None, containers: lone });
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_list_answer_reads_as_containers_in_their_projects() {
        let answer = json!([
            { "Id": "a1", "Names": ["/shop-web-1"], "Image": "nginx", "State": "running", "Status": "Up 2 minutes",
              "Created": 20, "Ports": [{"IP": "0.0.0.0", "PrivatePort": 80, "PublicPort": 8080, "Type": "tcp"},
                                        {"IP": "::", "PrivatePort": 80, "PublicPort": 8080, "Type": "tcp"}],
              "Labels": {"com.docker.compose.project": "shop", "com.docker.compose.service": "web"},
              "Mounts": [{"Type": "volume", "Name": "shop_data", "Destination": "/data"},
                         {"Type": "bind", "Source": "/tmp", "Destination": "/tmp"}],
              "NetworkSettings": {"Networks": {"shop_default": {}}} },
            { "Id": "b2", "Names": ["/scratch"], "Image": "alpine:3.20", "State": "exited", "Status": "Exited (0) 1 second ago",
              "Created": 30, "Ports": [], "Labels": {} },
        ]);
        let list = Container::list(&answer);
        assert_eq!(list.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["scratch", "shop-web-1"]);
        let web = &list[1];
        assert!(web.running());
        assert_eq!(web.ports, vec![Port { host: 8080, container: 80 }]);
        assert_eq!((web.project.as_deref(), web.service.as_deref()), (Some("shop"), Some("web")));
        assert_eq!(
            (web.volumes.clone(), web.networks.clone()),
            (vec!["shop_data".into()], vec!["shop_default".into()])
        );
        let groups = groups(&list);
        assert_eq!(groups.iter().map(|g| g.project).collect::<Vec<_>>(), [Some("shop"), None]);
    }
}
