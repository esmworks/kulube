//! The exec routes: a process to run in a running container is described first, then started (joined over a hijacked
//! connection, or left to run), resized while it runs, and asked for its exit code once it has ended. The descriptions
//! live in this server's memory, as docker's do in its daemon's.

use super::After;
use super::containers::pump;
use super::http::{Connection, Request};
use crate::engine;
use crate::local::UnixStream;
use crate::machines::{self, Control};
use crate::refusal::Refusal;
use anyhow::Result;
use kulube_protocol::{Exec, frame, read_frame, write_frame};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

struct Record {
    container: String,
    container_id: String,
    exec: Exec,
    running: bool,
    exit_code: Option<i32>,
    /// The writer to the running process, for its input and its terminal size.
    to: Option<Arc<Mutex<UnixStream>>>,
}

static EXECS: OnceLock<Mutex<HashMap<String, Record>>> = OnceLock::new();

fn execs() -> std::sync::MutexGuard<'static, HashMap<String, Record>> {
    EXECS.get_or_init(Default::default).lock().unwrap_or_else(|p| p.into_inner())
}

fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
        Some(Value::String(text)) => vec![text.clone()],
        _ => Vec::new(),
    }
}

fn size(value: Option<&Value>) -> Option<(u16, u16)> {
    let pair = value?.as_array()?;
    let rows = pair.first()?.as_u64()? as u16;
    let cols = pair.get(1)?.as_u64()? as u16;
    (rows > 0 && cols > 0).then_some((rows, cols))
}

pub fn create(c: &mut Connection, r: &Request, id: &str) -> Result<After> {
    let body = c.json(r)?;
    let config = engine::find(id)?;
    if !machines::running(&config) {
        return Err(Refusal::NotRunning(config.id).into());
    }
    let user = body.get("User").and_then(Value::as_str).unwrap_or("");
    if !user.is_empty() && user != "root" && user != "0" && user != "0:0" {
        return Err(Refusal::Unsupported(format!("exec as the user {user}")).into());
    }
    let argv = strings(body.get("Cmd"));
    if argv.is_empty() {
        anyhow::bail!("No exec command specified");
    }
    let mut env = config.env.clone();
    for pair in strings(body.get("Env")) {
        let key = pair.split_once('=').map(|(k, _)| k.to_string()).unwrap_or(pair.clone());
        env.retain(|e| e.split_once('=').map(|(k, _)| k) != Some(key.as_str()));
        env.push(pair);
    }
    let exec = Exec {
        argv,
        env,
        cwd: body
            .get("WorkingDir")
            .and_then(Value::as_str)
            .filter(|w| !w.is_empty())
            .unwrap_or(&config.workdir)
            .to_string(),
        stdin: body.get("AttachStdin").and_then(Value::as_bool).unwrap_or(false),
        tty: body.get("Tty").and_then(Value::as_bool).unwrap_or(false),
        size: size(body.get("ConsoleSize")),
    };
    let exec_id = machines::new_id()?;
    execs().insert(
        exec_id.clone(),
        Record {
            container: config.name.clone(),
            container_id: config.id.clone(),
            exec,
            running: false,
            exit_code: None,
            to: None,
        },
    );
    c.json_answer(201, &json!({ "Id": exec_id }))?;
    Ok(After::KeepOpen)
}

fn finish(exec_id: &str, code: i32) {
    if let Some(record) = execs().get_mut(exec_id) {
        record.running = false;
        record.exit_code = Some(code);
        record.to = None;
    }
}

pub fn start(c: &mut Connection, r: &Request, exec_id: &str) -> Result<After> {
    let body = c.json(r)?;
    let (container, mut exec) = {
        let execs = execs();
        let record = execs.get(exec_id).ok_or_else(|| Refusal::NoSuchExec(exec_id.to_string()))?;
        (record.container.clone(), record.exec.clone())
    };
    if let Some(tty) = body.get("Tty").and_then(Value::as_bool) {
        exec.tty = tty;
    }
    if let Some(size) = size(body.get("ConsoleSize")) {
        exec.size = Some(size);
    }
    let detach = body.get("Detach").and_then(Value::as_bool).unwrap_or(false);
    let config = engine::find(&container)?;
    let mut daemon = engine::connect(&config)?;
    let (stdin, tty) = (exec.stdin && !detach, exec.tty);
    machines::send(&mut daemon, &Control::Exec(Exec { stdin, ..exec }))?;
    let to = Arc::new(Mutex::new(daemon.try_clone()?));
    if let Some(record) = execs().get_mut(exec_id) {
        record.running = true;
        record.to = Some(to.clone());
    }
    let id = exec_id.to_string();
    if detach {
        c.empty(200)?;
        std::thread::spawn(move || {
            let code = loop {
                match read_frame(&mut daemon) {
                    Ok(Some((frame::EXIT, code))) => break code.try_into().map(i32::from_be_bytes).unwrap_or(0),
                    Ok(Some((frame::FAILED, _))) => break 126,
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break 137,
                }
            };
            finish(&id, code);
        });
        return Ok(After::KeepOpen);
    }
    c.hijack(r, if tty { "application/vnd.docker.raw-stream" } else { "application/vnd.docker.multiplexed-stream" })?;
    let mut ended = None;
    pump(c, daemon, stdin.then_some(to), tty, |code| {
        finish(&id, code);
        ended = Some(code);
    })?;
    if ended.is_none() {
        finish(&id, 137);
    }
    Ok(After::Close)
}

pub fn resize(c: &mut Connection, r: &Request, exec_id: &str) -> Result<After> {
    let to = execs().get(exec_id).ok_or_else(|| Refusal::NoSuchExec(exec_id.to_string()))?.to.clone();
    let rows: u16 = r.param("h").and_then(|h| h.parse().ok()).unwrap_or(24);
    let cols: u16 = r.param("w").and_then(|w| w.parse().ok()).unwrap_or(80);
    if let Some(to) = to {
        let mut size = rows.to_be_bytes().to_vec();
        size.extend_from_slice(&cols.to_be_bytes());
        let _ = write_frame(&mut *to.lock().unwrap_or_else(|p| p.into_inner()), frame::RESIZE, &size);
    }
    c.empty(201)?;
    Ok(After::KeepOpen)
}

pub fn inspect(c: &mut Connection, exec_id: &str) -> Result<After> {
    let value = {
        let execs = execs();
        let record = execs.get(exec_id).ok_or_else(|| Refusal::NoSuchExec(exec_id.to_string()))?;
        let (entrypoint, arguments) =
            record.exec.argv.split_first().map(|(e, a)| (e.clone(), a.to_vec())).unwrap_or_default();
        json!({
            "ID": exec_id,
            "Running": record.running,
            "ExitCode": record.exit_code,
            "ProcessConfig": { "tty": record.exec.tty, "entrypoint": entrypoint, "arguments": arguments, "privileged": false, "user": "" },
            "OpenStdin": record.exec.stdin,
            "OpenStderr": true,
            "OpenStdout": true,
            "CanRemove": false,
            "ContainerID": record.container_id,
            "DetachKeys": "",
            "Pid": 0,
        })
    };
    c.json_answer(200, &value)?;
    Ok(After::KeepOpen)
}
