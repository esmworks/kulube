//! The run dialog: what a person fills in to start a container from an image, and the create request it becomes. The
//! request carries only what kulube's create reads; lines that do not parse are refused before anything is sent.

use rune::TextEdit;
use serde_json::{Map, Value, json};

/// The run dialog's fields, as typed.
#[derive(Clone, Default)]
pub struct RunForm {
    pub image: String,
    pub name: TextEdit,
    pub command: TextEdit,
    /// `HOST:CONTAINER` lines, each with an optional `/tcp` or `/udp`.
    pub ports: TextEdit,
    /// `VOLUME:/path` lines.
    pub volumes: TextEdit,
    /// `KEY=VALUE` lines.
    pub env: TextEdit,
    /// The network to join; none for the default one.
    pub network: Option<String>,
    pub network_open: bool,
    /// Memory in megabytes; empty for kulube's default.
    pub memory: TextEdit,
    pub remove_when_stopped: bool,
    /// Whether the container is kept off the internet; it still reaches the containers on its network.
    pub no_internet: bool,
    /// Why the last try was refused, here or by the server.
    pub error: Option<String>,
    pub sending: bool,
}

/// What the form asks the server for: the container's name, if one was given, and the create body.
#[derive(Debug, PartialEq)]
pub struct Request {
    pub name: Option<String>,
    pub body: Value,
}

/// The memory an untrusted run gets when none is typed, in megabytes.
pub const UNTRUSTED_MEMORY: &str = "1024";

impl RunForm {
    pub fn new(image: &str) -> RunForm {
        RunForm { image: image.to_string(), ..RunForm::default() }
    }

    /// Whether the form is set for code no one has read: no network, so no other container either, no internet, and
    /// removed once it stops.
    pub fn untrusted(&self) -> bool {
        self.network.as_deref() == Some("none") && self.no_internet && self.remove_when_stopped
    }

    /// Sets the form for untrusted code, with a memory limit unless one is typed, or back to the defaults.
    pub fn set_untrusted(&mut self, on: bool) {
        self.network = on.then(|| "none".to_string());
        self.no_internet = on;
        self.remove_when_stopped = on;
        let memory = self.memory.text.trim();
        if on && memory.is_empty() {
            self.memory = TextEdit::new(UNTRUSTED_MEMORY);
        } else if !on && memory == UNTRUSTED_MEMORY {
            self.memory = TextEdit::default();
        }
    }

