//! The app's work with the server, all of it off the UI thread: the container list, kept current by the events
//! stream; the shown container's followed log; and the actions a person takes, each of which can take seconds (a stop
//! waits for the process to end). Answers reach the app through its handle.

use crate::App;
use crate::client::{Client, Closer, Demux, Kind};
use crate::model::Container;
use rune::AppHandle;
use std::io::{BufRead, BufReader, Read};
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

/// `{"type":["container"]}`: only containers' events, as the URL carries it.
const CONTAINER_EVENTS: &str = "/events?filters=%7B%22type%22%3A%5B%22container%22%5D%7D";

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

    /// Keeps the list current for as long as the app runs: loads it whenever the events stream (re)connects, and
    /// again after each burst of events. A stream that breaks is opened again a second later.
    pub fn watch(&self) {
        let live = self.clone();
        std::thread::spawn(move || {
            loop {
                match live.client.stream(CONTAINER_EVENTS) {
                    Ok(stream) => {
                        live.load();
                        let mut lines = BufReader::new(stream.body);
                        let mut line = String::new();
                        while matches!(lines.read_line(&mut line), Ok(n) if n > 0) {
                            line.clear();
                            while lines.buffer().contains(&b'\n') {
                                let _ = lines.read_line(&mut line);
                                line.clear();
                            }
                            live.load();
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
                let pieces =
                    if multiplexed { demux.push(&buffer[..n]) } else { vec![(Kind::Out, buffer[..n].to_vec())] };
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
}
