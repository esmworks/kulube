//! The app's work with the server, all of it off the UI thread: the lists of containers, images, volumes and networks,
//! kept current by the events stream; the shown container's followed log and shell; and the actions a person takes, each of
//! which can take seconds (a stop waits for the process to end, a pull for the download). Answers reach the app
//! through its handle.

use crate::App;
use crate::client::{Client, Closer, Demux, Hijacked, Kind, encode};
use crate::model::Container;
use crate::places::Place;
use crate::resources::{Image, Network, Volume};
use crate::run::Request;
use crate::terminal::Screen;
use rune::AppHandle;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

/// How the app reaches the server and itself from another thread.
#[derive(Clone)]
pub struct Live {
    pub client: Client,
    pub handle: AppHandle<App>,
}

/// What a person can do to a container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    Remove,
}

impl Action {
    /// What the row says while it is under way.
    pub fn doing(self) -> &'static str {
        match self {
            Action::Start => "Starting",
            Action::Stop => "Stopping",
            Action::Restart => "Restarting",
            Action::Remove => "Removing",
        }
    }
}

impl Live {
    /// Asks for the list now, and puts it in the app when it comes.
    pub fn reload(&self) {
        let live = self.clone();
        std::thread::spawn(move || live.load());
    }

    fn load(&self) {
        let answer = self.client.get("/containers/json?all=1");
        self.handle.update(move |s, _| match answer {
            Ok(list) => s.set_containers(Container::list(&list)),
            Err(e) => s.lost(format!("{e:#}")),
        });
    }

    /// Loads the list of one kind of thing the events stream speaks of: `container`, `image`, `volume` or `network`.
    pub fn load_kind(&self, kind: &str) {
        let path = match kind {
            "container" => return self.load(),
            "image" => "/images/json",
            "volume" => "/volumes",
            "network" => "/networks",
            _ => return,
        };
        let answer = self.client.get(path);
        let kind = kind.to_string();
        self.handle.update(move |s, _| match answer {
            Ok(list) => match kind.as_str() {
                "image" => s.set_images(Image::list(&list)),
                "volume" => s.set_volumes(Volume::list(&list)),
                _ => s.set_networks(Network::list(&list)),
            },
            Err(e) => s.lost(format!("{e:#}")),
        });
    }

    fn load_all(&self) {
        for kind in ["container", "image", "volume", "network"] {
            self.load_kind(kind);
        }
    }

