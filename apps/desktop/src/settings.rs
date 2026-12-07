//! What a person sets: the size kulube gives a new machine, the docker context that points docker's command line at
//! kulube, and one container's own size and networks. All of it is read and changed through the server, except the
//! context, which is docker's own and is made with docker's command line only when a person asks.

use crate::App;
use crate::live::Live;
use rune::TextEdit;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The memory and CPUs typed for a machine, with what the server last said about them.
#[derive(Default)]
pub struct SizeForm {
    pub memory: TextEdit,
    pub cpus: TextEdit,
    pub saving: bool,
    pub said: Option<Said>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    Done(String),
    Refused(String),
}

impl SizeForm {
    fn fill(&mut self, memory_mb: u64, cpus: u64) {
        self.memory = TextEdit::new(memory_mb.to_string());
        self.cpus = TextEdit::new(cpus.to_string());
    }

    /// The typed size as docker's update body, or why it is not one.
    pub fn body(&self, host_cpus: Option<u64>) -> Result<Value, String> {
        let memory = self.memory.text.trim();
        let megabytes = memory
            .parse::<u64>()
            .ok()
            .filter(|m| *m >= 64)
            .ok_or_else(|| format!("Memory {memory} is not a number of megabytes, 64 or more."))?;
        let cpus = self.cpus.text.trim();
        let count =
            cpus.parse::<u64>().ok().filter(|c| *c >= 1).ok_or_else(|| format!("{cpus} is not a number of CPUs."))?;
        if let Some(most) = host_cpus.filter(|most| count > *most) {
            return Err(format!("This computer has {most} CPUs, so a machine cannot have {count}."));
        }
        Ok(json!({ "Memory": megabytes << 20, "NanoCpus": count * 1_000_000_000 }))
    }
}

/// The size a body of docker's (`Memory` in bytes, `NanoCpus`) names, in megabytes and whole CPUs.
fn size_of(value: &Value) -> Option<(u64, u64)> {
    let memory = value.get("Memory").and_then(Value::as_u64)?;
    let nanos = value.get("NanoCpus").and_then(Value::as_u64)?;
    Some((memory >> 20, nanos.div_ceil(1_000_000_000)))
}

#[derive(Default)]
pub struct Settings {
    /// What new machines get, once loaded; `None` from a server without the route.
    pub defaults: Option<(u64, u64)>,
    pub loaded: bool,
    pub host_cpus: Option<u64>,
    pub version: Option<String>,
    pub form: SizeForm,
    pub context: Option<Said>,
    pub making_context: bool,
}

/// What `docker inspect` says of a container that its pane shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inspected {
    pub memory_mb: u64,
    pub cpus: u64,
    pub command: String,
    pub workdir: String,
    pub hostname: String,
    pub env: Vec<String>,
    /// Each mount: the volume's name (or the host folder) and where it is in the container.
    pub mounts: Vec<(String, String)>,
    /// Each network with the container's address on it, empty before its first start there.
    pub networks: Vec<(String, String)>,
}

impl Inspected {
    pub fn from_json(value: &Value) -> Option<Inspected> {
        let text = |path: &str| value.pointer(path).and_then(Value::as_str).unwrap_or("").to_string();
        let strings = |path: &str| -> Vec<String> {
            value
                .pointer(path)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default()
        };
        let (memory_mb, cpus) = size_of(value.get("HostConfig")?)?;
        let command: Vec<String> =
            std::iter::once(text("/Path")).chain(strings("/Args")).filter(|w| !w.is_empty()).collect();
        let mounts = value
            .get("Mounts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|m| {
                let named = m.get("Name").and_then(Value::as_str).filter(|n| !n.is_empty());
                let source = named.or(m.get("Source").and_then(Value::as_str)).unwrap_or("");
                (source.to_string(), m.get("Destination").and_then(Value::as_str).unwrap_or("").to_string())
            })
            .collect();
        let networks = value
            .pointer("/NetworkSettings/Networks")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(name, n)| (name.clone(), n.get("IPAddress").and_then(Value::as_str).unwrap_or("").to_string()))
            .collect();
        Some(Inspected {
            memory_mb,
            cpus,
            command: command.join(" "),
            workdir: text("/Config/WorkingDir"),
            hostname: text("/Config/Hostname"),
            env: strings("/Config/Env"),
            mounts,
            networks,
        })
    }
}

/// The chosen container's settings, loaded when its pane shows them.
#[derive(Default)]
pub struct Details {
    pub of: Option<String>,
    pub info: Option<Inspected>,
    pub form: SizeForm,
    /// A network a join or a leave is under way on.
    pub changing: Option<String>,
}

impl App {
    pub fn open_settings(&mut self) {
        self.go(crate::places::Place::Settings);
        if let Some(live) = &self.live {
            live.load_settings();
        }
    }

