//! kulube's desktop app: the containers of the kulube server on this computer, kept current by its events, with
//! their logs and the controls to start, stop, restart and remove them. It talks to the server only through docker's
//! Engine API, as docker's own tools do.

mod client;
mod live;
mod logs;
mod machine;
mod model;
mod places;
mod resources;
mod run;
mod scenes;
mod server;
mod settings;
mod terminal;
mod tray;
mod view;

use live::{Action, Live};
use model::Container;
use places::{Confirm, NewForm, Place, PullForm};
use resources::{Image, Network, Volume};
use rune::{App as Window, AppSpec};
use rune_kit::shell::PaneState;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Mutex;

/// What the chosen container's pane shows below its facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Logs,
    Terminal,
    Snapshots,
    Settings,
}

/// Whether the app reaches the server.
pub enum Engine {
    Connecting,
    Up,
    Down(String),
}

pub struct App {
    pub engine: Engine,
    pub socket: PathBuf,
    pub place: Place,
    pub containers: Vec<Container>,
    pub images: Vec<Image>,
    pub volumes: Vec<Volume>,
    pub networks: Vec<Network>,
    /// The chosen image's id, volume's name and network's name.
    pub chosen_image: Option<String>,
    pub chosen_volume: Option<String>,
    pub chosen_network: Option<String>,
    /// The image a finished pull named, chosen once the list has it.
    pub wanted_image: Option<String>,
    /// The chosen container's id.
    pub selected: Option<String>,
    /// Containers an action is under way on.
    pub busy: BTreeMap<String, Action>,
    /// The last thing that went wrong, until it is dismissed.
    pub notice: Option<String>,
    /// Images, volumes and networks a removal is under way on, as `image/<id>`, `volume/<name>`, `network/<name>`.
    pub working: BTreeSet<String>,
    /// The removal that waits for a yes.
    pub confirm: Option<Confirm>,
    pub pull: Option<PullForm>,
    pub new_volume: Option<NewForm>,
    pub new_network: Option<NewForm>,
    pub run_form: Option<run::RunForm>,
    /// What a text field edits when its dialog has just closed.
    pub spare: rune::TextEdit,
    pub logs: logs::Logs,
    pub tab: Tab,
    pub terminal: terminal::Terminal,
    pub watch: machine::Watch,
    pub snapshots: machine::Snapshots,
    pub settings: settings::Settings,
    pub details: settings::Details,
    /// The chosen container as it last was, once it is gone by itself (removed when it stopped): its pane stays, with
    /// its log, until another is chosen.
    pub departed: Option<Container>,
    pub sidebar: PaneState,
    live: Option<Live>,
    log_closer: Option<client::Closer>,
    tray: Option<rune::Tray>,
    /// The way back into the app from another thread; none when drawn headless.
    handle: Option<rune::AppHandle<App>>,
}

/// The server this app started, stopped when the app quits.
static STARTED: Mutex<Option<server::Started>> = Mutex::new(None);

impl App {
    fn new() -> App {
        App {
            engine: Engine::Connecting,
            socket: server::socket(),
            place: Place::Containers,
            containers: Vec::new(),
            images: Vec::new(),
            volumes: Vec::new(),
            networks: Vec::new(),
            chosen_image: None,
            chosen_volume: None,
            chosen_network: None,
            wanted_image: None,
            selected: None,
            busy: BTreeMap::new(),
            notice: None,
            working: BTreeSet::new(),
            confirm: None,
            pull: None,
            new_volume: None,
            new_network: None,
            run_form: None,
            spare: rune::TextEdit::default(),
            logs: logs::Logs::default(),
            tab: Tab::Logs,
            terminal: terminal::Terminal::default(),
            watch: machine::Watch::default(),
            snapshots: machine::Snapshots::default(),
            settings: settings::Settings::default(),
            details: settings::Details::default(),
            departed: None,
            sidebar: PaneState::new(280.0).range(200.0, 480.0),
            live: None,
            log_closer: None,
            tray: None,
            handle: None,
        }
    }

    pub fn chosen(&self) -> Option<&Container> {
        self.selected.as_ref().and_then(|id| self.containers.iter().find(|c| &c.id == id))
    }

    pub fn set_containers(&mut self, containers: Vec<Container>) {
        self.engine = Engine::Up;
        let gone = self.chosen().filter(|old| !containers.iter().any(|c| c.id == old.id)).cloned();
        self.containers = containers;
        if let Some(gone) = gone
            && !self.logs.lines.is_empty()
        {
            self.departed = Some(gone);
        }
        if self.chosen().is_none() && self.departed.is_none() {
            self.selected = self.containers.first().map(|c| c.id.clone());
        }
        let chosen = self.chosen().map(|c| (c.id.clone(), c.running()));
        match chosen {
            None if self.departed.is_some() => {}
            None => {
                if self.logs.of.is_some() {
                    self.show_log(None);
                }
            }
            Some((id, running)) if self.logs.of.as_ref() != Some(&id) || (running && self.logs.ended) => {
                self.show_log(Some(id))
            }
            Some(_) => {}
        }
        self.want_terminal();
        self.want_usage();
        self.want_snapshots();
        self.want_details();
        if let Some(tray) = &self.tray {
            tray::show_running(tray, self.containers.iter().filter(|c| c.running()).count());
        }
    }

    /// The server stopped answering.
    pub fn lost(&mut self, why: String) {
        self.engine = Engine::Down(why);
    }

