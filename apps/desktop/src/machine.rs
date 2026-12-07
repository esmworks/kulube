//! The chosen container's machine beyond docker's words: what it uses (followed once a second while it runs), whether
//! it may reach the internet, and the snapshots of its disk, read and changed through kulube's own routes.

use crate::App;
use crate::client::{Closer, encode};
use crate::live::Live;
use crate::places::Confirm;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader};

/// What a running machine uses: its processes' memory, its memory in all, and its CPU share (100 is one CPU) over the
/// last second, when there was one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    pub memory: u64,
    pub limit: u64,
    pub cpu: Option<f64>,
}

impl Usage {
    /// One answer of the stats stream, which carries the sample before it beside its own.
    pub fn from_json(value: &Value) -> Option<Usage> {
        let number = |path: &str| value.pointer(path).and_then(Value::as_u64);
        let memory = number("/memory_stats/usage")?;
        let (cpu, before) =
            (number("/cpu_stats/cpu_usage/total_usage")?, number("/precpu_stats/cpu_usage/total_usage"));
        let (system, system_before) =
            (number("/cpu_stats/system_cpu_usage")?, number("/precpu_stats/system_cpu_usage"));
        let cpus = number("/cpu_stats/online_cpus").unwrap_or(1).max(1) as f64;
        let share = match (before, system_before) {
            (Some(before), Some(system_before)) if system_before > 0 && system > system_before => {
                Some(cpu.saturating_sub(before) as f64 / (system - system_before) as f64 * cpus * 100.0)
            }
            _ => None,
        };
        Some(Usage { memory, limit: number("/memory_stats/limit").unwrap_or(0), cpu: share })
    }
}

/// The followed usage of the chosen container.
#[derive(Default)]
pub struct Watch {
    pub of: Option<String>,
    pub generation: u64,
    pub usage: Option<Usage>,
    closer: Option<Closer>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub name: String,
    pub created: i64,
}

impl Snapshot {
    pub fn list(value: &Value) -> Vec<Snapshot> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let name = s.get("Name").and_then(Value::as_str)?.to_string();
                Some(Snapshot { name, created: s.get("Created").and_then(Value::as_i64).unwrap_or(0) })
            })
            .collect()
    }
}

/// The snapshots of the chosen container, once loaded, and what is being done to them.
#[derive(Default)]
pub struct Snapshots {
    pub of: Option<String>,
    pub list: Option<Vec<Snapshot>>,
    /// What is under way: "Taking a snapshot", "Putting it back", "Removing the snapshot".
    pub doing: Option<&'static str>,
}

/// The first name `snapshot-N` that none of `taken` has.
pub fn next_name(taken: &[Snapshot]) -> String {
    let highest = taken.iter().filter_map(|s| s.name.strip_prefix("snapshot-")?.parse::<u64>().ok()).max();
    format!("snapshot-{}", highest.unwrap_or(0) + 1)
}

impl App {
    /// Follows the usage of the chosen container while it runs; another container's is let go first.
    pub fn want_usage(&mut self) {
        let wanted = self.chosen().filter(|c| c.running()).map(|c| c.id.clone());
        if self.watch.of == wanted && (wanted.is_none() || self.watch.closer.is_some()) {
            return;
        }
        if let Some(closer) = self.watch.closer.take() {
            closer.close();
        }
        self.watch.generation += 1;
        self.watch.usage = None;
        self.watch.of = wanted.clone();
        if let (Some(id), Some(live)) = (wanted, &self.live) {
            self.watch.closer = live.follow_usage(&id, self.watch.generation);
        }
    }

    pub fn set_internet(&mut self, id: String, on: bool) {
        let Some(live) = &self.live else { return };
        self.notice = None;
        self.working.insert(format!("internet/{id}"));
        live.set_internet(id, on);
    }

    /// Loads the chosen container's snapshots when its pane shows them and they are another's or not loaded.
    pub fn want_snapshots(&mut self) {
        if self.tab != crate::Tab::Snapshots {
            return;
        }
        let Some(id) = self.selected.clone() else { return };
        if self.snapshots.of.as_ref() == Some(&id) && self.snapshots.list.is_some() {
            return;
        }
        if self.snapshots.of.as_ref() != Some(&id) {
            self.snapshots = Snapshots { of: Some(id.clone()), ..Snapshots::default() };
        }
        if let Some(live) = &self.live {
            live.load_snapshots(id);
        }
    }

    pub fn take_snapshot(&mut self) {
        let (Some(live), Some(id)) = (&self.live, self.snapshots.of.clone()) else { return };
        let name = next_name(self.snapshots.list.as_deref().unwrap_or_default());
        self.notice = None;
        self.snapshots.doing = Some("Taking a snapshot");
        live.change_snapshot(id, "POST", "/snapshots".into(), Some(json!({ "Name": name })));
    }