    /// Keeps the lists current for as long as the app runs: loads them all whenever the events stream (re)connects,
    /// and after each burst of events loads again the lists the burst spoke of. A stream that breaks is opened again a
    /// second later.
    pub fn watch(&self) {
        let live = self.clone();
        std::thread::spawn(move || {
            loop {
                match live.client.stream("/events") {
                    Ok(stream) => {
                        live.load_all();
                        let mut lines = BufReader::new(stream.body);
                        let mut line = String::new();
                        let mut kinds = BTreeSet::new();
                        while matches!(lines.read_line(&mut line), Ok(n) if n > 0) {
                            kinds.extend(kind_of(&line));
                            line.clear();
                            while lines.buffer().contains(&b'\n') {
                                let _ = lines.read_line(&mut line);
                                kinds.extend(kind_of(&line));
                                line.clear();
                            }
                            for kind in std::mem::take(&mut kinds) {
                                live.load_kind(&kind);
                            }
                        }
                    }
                    Err(e) => {
                        let message = format!("{e:#}");
                        live.handle.update(move |s, _| s.lost(message));
                    }
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    /// Follows the log of container `id` into the app, as stream `generation`; returns what ends it.
    pub fn follow(&self, id: &str, generation: u64) -> Option<Closer> {
        let path = format!("/containers/{id}/logs?follow=1&stdout=1&stderr=1&tail=1000");
        let stream = match self.client.stream(&path) {
            Ok(stream) => stream,
            Err(e) => {
                let message = format!("{e:#}");
                self.handle.update(move |s, _| s.notice = Some(message));
                return None;
            }
        };
        let closer = stream.closer();
        let handle = self.handle.clone();
        std::thread::spawn(move || {
            let (mut body, multiplexed) = (stream.body, stream.multiplexed);
            let mut demux = Demux::default();
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let n = match body.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let Some(chunk) = buffer.get(..n) else { break };
                let pieces = if multiplexed { demux.push(chunk) } else { vec![(Kind::Out, chunk.to_vec())] };
                handle.update_if(move |s, _| {
                    if s.logs.generation != generation {
                        return false;
                    }
                    for (kind, bytes) in &pieces {
                        s.logs.push(*kind, bytes);
                    }
                    true
                });
            }
            handle.update_if(move |s, _| {
                if s.logs.generation != generation {
                    return false;
                }
                s.logs.end();
                true
            });
        });
        Some(closer)
    }

    /// Does `action` to container `id`, then says how it went and loads the list again.
    pub fn act(&self, id: String, action: Action) {
        let live = self.clone();
        std::thread::spawn(move || {
            let done = match action {
                Action::Start => live.client.post(&format!("/containers/{id}/start")),
                Action::Stop => live.client.post(&format!("/containers/{id}/stop")),
                Action::Restart => live.client.post(&format!("/containers/{id}/restart")),
                Action::Remove => live.client.delete(&format!("/containers/{id}?force=1")),
            };
            live.handle.update(move |s, _| {
                s.busy.remove(&id);
                if let Err(e) = done {
                    s.notice = Some(format!("{e:#}"));
                }
            });
            live.load();
        });
    }
    /// Pulls `reference`, telling the pull dialog the server's words as they come.
    pub fn pull(&self, reference: String) {
        let live = self.clone();
        std::thread::spawn(move || {
            let failure = live.pull_now(&reference).err().map(|e| format!("{e:#}"));
            live.handle.update(move |s, _| s.pulled(&reference, failure));
            live.load_kind("image");
        });
    }

    fn pull_now(&self, reference: &str) -> anyhow::Result<()> {
        let stream = self.client.post_stream(&format!("/images/create?fromImage={}", encode(reference)))?;
        for line in BufReader::new(stream.body).lines() {
            let Ok(event) = serde_json::from_str::<Value>(&line?) else { continue };
            if let Some(error) = event.get("error").and_then(Value::as_str) {
                anyhow::bail!("{error}");
            }
            if let Some(status) = event.get("status").and_then(Value::as_str) {
                let status = status.to_string();
                self.handle.update(move |s, _| {
                    if let Some(form) = &mut s.pull {
                        form.progress = Some(status);
                    }
                });
            }
        }
        Ok(())
    }

    /// Makes volume or network `name` (the server names it when `name` is empty).
    pub fn create(&self, place: Place, name: String, internal: bool) {
        let live = self.clone();
        std::thread::spawn(move || {
            let (path, body, kind) = match place {
                Place::Networks => ("/networks/create", json!({ "Name": name, "Internal": internal }), "network"),
                _ => ("/volumes/create", json!({ "Name": name }), "volume"),
            };
            let answer = live.client.post_json(path, &body);
            let made = match &answer {
                Ok(value) if kind == "volume" => value.get("Name").and_then(Value::as_str).unwrap_or(&name).to_string(),
                _ => name.clone(),
            };
            let failure = answer.err().map(|e| format!("{e:#}"));
            live.handle.update(move |s, _| s.made(place, made, failure));
            live.load_kind(kind);
        });
    }

    /// Removes an image, volume or network: `what` is the route (`images`, `volumes`, `networks`), `id` its id or name.
    pub fn remove(&self, what: &'static str, id: String) {
        let live = self.clone();
        std::thread::spawn(move || {
            let done = live.client.delete(&format!("/{what}/{}", encode(&id)));
            let key = format!("{}/{id}", what.trim_end_matches('s'));
            live.handle.update(move |s, _| {
                s.working.remove(&key);
                if let Err(e) = done {
                    s.notice = Some(format!("{e:#}"));
                }
            });
            live.load_kind(what.trim_end_matches('s'));
        });
    }

    /// Makes a container as `request` asks and starts it.
    pub fn run(&self, request: Request) {
        let live = self.clone();
        std::thread::spawn(move || {
            let path = match &request.name {
                Some(name) => format!("/containers/create?name={}", encode(name)),
                None => "/containers/create".to_string(),
            };
            let (created, failure) = match live.client.post_json(&path, &request.body) {
                Err(e) => (None, Some(format!("{e:#}"))),
                Ok(answer) => {
                    let id = answer.get("Id").and_then(Value::as_str).unwrap_or("").to_string();
                    let started = live.client.post(&format!("/containers/{id}/start"));
                    (Some(id), started.err().map(|e| format!("It was made but did not start: {e:#}")))
                }
            };
            live.load();
            live.handle.update(move |s, _| s.ran(created, failure));
        });
    }
}

impl Live {
    /// Opens a shell in container `id` at `size` (rows, columns) and feeds what it writes into `screen` off the UI
    /// thread, asking the app for one redraw at a time; shell `generation` of the app's terminal.
    pub fn open_terminal(
        &self,
        id: String,
        generation: u64,
        size: (u16, u16),
        screen: Screen,
        pending: Arc<AtomicBool>,
    ) {
        let live = self.clone();
        std::thread::spawn(move || {
            let mine = move |s: &App| s.terminal.generation == generation;
            let opened = live.start_shell(&id, size);
            let (exec, hijacked) = match opened {
                Ok(opened) => opened,
                Err(e) => {
                    let why = format!("{e:#}");
                    live.handle.update_if(move |s, _| {
                        mine(s) && {
                            s.terminal.ended(Some(why));
                            true
                        }
                    });
                    return;
                }
            };
            let Hijacked { mut reader, writer, closer } = hijacked;
            let (input, typed) = mpsc::channel::<Vec<u8>>();
            std::thread::spawn(move || {
                let mut writer = writer;
                for bytes in typed {
                    if writer.write_all(&bytes).is_err() {
                        break;
                    }
                }
            });
            live.handle.update_if({
                let closer = closer.clone();
                move |s, tx| {
                    if !mine(s) {
                        closer.close();
                        return false;
                    }
                    if let Some((exec, size)) = s.terminal.opened(exec, input, closer)
                        && let Some(live) = &s.live
                    {
                        live.resize_terminal(exec, size);
                    }
                    tx.focus("terminal", false);
                    true
                }
            });
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let n = match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let Some(chunk) = buffer.get(..n) else { break };
                screen.lock().unwrap_or_else(|e| e.into_inner()).process(chunk);
                if !pending.swap(true, Ordering::AcqRel) {
                    live.handle.update_if(move |s, _| {
                        s.terminal.take_pending();
                        mine(s)
                    });
                }
            }
            closer.close();
            live.handle.update_if(move |s, _| {
                mine(s) && {
                    s.terminal.ended(None);
                    true
                }
            });
        });
    }

    /// Asks the server for a shell (bash where the image has one) with a terminal of `size`, and joins it.
    fn start_shell(&self, id: &str, (rows, cols): (u16, u16)) -> anyhow::Result<(String, Hijacked)> {
        let shell = "if command -v bash >/dev/null 2>&1; then exec bash; else exec sh; fi";
        let exec = self.client.post_json(
            &format!("/containers/{}/exec", encode(id)),
            &json!({
                "AttachStdin": true,
                "AttachStdout": true,
                "AttachStderr": true,
                "Tty": true,
                "Cmd": ["/bin/sh", "-c", shell],
                "Env": ["TERM=xterm-256color"],
                "ConsoleSize": [rows, cols],
            }),
        )?;
        let exec = exec.get("Id").and_then(Value::as_str).unwrap_or("").to_string();
        let hijacked = self.client.hijack(
            &format!("/exec/{exec}/start"),
            &json!({ "Detach": false, "Tty": true, "ConsoleSize": [rows, cols] }),
        )?;
        Ok((exec, hijacked))
    }

    /// Tells shell `exec` its terminal is now `size`, so the program in it lays itself out again.
    pub fn resize_terminal(&self, exec: String, (rows, cols): (u16, u16)) {
        let client = self.client.clone();
        std::thread::spawn(move || {
            let _ = client.post(&format!("/exec/{exec}/resize?h={rows}&w={cols}"));
        });
    }
}

/// The kind of thing one event line speaks of (`container`, `image`, ...), if it says.
fn kind_of(line: &str) -> Option<String> {
    let event: Value = serde_json::from_str(line).ok()?;
    event.get("Type").and_then(Value::as_str).map(str::to_owned)
}