    pub fn select(&mut self, id: String) {
        if self.selected.as_ref() != Some(&id) {
            self.departed = None;
            self.selected = Some(id.clone());
            self.show_log(Some(id));
            self.want_terminal();
            self.want_usage();
            self.want_snapshots();
            self.want_details();
        }
    }

    fn show_log(&mut self, of: Option<String>) {
        if let Some(closer) = self.log_closer.take() {
            closer.close();
        }
        let generation = self.logs.begin(of.clone());
        if let (Some(id), Some(live)) = (of, &self.live) {
            self.log_closer = live.follow(&id, generation);
        }
    }

    /// A person asked for `action`: a removal waits for a yes, the rest start now.
    pub fn ask(&mut self, id: String, action: Action) {
        if action == Action::Remove {
            self.confirm = Some(Confirm::Container(id));
        } else {
            self.run(id, action);
        }
    }

    fn run(&mut self, id: String, action: Action) {
        let Some(live) = &self.live else { return };
        self.notice = None;
        self.busy.insert(id.clone(), action);
        live.act(id, action);
    }

    pub fn stop_all(&mut self) {
        let running: Vec<String> = self
            .containers
            .iter()
            .filter(|c| c.running() && !self.busy.contains_key(&c.id))
            .map(|c| c.id.clone())
            .collect();
        for id in running {
            self.run(id, Action::Stop);
        }
    }

    pub fn retry(&mut self) {
        match (&self.live, &self.handle) {
            (Some(live), _) => live.reload(),
            (None, Some(handle)) => {
                self.engine = Engine::Connecting;
                connect(handle.clone(), true);
            }
            (None, None) => {}
        }
    }
}

/// Reaches the server off the UI thread (starting one if `may_start` and none answers) and follows it.
fn connect(handle: rune::AppHandle<App>, may_start: bool) {
    std::thread::spawn(move || match server::connect(may_start) {
        Ok((client, started)) => {
            *STARTED.lock().unwrap_or_else(|e| e.into_inner()) = started;
            // A quit that came while the server was starting found nothing to stop.
            if rune::quitting() {
                stop_started_server();
                return;
            }
            let live = Live { client, handle: handle.clone() };
            handle.update({
                let live = live.clone();
                move |s, _| s.live = Some(live)
            });
            live.load_settings();
            live.watch();
        }
        Err(e) => {
            let why = format!("{e:#}");
            handle.update(move |s, _| s.engine = Engine::Down(why));
        }
    });
}

fn stop_started_server() {
    if let Some(started) = STARTED.lock().unwrap_or_else(|e| e.into_inner()).take() {
        started.stop();
    }
}

fn main() {
    let headless = rune::is_headless();
    let spec = AppSpec {
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        scenes: scenes::ALL,
        ..AppSpec::new("kulube", (1100.0, 720.0), App::new, view::view)
    };
    let chrome = rune::Chrome { full_size_content: true, traffic_lights: Some((16.0, 25.0)), drag_regions: true };
    // The list's ages ("Up 4 minutes") are the server's words when it was loaded, and no event comes while nothing
    // changes; the window loads it again when it comes to the front, so they are not stale when looked at.
    let mut window = Window::new(spec).chrome(chrome).on_focus(|s: &mut App, focused, _| {
        if focused && let Some(live) = &s.live {
            live.reload();
        }
    });
    let handle = window.handle();
    if headless {
        // Drawn headless the app starts no server and puts no icon in the menu bar. Its scenes are made up; with
        // `--realtime` it shows a server that already answers, for a check against a real one.
        window = window.on_ready(move |_| connect(handle.clone(), false));
    } else {
        let tray = tray::start(handle.clone());
        let first = handle.clone();
        window = window
            .keep_running()
            .init(move || App { tray, handle: Some(first), ..App::new() })
            .on_ready(move |_| connect(handle.clone(), true))
            // A quit ends the process without returning from `run`, so the server this app started is stopped here.
            .on_quit(|_, _| stop_started_server());
    }
    window.run();
    stop_started_server();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removal_waits_for_a_yes() {
        let mut app = App::new();
        scenes::list(&mut app);
        let id = app.selected.clone().unwrap();
        app.ask(id.clone(), Action::Remove);
        assert_eq!(app.confirm, Some(Confirm::Container(id.clone())));
        assert!(app.busy.is_empty(), "nothing is removed before the yes");
    }

    #[test]
    fn the_first_container_is_chosen_and_a_gone_one_that_said_nothing_is_let_go() {
        let mut app = App::new();
        scenes::list(&mut app);
        let list = app.containers.clone();
        app.selected = None;
        app.set_containers(list.clone());
        assert_eq!(app.selected.as_deref(), Some(list[0].id.as_str()));
        app.logs.begin(Some(list[0].id.clone()));
        app.set_containers(list[1..].to_vec());
        assert_eq!(app.selected.as_deref(), Some(list[1].id.as_str()));
        assert_eq!(app.logs.of.as_deref(), Some(list[1].id.as_str()));
    }

    #[test]
    fn a_gone_container_that_said_something_stays_on_screen() {
        let mut app = App::new();
        scenes::list(&mut app);
        let list = app.containers.clone();
        app.select(list[0].id.clone());
        app.logs.push(client::Kind::Out, b"done\n");
        app.set_containers(list[1..].to_vec());
        assert_eq!(app.selected.as_deref(), Some(list[0].id.as_str()));
        assert_eq!(app.departed.as_ref().map(|c| c.id.as_str()), Some(list[0].id.as_str()));
    }
}