    /// The yes to putting a container back to a snapshot or removing one.
    pub fn confirm_snapshot(&mut self, what: Confirm) {
        let Some(live) = self.live.clone() else { return };
        self.notice = None;
        match what {
            Confirm::Restore(id, name) => {
                self.snapshots.doing = Some("Putting it back");
                live.change_snapshot(id, "POST", format!("/snapshots/{}/restore", encode(&name)), None);
            }
            Confirm::Snapshot(id, name) => {
                self.snapshots.doing = Some("Removing the snapshot");
                live.change_snapshot(id, "DELETE", format!("/snapshots/{}", encode(&name)), None);
            }
            _ => {}
        }
    }

    fn set_snapshots(&mut self, of: String, list: Result<Vec<Snapshot>, String>) {
        if self.snapshots.of.as_ref() != Some(&of) {
            return;
        }
        match list {
            Ok(list) => self.snapshots.list = Some(list),
            Err(why) => {
                self.snapshots.list = Some(Vec::new());
                self.notice = Some(why);
            }
        }
    }
}

impl Live {
    /// Follows what container `id` uses into the app, as watch `generation`; returns what ends it.
    pub fn follow_usage(&self, id: &str, generation: u64) -> Option<Closer> {
        let stream = self.client.stream(&format!("/containers/{id}/stats")).ok()?;
        let closer = stream.closer();
        let handle = self.handle.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream.body).lines() {
                let Ok(line) = line else { break };
                let usage = serde_json::from_str::<Value>(&line).ok().as_ref().and_then(Usage::from_json);
                handle.update_if(move |s, _| {
                    if s.watch.generation != generation || s.watch.usage == usage {
                        return false;
                    }
                    s.watch.usage = usage;
                    true
                });
            }
            // A stream that ends while the container runs (the server restarted) is followed again at the next list.
            handle.update_if(move |s, _| {
                if s.watch.generation != generation {
                    return false;
                }
                s.watch.closer = None;
                s.watch.usage = None;
                true
            });
        });
        Some(closer)
    }

    pub fn set_internet(&self, id: String, on: bool) {
        let live = self.clone();
        std::thread::spawn(move || {
            let done = live.client.post_json(&format!("/containers/{id}/internet"), &json!({ "On": on }));
            live.handle.update(move |s, _| {
                s.working.remove(&format!("internet/{id}"));
                if let Err(e) = done {
                    s.notice = Some(format!("{e:#}"));
                }
            });
            live.reload();
        });
    }

    pub fn load_snapshots(&self, id: String) {
        let live = self.clone();
        std::thread::spawn(move || {
            let list = live.client.get(&format!("/containers/{id}/snapshots"));
            let list = list.map(|value| Snapshot::list(&value)).map_err(|e| format!("{e:#}"));
            live.handle.update(move |s, _| s.set_snapshots(id, list));
        });
    }

    /// Asks for a change to container `id`'s snapshots at `rest` of its path, then loads them again.
    fn change_snapshot(&self, id: String, method: &'static str, rest: String, body: Option<Value>) {
        let live = self.clone();
        std::thread::spawn(move || {
            let path = format!("/containers/{id}{rest}");
            let done = match (method, &body) {
                ("DELETE", _) => live.client.delete(&path),
                (_, Some(body)) => live.client.post_json(&path, body).map(drop),
                (_, None) => live.client.post(&path),
            };
            let list = live.client.get(&format!("/containers/{id}/snapshots"));
            let list = list.map(|value| Snapshot::list(&value)).map_err(|e| format!("{e:#}"));
            live.handle.update(move |s, _| {
                if s.snapshots.of.as_ref() == Some(&id) {
                    s.snapshots.doing = None;
                }
                s.set_snapshots(id, list);
                if let Err(e) = done {
                    s.notice = Some(format!("{e:#}"));
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stats_answer_reads_as_memory_and_a_cpu_share() {
        let answer = json!({
            "memory_stats": { "usage": 52_000_000u64, "limit": 2_000_000_000u64 },
            "cpu_stats": { "cpu_usage": { "total_usage": 3_500_000_000u64 }, "system_cpu_usage": 22_000_000_000u64, "online_cpus": 2 },
            "precpu_stats": { "cpu_usage": { "total_usage": 3_000_000_000u64 }, "system_cpu_usage": 20_000_000_000u64 },
        });
        let usage = Usage::from_json(&answer).unwrap();
        assert_eq!((usage.memory, usage.limit), (52_000_000, 2_000_000_000));
        assert_eq!(usage.cpu, Some(50.0));
        let first = json!({
            "memory_stats": { "usage": 1u64, "limit": 2u64 },
            "cpu_stats": { "cpu_usage": { "total_usage": 1u64 }, "system_cpu_usage": 9u64 },
            "precpu_stats": { "cpu_usage": { "total_usage": 0u64 }, "system_cpu_usage": 0u64 },
        });
        assert_eq!(Usage::from_json(&first).unwrap().cpu, None);
        assert_eq!(Usage::from_json(&json!({ "memory_stats": {} })), None);
    }

    #[test]
    fn a_new_snapshot_takes_the_next_free_number() {
        let taken = Snapshot::list(&json!([{ "Name": "snapshot-2", "Created": 5 }, { "Name": "before-upgrade" }]));
        assert_eq!(next_name(&taken), "snapshot-3");
        assert_eq!(next_name(&[]), "snapshot-1");
    }
}
