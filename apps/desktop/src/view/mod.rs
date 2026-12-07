//! The window: the places (containers, images, volumes, networks) at the top of the sidebar, the chosen place's list
//! below them, the settings at its foot, and the chosen thing in the main pane, with its controls in the toolbar.

mod containers;
mod details;
mod dialogs;
mod settings;
mod snapshots;
mod terminal;
mod things;

use crate::places::Place;
use crate::{App, Engine};
use rune::{Align, Cx, El, Tx, col, el, row, text};
use rune_kit::shell::{PaneMotion, Sidebar, SidebarRow, SidebarToggle, SplitView, Toolbar};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use rune_theme_opencode::icons as oc;
use std::path::Path;

pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark());
    let mut layer = Vec::new();
    let (main, toolbar) = match &s.engine {
        Engine::Down(why) => (engine_down(why, k), Toolbar::new().title("kulube")),
        Engine::Connecting => (
            message(k, "Reaching kulube", "The app is looking for kulube's server, or starting one."),
            Toolbar::new().title("kulube"),
        ),
        Engine::Up => match s.place {
            Place::Containers => containers::pane_and_toolbar(s, k),
            Place::Images => things::images(s, k),
            Place::Volumes => things::volumes(s, k),
            Place::Networks => things::networks(s, k),
            Place::Settings => settings::page(s, k),
        },
    };
    dialogs::all(s, k, &mut layer);
    let mut bar =
        Sidebar::new().label(s.place.title()).inset(0.0).header_padding(0.0, 12.0).row_gap(2.0).header(places(s, k));
    let sections = match s.place {
        Place::Containers => containers::sections(s, k),
        Place::Images => things::image_rows(s, k),
        Place::Volumes => things::volume_rows(s, k),
        Place::Networks => things::network_rows(s, k),
        Place::Settings => Vec::new(),
    };
    for section in sections {
        bar = bar.section(section);
    }
    let body = SplitView::new(main)
        .sidebar(&s.sidebar, |s: &mut App| &mut s.sidebar, bar.footer(foot(s, k)).build(k))
        .toolbar(toolbar)
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(8.0)
        .toolbar_in_panel()
        .sidebar_padding(18.0, 10.0)
        .sidebar_toggle(SidebarToggle::new().size(ControlSize::Large).past_lights(16.0).edge(18.0).gap(4.0).in_header())
        .pane_motion(PaneMotion::new())
        .reduced_motion(cx.is_reduced_motion())
        .build(k);
    rune_kit::root(body, layer).on_paste(|s: &mut App, text: &str, _: &mut Tx| s.paste(text))
}

/// The four places, each with how many things it holds.
fn places(s: &App, k: &Kit) -> El {
    let rows = Place::ALL.into_iter().map(|place| {
        let (icon, count) = match place {
            Place::Containers => (&oc::CUBE, s.containers.len()),
            Place::Images => (&oc::ARCHIVE, s.images.len()),
            Place::Volumes => (&oc::SERVER, s.volumes.len()),
            Place::Networks => (&oc::SHARE, s.networks.len()),
            Place::Settings => (&oc::SETTINGS_GEAR, 0),
        };
        SidebarRow::new(place.title())
            .icon(icon)
            .detail(count.to_string())
            .selected(s.place == place)
            .on_select(move |s: &mut App, _| s.go(place))
            .build(k)
            .key(format!("nav/{}", place.key()))
    });
    col().w_full().gap(2.0).children(rows)
}

/// The sidebar's foot: the way to the settings, then whether the server answers.
fn foot(s: &App, k: &Kit) -> El {
    let settings = SidebarRow::new(Place::Settings.title())
        .icon(&oc::SETTINGS_GEAR)
        .selected(s.place == Place::Settings)
        .on_select(|s: &mut App, _| s.open_settings())
        .build(k)
        .key("nav/settings");
    col().w_full().gap(4.0).child(settings).child(engine_line(s, k))
}

