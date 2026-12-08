//! What the app looks like in each of its states, drawn headless from made-up containers, images, volumes and
//! networks: no server is reached.

use crate::client::Kind;
use crate::model::{Container, Port};
use crate::places::{Confirm, NewForm, Place, PullForm};
use crate::resources::{Image, Network, Volume, now};
use crate::run::RunForm;
use crate::terminal::State;
use crate::{App, Engine};
use rune::TextEdit;

pub type Scene = (&'static str, fn(&mut App));

pub const ALL: &[Scene] = &[
    ("list", list),
    ("remove", remove),
    ("empty", empty),
    ("down", down),
    ("images", images),
    ("image-unused", image_unused),
    ("pull", pull),
    ("pull-failed", pull_failed),
    ("run", run),
    ("run-refused", run_refused),
    ("volumes", volumes),
    ("volume-remove", volume_remove),
    ("networks", networks),
    ("new-network", new_network),
    ("terminal", terminal),
    ("terminal-ended", terminal_ended),
    ("usage", usage),
    ("internet-off", internet_off),
    ("snapshots", snapshots),
    ("snapshot-restore", snapshot_restore),
    ("run-untrusted", run_untrusted),
    ("departed", departed),
];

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
        image_id: String::new(),
        volumes: Vec::new(),
        networks: Vec::new(),
        internet: Some(crate::model::Internet { switch: true, reaches: true }),
    }
}

pub fn list(s: &mut App) {
    s.engine = Engine::Up;
    let mut web = made_up("shop-web-1", Some("shop"), Some("web"), true, &[(8080, 80)]);
    let mut db = made_up("shop-db-1", Some("shop"), Some("db"), true, &[]);
    let mut scratch = made_up("scratch", None, None, false, &[]);
    web.image_id = "sha256:nginx".into();
    web.networks = vec!["shop_default".into()];
    db.image_id = "sha256:postgres".into();
    db.volumes = vec!["shop_data".into()];
    db.networks = vec!["shop_default".into()];
    scratch.networks = vec!["bridge".into()];
    let web_id = web.id.clone();
    s.containers = vec![web, db, scratch];
    let made = now();
    s.images = vec![
        Image {
            id: "sha256:alpine".into(),
            tags: vec!["alpine:3.20".into()],
            size: 8_830_000,
            created: made - 3 * 86400,
        },
        Image {
            id: "sha256:nginx".into(),
            tags: vec!["nginx:1.27".into()],
            size: 192_400_000,
            created: made - 9 * 86400,
        },
        Image {
            id: "sha256:postgres".into(),
            tags: vec!["postgres:17".into()],
            size: 438_000_000,
            created: made - 20 * 86400,
        },
    ];
    s.volumes = vec![
        Volume { name: "cache".into(), created: "2026-12-06T09:12:40Z".into(), project: None },
        Volume { name: "shop_data".into(), created: "2026-12-07T10:40:58Z".into(), project: Some("shop".into()) },
    ];
    let network = |name: &str, internal: bool, project: Option<&str>| Network {
        id: format!("{:0<64}", name.replace('_', "")),
        name: name.into(),
        driver: "bridge".into(),
        internal,
        project: project.map(str::to_owned),
    };
    s.networks = vec![
        network("bridge", false, None),
        network("host", false, None),
        network("none", false, None),
        network("shop_default", false, Some("shop")),
        network("sandbox", true, None),
    ];
    s.chosen_image = Some("sha256:nginx".into());
    s.chosen_volume = Some("shop_data".into());
    s.chosen_network = Some("shop_default".into());
    s.selected = Some(web_id);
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
    s.confirm = s.selected.clone().map(Confirm::Container);
}

fn images(s: &mut App) {
    list(s);
    s.place = Place::Images;
}

fn image_unused(s: &mut App) {
    images(s);
    s.chosen_image = Some("sha256:alpine".into());
}

fn pull(s: &mut App) {
    images(s);
    s.pull = Some(PullForm {
        reference: TextEdit::new("redis:7"),
        progress: Some("Pulling from redis".into()),
        error: None,
        pulling: true,
    });
}