    pub fn request(&self) -> Result<Request, String> {
        let name = self.name.text.trim();
        if !name.is_empty() && !valid_name(name) {
            return Err(format!(
                "{name} is not a container name: use letters, digits and _ . - and start with a letter or digit"
            ));
        }
        let mut body = Map::new();
        body.insert("Image".into(), json!(self.image));
        let command = words(&self.command.text)?;
        if !command.is_empty() {
            body.insert("Cmd".into(), json!(command));
        }
        let env = lines(&self.env.text)
            .map(|line| match line.split_once('=') {
                Some((key, _)) if !key.is_empty() && !key.contains(char::is_whitespace) => Ok(line.to_string()),
                _ => Err(format!("{line} is not KEY=VALUE")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        if !env.is_empty() {
            body.insert("Env".into(), json!(env));
        }
        let mut host = Map::new();
        let mut exposed = Map::new();
        let mut bindings = Map::new();
        for line in lines(&self.ports.text) {
            let (outside, inside) = port(line)?;
            exposed.insert(inside.clone(), json!({}));
            let list = bindings.entry(inside).or_insert_with(|| json!([]));
            if let Some(list) = list.as_array_mut() {
                list.push(json!({ "HostIp": "", "HostPort": outside }));
            }
        }
        if !exposed.is_empty() {
            body.insert("ExposedPorts".into(), Value::Object(exposed));
            host.insert("PortBindings".into(), Value::Object(bindings));
        }
        let binds = lines(&self.volumes.text).map(volume).collect::<Result<Vec<_>, _>>()?;
        if !binds.is_empty() {
            host.insert("Binds".into(), json!(binds));
        }
        if let Some(network) = &self.network {
            host.insert("NetworkMode".into(), json!(network));
        }
        let memory = self.memory.text.trim();
        if !memory.is_empty() {
            let megabytes: u64 = memory
                .parse()
                .ok()
                .filter(|m| *m >= 64)
                .ok_or_else(|| format!("memory {memory} is not a number of megabytes, 64 or more"))?;
            host.insert("Memory".into(), json!(megabytes << 20));
        }
        if self.remove_when_stopped {
            host.insert("AutoRemove".into(), json!(true));
        }
        if self.no_internet {
            body.insert("Labels".into(), json!({ INTERNET_LABEL: "off" }));
        }
        if !host.is_empty() {
            body.insert("HostConfig".into(), Value::Object(host));
        }
        Ok(Request { name: (!name.is_empty()).then(|| name.to_string()), body: Value::Object(body) })
    }
}

/// The label kulube makes a container with its internet switched off by.
const INTERNET_LABEL: &str = "kulube.internet";

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty())
}

/// Docker's rule for container names.
fn valid_name(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

/// A command line split into words as a shell would split it, with '…' and "…" holding spaces.
fn words(text: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    for c in text.trim().chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            (None, c) => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if quote.is_some() {
        return Err("the command has a quote that is not closed".into());
    }
    if in_word {
        words.push(word);
    }
    Ok(words)
}

/// `8080:80` or `8080:80/udp`: the host port and the container's port with its protocol.
fn port(line: &str) -> Result<(String, String), String> {
    let refused = || format!("{line} is not HOST:CONTAINER, as 8080:80");
    let (ports, protocol) = line.split_once('/').unwrap_or((line, "tcp"));
    let (outside, inside) = ports.split_once(':').ok_or_else(refused)?;
    let number = |p: &str| p.parse::<u16>().ok().filter(|n| *n > 0);
    if number(outside).is_none() || number(inside).is_none() || !matches!(protocol, "tcp" | "udp") {
        return Err(refused());
    }
    Ok((outside.to_string(), format!("{inside}/{protocol}")))
}

/// `data:/var/lib/data`: a named volume and where it is mounted. A folder of this computer is refused: mounting one
/// is not offered yet.
fn volume(line: &str) -> Result<String, String> {
    let (name, at) = line.split_once(':').ok_or_else(|| format!("{line} is not VOLUME:/path"))?;
    if name.starts_with(['/', '.', '~']) {
        return Err(format!("{name} is a folder of this computer; only named volumes can be mounted here"));
    }
    if !valid_name(name) || !at.starts_with('/') {
        return Err(format!("{line} is not VOLUME:/path"));
    }
    Ok(line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form(image: &str, fill: impl FnOnce(&mut RunForm)) -> RunForm {
        let mut form = RunForm::new(image);
        fill(&mut form);
        form
    }

    #[test]
    fn a_filled_form_asks_for_what_was_typed() {
        let request = form("nginx:1.27", |f| {
            f.name = TextEdit::new("web");
            f.command = TextEdit::new("sh -c 'echo hi; sleep 9'");
            f.ports = TextEdit::new("8080:80\n\n 5353:53/udp ");
            f.volumes = TextEdit::new("data:/data");
            f.env = TextEdit::new("A=1\nB=x=y");
            f.network = Some("shop".into());
            f.memory = TextEdit::new("512");
            f.remove_when_stopped = true;
        })
        .request()
        .unwrap();
        assert_eq!(request.name.as_deref(), Some("web"));
        assert_eq!(
            request.body,
            json!({
                "Image": "nginx:1.27",
                "Cmd": ["sh", "-c", "echo hi; sleep 9"],
                "Env": ["A=1", "B=x=y"],
                "ExposedPorts": { "80/tcp": {}, "53/udp": {} },
                "HostConfig": {
                    "PortBindings": {
                        "80/tcp": [{ "HostIp": "", "HostPort": "8080" }],
                        "53/udp": [{ "HostIp": "", "HostPort": "5353" }],
                    },
                    "Binds": ["data:/data"],
                    "NetworkMode": "shop",
                    "Memory": 512u64 << 20,
                    "AutoRemove": true,
                },
            })
        );
    }

    #[test]
    fn untrusted_code_gets_no_network_no_internet_and_is_removed() {
        let mut form = RunForm::new("python:3");
        form.set_untrusted(true);
        assert!(form.untrusted());
        assert_eq!(
            form.request().unwrap().body,
            json!({
                "Image": "python:3",
                "Labels": { "kulube.internet": "off" },
                "HostConfig": { "NetworkMode": "none", "Memory": 1024u64 << 20, "AutoRemove": true },
            })
        );
        form.set_untrusted(false);
        assert_eq!(form.request().unwrap().body, json!({ "Image": "python:3" }));
        form.memory = TextEdit::new("300");
        form.set_untrusted(true);
        assert_eq!(form.memory.text, "300");
    }

    #[test]
    fn an_empty_form_asks_only_for_the_image() {
        let request = RunForm::new("alpine:3.20").request().unwrap();
        assert_eq!(request, Request { name: None, body: json!({ "Image": "alpine:3.20" }) });
    }

    #[test]
    fn lines_that_do_not_parse_are_refused_before_sending() {
        let refused = |fill: fn(&mut RunForm)| form("alpine", fill).request().unwrap_err();
        assert!(refused(|f| f.ports = TextEdit::new("80")).contains("HOST:CONTAINER"));
        assert!(refused(|f| f.ports = TextEdit::new("8080:80/sctp")).contains("HOST:CONTAINER"));
        assert!(refused(|f| f.volumes = TextEdit::new("/Users/me:/data")).contains("folder of this computer"));
        assert!(refused(|f| f.volumes = TextEdit::new("data")).contains("VOLUME:/path"));
        assert!(refused(|f| f.env = TextEdit::new("JUST_A_WORD")).contains("KEY=VALUE"));
        assert!(refused(|f| f.memory = TextEdit::new("lots")).contains("megabytes"));
        assert!(refused(|f| f.name = TextEdit::new("-web")).contains("not a container name"));
        assert!(refused(|f| f.command = TextEdit::new("echo 'hi")).contains("quote"));
    }
}
