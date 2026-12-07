//! What the app looks like in each of its states, drawn headless from made-up containers: no server is reached.

use crate::client::Kind;
use crate::model::{Container, Port};
use crate::{App, Engine};

pub type Scene = (&'static str, fn(&mut App));

pub const ALL: &[Scene] = &[("list", list), ("remove", remove), ("empty", empty), ("down", down)];

fn made_up(name: &str, project: Option<&str>, service: Option<&str>, running: bool, ports: &[(u16, u16)]) -> Container {
    Container {
        id: format!("{:0<64}", name.replace('-', "")),
        name: name.into(),
        image: if service == Some("db") { "postgres:17".into() } else { "nginx:1.27".into() },
        state: if running { "running" } else { "exited" }.into(),
        status: if running { "Up 12 minutes".into() } else { "Exited (0) 3 minutes ago".into() },
        project: project.map(str::to_owned),
        service: service.map(str::to_owned),
        ports: ports.iter().map(|&(host, container)| Port { host, container }).collect(),
        created: 0,
    }
}

pub fn list(s: &mut App) {
    s.engine = Engine::Up;
    s.containers = vec![
        made_up("shop-web-1", Some("shop"), Some("web"), true, &[(8080, 80)]),
        made_up("shop-db-1", Some("shop"), Some("db"), true, &[]),
        made_up("scratch", None, None, false, &[]),
    ];
    s.selected = Some(s.containers[0].id.clone());
    s.logs.begin(s.selected.clone());
    for line in [
        "/docker-entrypoint.sh: Configuration complete; ready for start up",
        "2026/12/07 10:41:02 [notice] 1#1: nginx/1.27.3",
        "2026/12/07 10:41:02 [notice] 1#1: start worker processes",
        "172.16.0.1 - - [07/Dec/2026:10:42:17 +0000] \"GET / HTTP/1.1\" 200 615",
    ] {
        s.logs.push(Kind::Out, format!("{line}\n").as_bytes());
    }
    s.logs.push(Kind::Err, b"2026/12/07 10:42:18 [error] 29#29: open() \"/usr/share/nginx/html/favicon.ico\" failed\n");
}

fn remove(s: &mut App) {
    list(s);
    s.confirm_remove = s.selected.clone();
}

fn empty(s: &mut App) {
    s.engine = Engine::Up;
}

fn down(s: &mut App) {
    s.engine = Engine::Down("no server answers on ~/Library/Application Support/kulube/docker.sock".into());
}