fn pull_failed(s: &mut App) {
    images(s);
    s.pull = Some(PullForm {
        reference: TextEdit::new("redis:77"),
        progress: None,
        error: Some("manifest for redis:77 not found: manifest unknown".into()),
        pulling: false,
    });
}

fn run(s: &mut App) {
    images(s);
    let mut form = RunForm::new("nginx:1.27");
    form.name = TextEdit::new("web");
    form.ports = TextEdit::new("8080:80");
    form.env = TextEdit::new("NGINX_PORT=80");
    form.network = Some("shop_default".into());
    s.run_form = Some(form);
}

fn run_refused(s: &mut App) {
    run(s);
    if let Some(form) = &mut s.run_form {
        form.volumes = TextEdit::new("/Users/me/site:/usr/share/nginx/html");
        form.error = form.request().err();
    }
}

fn volumes(s: &mut App) {
    list(s);
    s.place = Place::Volumes;
}

fn volume_remove(s: &mut App) {
    volumes(s);
    s.chosen_volume = Some("cache".into());
    s.confirm = Some(Confirm::Volume("cache".into()));
}

fn networks(s: &mut App) {
    list(s);
    s.place = Place::Networks;
}

fn new_network(s: &mut App) {
    networks(s);
    s.new_network = Some(NewForm { name: TextEdit::new("sandbox-2"), internal: true, ..NewForm::default() });
}

fn empty(s: &mut App) {
    s.engine = Engine::Up;
}

fn down(s: &mut App) {
    s.engine = Engine::Down("no server answers on ~/Library/Application Support/kulube/docker.sock".into());
}

fn terminal(s: &mut App) {
    list(s);
    s.tab = crate::Tab::Terminal;
    s.terminal.of = s.selected.clone();
    s.terminal.state = State::Open;
    let shown = "root@shop-web-1:/# ls --color /\r\n\x1b[34mbin\x1b[0m  \x1b[34metc\x1b[0m  \x1b[34mhome\x1b[0m  \
        \x1b[34musr\x1b[0m  \x1b[34mvar\x1b[0m  \x1b[32mentrypoint.sh\x1b[0m\r\nroot@shop-web-1:/# nginx -t\r\n\
        nginx: configuration file /etc/nginx/nginx.conf test is \x1b[1;32msuccessful\x1b[0m\r\nroot@shop-web-1:/# ";
    s.terminal.screen.lock().unwrap_or_else(|e| e.into_inner()).process(shown.as_bytes());
}

fn terminal_ended(s: &mut App) {
    list(s);
    s.tab = crate::Tab::Terminal;
    s.terminal.of = s.selected.clone();
    s.terminal.state = State::Ended(None);
}

fn usage(s: &mut App) {
    list(s);
    s.watch.of = s.selected.clone();
    s.watch.usage = Some(crate::machine::Usage { memory: 187_400_000, limit: 2_080_000_000, cpu: Some(12.4) });
}

fn internet_off(s: &mut App) {
    usage(s);
    if let Some(first) = s.containers.first_mut() {
        first.internet = Some(crate::model::Internet { switch: false, reaches: false });
    }
}

fn snapshots(s: &mut App) {
    list(s);
    s.tab = crate::Tab::Snapshots;
    s.selected = s.containers.get(2).map(|c| c.id.clone());
    let made = now();
    s.snapshots.of = s.selected.clone();
    s.snapshots.list = Some(vec![
        crate::machine::Snapshot { name: "snapshot-2".into(), created: made - 240 },
        crate::machine::Snapshot { name: "snapshot-1".into(), created: made - 3 * 86400 },
    ]);
}

fn snapshot_restore(s: &mut App) {
    snapshots(s);
    s.confirm = s.containers.get(2).map(|c| Confirm::Restore(c.id.clone(), "snapshot-2".into()));
}

fn run_untrusted(s: &mut App) {
    run(s);
    if let Some(form) = &mut s.run_form {
        form.set_untrusted(true);
    }
}

fn departed(s: &mut App) {
    list(s);
    let gone = s.containers.remove(2);
    s.selected = Some(gone.id.clone());
    s.logs.begin(Some(gone.id.clone()));
    s.logs.push(Kind::Out, b"Running the tests\n42 passed in 3.1s\n");
    s.logs.end();
    s.departed = Some(gone);
}
