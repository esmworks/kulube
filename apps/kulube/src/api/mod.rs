//! Docker's Engine API on a local socket (`kulube serve`), so that the docker command line, compose and the libraries
//! that speak to docker's daemon work with kulube when `DOCKER_HOST` names this socket. It answers what those clients
//! ask with kulube's own operations (`crate::engine`), in docker's shapes. A request it has no answer for is written to
//! its error output, so that what clients need shows itself.

mod containers;
mod events;
mod exec;
mod http;
mod images;
pub(crate) mod networks;
mod settings;
mod snapshots;
mod stats;
mod system;

pub use containers::default_network;
pub use networks::name_of as network_name;
mod volumes;

use crate::args::Args;
use crate::local::{UnixListener, UnixStream};
use crate::refusal;
use anyhow::{Context, Result};
use http::{Connection, Request};
use std::path::PathBuf;

/// The API version kulube answers as. Clients speak the older of theirs and this one.
pub const API_VERSION: &str = "1.45";
pub const MIN_API_VERSION: &str = "1.24";

/// Where the socket is when not named: in kulube's data folder.
pub fn default_socket() -> PathBuf {
    crate::paths::home().join("docker.sock")
}

/// `kulube serve [--socket PATH]`.
pub fn serve(args: &[String]) -> Result<()> {
    let args = Args::parse(args, &["--socket", "-H"])?;
    if let Some(word) = args.switches.first().or(args.rest.first()) {
        anyhow::bail!("serve takes only --socket PATH, not {word}");
    }
    let socket = args
        .one(&["--socket", "-H"])
        .map(|s| PathBuf::from(s.trim_start_matches("unix://")))
        .unwrap_or_else(default_socket);
    if let Some(folder) = socket.parent() {
        std::fs::create_dir_all(folder)?;
    }
    if UnixStream::connect(&socket).is_ok() {
        anyhow::bail!("another server answers on {} already", socket.display());
    }
    let _ = std::fs::remove_file(&socket);
    let listener =
        UnixListener::bind(&socket).with_context(|| format!("{} cannot be listened on", socket.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))?;
    }
    eprintln!("kulube: serving docker's Engine API on unix://{}", socket.display());
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        std::thread::spawn(move || {
            if let Err(e) = connection(stream)
                && !gone(&e)
            {
                eprintln!("kulube: a connection: {e:#}");
            }
        });
    }
    Ok(())
}

/// Whether an error only says the client went away, as clients of waits and followed logs do when they have enough.
fn gone(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| matches!(e.kind(), std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset))
    })
}

/// What a handler leaves of the connection: open for the next request, or done with (a hijacked or streamed answer).
pub enum After {
    KeepOpen,
    Close,
}