    pub fn save_defaults(&mut self) {
        let Some(live) = &self.live else { return };
        match self.settings.form.body(self.settings.host_cpus) {
            Err(why) => self.settings.form.said = Some(Said::Refused(why)),
            Ok(body) => {
                self.settings.form.saving = true;
                self.settings.form.said = None;
                live.save_defaults(body);
            }
        }
    }

    pub fn make_context(&mut self) {
        self.settings.making_context = true;
        self.settings.context = None;
        let socket = self.socket.clone();
        let Some(handle) = self.handle.clone().or_else(|| self.live.as_ref().map(|l| l.handle.clone())) else { return };
        std::thread::spawn(move || {
            let said = docker_context(&socket);
            handle.update(move |s, _| {
                s.settings.making_context = false;
                s.settings.context = Some(said);
            });
        });
    }

    /// Loads the chosen container's settings when its pane shows them and they are another's or not loaded.
    pub fn want_details(&mut self) {
        if self.tab != crate::Tab::Settings {
            return;
        }
        let Some(id) = self.chosen().map(|c| c.id.clone()) else { return };
        if self.details.of.as_ref() != Some(&id) {
            self.details = Details { of: Some(id.clone()), ..Details::default() };
        }
        if let Some(live) = &self.live {
            live.load_details(id);
        }
    }

    fn set_details(&mut self, of: String, info: Result<Inspected, String>) {
        if self.details.of.as_ref() != Some(&of) {
            return;
        }
        match info {
            Ok(info) => {
                if self.details.info.is_none() {
                    self.details.form.fill(info.memory_mb, info.cpus);
                }
                self.details.info = Some(info);
            }
            Err(why) => self.notice = Some(why),
        }
    }

    pub fn save_size(&mut self) {
        let (Some(live), Some(id)) = (&self.live, self.details.of.clone()) else { return };
        match self.details.form.body(self.settings.host_cpus) {
            Err(why) => self.details.form.said = Some(Said::Refused(why)),
            Ok(body) => {
                self.details.form.saving = true;
                self.details.form.said = None;
                live.update_size(id, body);
            }
        }
    }

    /// Puts the chosen container on `network`, or takes it off.
    pub fn change_network(&mut self, network: String, join: bool) {
        let (Some(live), Some(id)) = (&self.live, self.details.of.clone()) else { return };
        self.notice = None;
        self.details.changing = Some(network.clone());
        live.change_network(id, network, join);
    }
}

impl Live {
    pub fn load_settings(&self) {
        let live = self.clone();
        std::thread::spawn(move || {
            let defaults = live.client.get("/kulube/defaults").ok();
            let version = live.client.get("/version").ok();
            live.handle.update(move |s, _| {
                let size = defaults.as_ref().and_then(size_of);
                if let Some((memory, cpus)) = size
                    && !s.settings.loaded
                {
                    s.settings.form.fill(memory, cpus);
                }
                s.settings.loaded = true;
                s.settings.defaults = size;
                s.settings.host_cpus = defaults.as_ref().and_then(|d| d.get("HostCpus")).and_then(Value::as_u64);
                s.settings.version = version.and_then(|v| v.get("Version").and_then(Value::as_str).map(str::to_string));
            });
        });
    }

    fn save_defaults(&self, body: Value) {
        let live = self.clone();
        std::thread::spawn(move || {
            let done = live.client.post_json("/kulube/defaults", &body);
            live.handle.update(move |s, _| {
                s.settings.form.saving = false;
                match done {
                    Ok(answer) => {
                        s.settings.defaults = size_of(&answer).or(s.settings.defaults);
                        s.settings.form.said = Some(Said::Done("Saved. New containers get this size.".into()));
                    }
                    Err(e) => s.settings.form.said = Some(Said::Refused(format!("{e:#}"))),
                }
            });
        });
    }

    pub fn load_details(&self, id: String) {
        let live = self.clone();
        std::thread::spawn(move || {
            let info = live.client.get(&format!("/containers/{id}/json"));
            let info = info
                .map_err(|e| format!("{e:#}"))
                .and_then(|v| Inspected::from_json(&v).ok_or_else(|| "the container's settings cannot be read".into()));
            live.handle.update(move |s, _| s.set_details(id, info));
        });
    }

    fn update_size(&self, id: String, body: Value) {
        let live = self.clone();
        std::thread::spawn(move || {
            let done = live.client.post_json(&format!("/containers/{id}/update"), &body);
            let info = live.client.get(&format!("/containers/{id}/json")).ok();
            live.handle.update(move |s, _| {
                if s.details.of.as_ref() != Some(&id) {
                    return;
                }
                s.details.form.saving = false;
                s.details.form.said = Some(match done {
                    Ok(answer) => {
                        let warning = answer.get("Warnings").and_then(Value::as_array).and_then(|w| w.first().cloned());
                        Said::Done(
                            warning.and_then(|w| w.as_str().map(str::to_string)).unwrap_or_else(|| "Saved.".into()),
                        )
                    }
                    Err(e) => Said::Refused(format!("{e:#}")),
                });
                if let Some(info) = info.as_ref().and_then(Inspected::from_json) {
                    s.details.info = Some(info);
                }
            });
        });
    }