/// The sidebar's last line: whether the server answers, and how many containers run.
fn engine_line(s: &App, k: &Kit) -> El {
    let (color, words) = match &s.engine {
        Engine::Up => (k.c.success.icon, format!("{} running", s.containers.iter().filter(|c| c.running()).count())),
        Engine::Connecting => (k.c.icon_faint, "Connecting".to_string()),
        Engine::Down(_) => (k.c.danger.icon, "Not reachable".to_string()),
    };
    row()
        .key("engine")
        .w_full()
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .center_y()
        .child(el().size(8.0, 8.0).radius(4.0).fill(color))
        .child(text(words).font(k.ty.small).color(k.c.text_muted))
}

/// A toolbar button; one that is not `enabled` is drawn dimmed and does nothing.
fn tool(label: &str, k: &Kit, enabled: bool, press: impl Fn(&mut App) + 'static) -> El {
    let mut b = Button::new(label).variant(ButtonVariant::Ghost).control_size(ControlSize::Regular).disabled(!enabled);
    if enabled {
        b = b.on_press(press);
    }
    b.build(k).key(format!("do/{label}"))
}

/// A named value in a pane's facts.
fn fact(k: &Kit, name: &str, words: String) -> El {
    col()
        .gap(2.0)
        .shrink()
        .child(text(name.to_owned()).font(k.ty.small).color(k.c.text_faint))
        .child(text(words).font(k.ty.ui).color(k.c.text_base).truncate())
}

fn notice_line(words: &str, k: &Kit) -> El {
    row()
        .key("notice")
        .w_full()
        .padding(10.0)
        .gap(10.0)
        .radius(k.radius.md)
        .fill(k.c.danger.bg)
        .center_y()
        .child(text(words.to_owned()).font(k.ty.ui).color(k.c.danger.fg).wrap().grow(1.0).shrink())
        .child(
            Button::new("Dismiss")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut App| s.notice = None)
                .build(k)
                .key("notice-dismiss"),
        )
}

/// The main pane of a chosen thing: the notice, if any, then its parts.
fn pane(s: &App, k: &Kit, key: &str) -> El {
    let pane = col().key(key.to_owned()).w_full().h_full().min_h(0.0).padding(20.0).gap(16.0);
    match &s.notice {
        Some(notice) => pane.child(notice_line(notice, k)),
        None => pane,
    }
}

/// The line that points docker's command line at kulube's server, with the home folder written as `$HOME`: shorter,
/// and still the same folder inside the double quotes.
fn docker_host_line(socket: &Path) -> String {
    let path = socket.display().to_string();
    let home = std::env::var("HOME").ok().filter(|h| h.len() > 1);
    let path = match home.as_deref().and_then(|h| path.strip_prefix(h)).filter(|rest| rest.starts_with('/')) {
        Some(rest) => format!("$HOME{rest}"),
        None => path,
    };
    format!("export DOCKER_HOST=\"unix://{path}\"")
}

/// Commands to type in a terminal, one to a line, wrapped where they are long, with a button that copies them all.
fn command(k: &Kit, key: &str, lines: &[String]) -> El {
    let copied = lines.join("\n");
    let shown = lines.iter().fold(col().grow(1.0).shrink().min_w(0.0).gap(4.0), |shown, line| {
        shown.child(text(line.clone()).font(k.ty.mono).color(k.c.text_base).selectable(true).wrap().w_full())
    });
    row()
        .key(key.to_owned())
        .w_full()
        .gap(12.0)
        .padding(12.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .center_y()
        .child(shown)
        .child(
            Button::new("Copy")
                .variant(ButtonVariant::Neutral)
                .on_press_tx(move |_: &mut App, tx| tx.copy(copied.clone()))
                .build(k)
                .key(format!("{key}-copy")),
        )
}

fn message(k: &Kit, title: &str, words: &str) -> El {
    col()
        .key("message")
        .w_full()
        .h_full()
        .center()
        .gap(6.0)
        .padding(32.0)
        .child(text(title.to_owned()).font(k.ty.body_medium).color(k.c.text_base).align(Align::Center))
        .child(text(words.to_owned()).font(k.ty.ui).color(k.c.text_muted).wrap().max_w(440.0).align(Align::Center))
}

fn engine_down(why: &str, k: &Kit) -> El {
    message(k, "kulube's server is not reachable", why).child(
        row().pt(10.0).child(
            Button::new("Try again")
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut App| s.retry())
                .build(k)
                .key("retry"),
        ),
    )
}