fn connection(stream: UnixStream) -> Result<()> {
    let mut connection = Connection::new(stream)?;
    while let Some(request) = connection.next()? {
        match route(&mut connection, &request) {
            Ok(After::KeepOpen) => {}
            Ok(After::Close) => return Ok(()),
            Err(e) if connection.started => return Err(e),
            Err(e) => {
                let (status, message) = match refusal::of(&e) {
                    Some(refusal) => (refusal.status(), refusal.to_string()),
                    None => (500, format!("{e:#}")),
                };
                if status == 500 {
                    eprintln!("kulube: {} {}: {message}", request.method, request.path);
                }
                // A body the handler did not take is read past, which keeps the connection usable. One it took may be
                // only partly read, and reading on would wait for bytes that never come, so the connection ends after
                // the answer.
                let taken = connection.body_taken();
                if !taken {
                    let _ = connection.body(&request);
                }
                connection.error(status, &message)?;
                if taken {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

fn route(c: &mut Connection, r: &Request) -> Result<After> {
    let segments: Vec<&str> = r.path.trim_matches('/').split('/').collect();
    let method = r.method.as_str();
    match (method, segments.as_slice()) {
        ("GET" | "HEAD", ["_ping"]) => system::ping(c, r),
        ("GET", ["version"]) => system::version(c),
        ("GET", ["info"]) => system::info(c),
        ("GET", ["events"]) => events::stream(c, r),
        ("GET", ["kulube", "defaults"]) => settings::get_defaults(c),
        ("POST", ["kulube", "defaults"]) => settings::set_defaults(c, r),

        ("GET", ["containers", "json"]) => containers::list(c, r),
        ("POST", ["containers", "create"]) => containers::create(c, r),
        ("GET", ["containers", id, "json"]) => containers::inspect(c, id),
        ("POST", ["containers", id, "start"]) => containers::start(c, r, id),
        ("POST", ["containers", id, "stop"]) => containers::stop(c, r, id),
        ("POST", ["containers", id, "restart"]) => containers::restart(c, r, id),
        ("POST", ["containers", id, "kill"]) => containers::kill(c, r, id),
        ("POST", ["containers", id, "wait"]) => containers::wait(c, r, id),
        ("DELETE", ["containers", id]) => containers::remove(c, r, id),
        ("POST", ["containers", id, "attach"]) => containers::attach(c, r, id),
        ("POST", ["containers", id, "resize"]) => containers::resize(c, r, id),
        ("POST", ["containers", id, "internet"]) => networks::internet(c, r, id),
        ("POST", ["containers", id, "update"]) => settings::update(c, r, id),
        ("GET", ["containers", id, "stats"]) => stats::stats(c, r, id),
        ("GET", ["containers", id, "snapshots"]) => snapshots::list(c, id),
        ("POST", ["containers", id, "snapshots"]) => snapshots::take(c, r, id),
        ("POST", ["containers", id, "snapshots", name, "restore"]) => snapshots::restore(c, id, name),
        ("DELETE", ["containers", id, "snapshots", name]) => snapshots::remove(c, id, name),
        ("GET", ["containers", id, "logs"]) => containers::logs(c, r, id),
        ("HEAD", ["containers", id, "archive"]) => containers::archive_stat(c, r, id),
        ("GET", ["containers", id, "archive"]) => containers::archive_get(c, r, id),
        ("PUT", ["containers", id, "archive"]) => containers::archive_put(c, r, id),
        ("POST", ["containers", id, "exec"]) => exec::create(c, r, id),

        ("POST", ["exec", id, "start"]) => exec::start(c, r, id),
        ("POST", ["exec", id, "resize"]) => exec::resize(c, r, id),
        ("GET", ["exec", id, "json"]) => exec::inspect(c, id),

        ("GET", ["images", "json"]) => images::list(c, r),
        ("POST", ["images", "create"]) => images::pull(c, r),
        ("POST", ["build"]) => images::build(c, r),
        ("GET", ["images", rest @ .., "json"]) => images::inspect(c, &rest.join("/")),
        ("POST", ["images", rest @ .., "tag"]) => images::tag(c, r, &rest.join("/")),
        ("DELETE", ["images", rest @ ..]) => images::remove(c, r, &rest.join("/")),

        ("GET", ["volumes"]) => volumes::list(c, r),
        ("POST", ["volumes", "create"]) => volumes::create(c, r),
        ("GET", ["volumes", name]) => volumes::inspect(c, name),
        ("DELETE", ["volumes", name]) => volumes::remove(c, r, name),

        ("GET", ["networks"]) => networks::list(c, r),
        ("POST", ["networks", "create"]) => networks::create(c, r),
        ("GET", ["networks", id]) => networks::inspect(c, id),
        ("DELETE", ["networks", id]) => networks::remove(c, id),
        ("POST", ["networks", id, "connect"]) => networks::connect(c, r, id),
        ("POST", ["networks", id, "disconnect"]) => networks::disconnect(c, r, id),

        _ => {
            eprintln!("kulube: no answer for {} {}", r.method, r.path);
            let _ = c.body(r);
            c.error(404, &format!("kulube does not answer {} {}", r.method, r.path))?;
            Ok(After::KeepOpen)
        }
    }
}