    fn change_network(&self, id: String, network: String, join: bool) {
        let live = self.clone();
        std::thread::spawn(move || {
            let verb = if join { "connect" } else { "disconnect" };
            let path = format!("/networks/{}/{verb}", crate::client::encode(&network));
            let done = live.client.post_json(&path, &json!({ "Container": id }));
            let info = live.client.get(&format!("/containers/{id}/json")).ok();
            live.handle.update(move |s, _| {
                if s.details.changing.as_ref() == Some(&network) {
                    s.details.changing = None;
                }
                if let Err(e) = done {
                    s.notice = Some(format!("{e:#}"));
                }
                if s.details.of.as_ref() == Some(&id)
                    && let Some(info) = info.as_ref().and_then(Inspected::from_json)
                {
                    s.details.info = Some(info);
                }
            });
            live.reload();
            live.load_kind("network");
        });
    }
}

/// The docker command line, looked for where its installers put it as well as on `PATH`: an app opened from the
/// Finder gets only the system's folders on its `PATH`.
fn docker_program() -> Option<PathBuf> {
    let name = if cfg!(windows) { "docker.exe" } else { "docker" };
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut folders: Vec<PathBuf> =
        std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    folders.extend(
        [
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            home.join(".docker/bin"),
            PathBuf::from("/Applications/Docker.app/Contents/Resources/bin"),
        ]
        .into_iter(),
    );
    folders.into_iter().map(|folder| folder.join(name)).find(|p| p.is_file())
}

/// The context's name in docker.
pub const CONTEXT: &str = "kulube";

/// Makes docker's context `kulube` point at `socket`, or points the one it has there. It is not made the context
/// docker uses; that stays a person's choice.
fn docker_context(socket: &Path) -> Said {
    let Some(docker) = docker_program() else {
        return Said::Refused("docker's command line is not installed on this computer.".into());
    };
    let endpoint = format!("host=unix://{}", socket.display());
    let run = |verb: &str| {
        Command::new(&docker)
            .args(["context", verb, CONTEXT, "--description", "kulube on this computer", "--docker", &endpoint])
            .output()
    };
    let refused = |output: &std::process::Output| String::from_utf8_lossy(&output.stderr).trim().to_string();
    let made = match run("create") {
        Ok(output) if output.status.success() => "made",
        Ok(output) if refused(&output).contains("already exists") => match run("update") {
            Ok(output) if output.status.success() => "pointed at kulube again",
            Ok(output) => return Said::Refused(refused(&output)),
            Err(e) => return Said::Refused(format!("{} did not run: {e}", docker.display())),
        },
        Ok(output) => return Said::Refused(refused(&output)),
        Err(e) => return Said::Refused(format!("{} did not run: {e}", docker.display())),
    };
    Said::Done(format!(
        "The docker context {CONTEXT} is {made}. Use it with docker --context {CONTEXT}, or make it docker's own with docker context use {CONTEXT}."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_size_becomes_an_update_body_or_says_why_not() {
        let mut form = SizeForm::default();
        form.fill(512, 2);
        assert_eq!(form.body(Some(8)), Ok(json!({ "Memory": 536_870_912u64, "NanoCpus": 2_000_000_000u64 })));
        assert!(form.body(Some(1)).unwrap_err().contains("has 1 CPUs"));
        form.memory = TextEdit::new("32");
        assert!(form.body(None).unwrap_err().contains("megabytes"));
    }

    #[test]
    fn an_inspect_answer_reads_as_the_container_settings() {
        let answer = json!({
            "Path": "nginx", "Args": ["-g", "daemon off;"],
            "Config": { "Hostname": "web", "WorkingDir": "/srv", "Env": ["A=1", "PATH=/bin"] },
            "HostConfig": { "Memory": 1_073_741_824u64, "NanoCpus": 2_000_000_000u64 },
            "Mounts": [{ "Type": "volume", "Name": "data", "Source": "/x", "Destination": "/var/data" }],
            "NetworkSettings": { "Networks": { "web": { "IPAddress": "10.89.0.2" }, "bridge": { "IPAddress": "" } } },
        });
        let info = Inspected::from_json(&answer).unwrap();
        assert_eq!((info.memory_mb, info.cpus), (1024, 2));
        assert_eq!(info.command, "nginx -g daemon off;");
        assert_eq!(info.mounts, vec![("data".to_string(), "/var/data".to_string())]);
        assert_eq!(info.networks, vec![("bridge".into(), String::new()), ("web".into(), "10.89.0.2".into())]);
        assert_eq!(info.env.len(), 2);
    }
}
