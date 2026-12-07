//! The window: containers in the sidebar, grouped by compose project; the chosen one's state, ports, controls and
//! log in the main pane.

use crate::client::Kind;
use crate::live::Action;
use crate::model::{Container, groups};
use crate::{App, Engine};
use rune::{Align, Color, Cx, El, GrowthSpec, ScrollSpec, col, el, row, text};
use rune_kit::shell::{PaneMotion, Sidebar, SidebarRow, SidebarSection, SidebarToggle, SplitView, Toolbar};
use rune_kit::{Button, ButtonVariant, ControlSize, Dialog, Kit};
use std::borrow::Cow;

pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let k = rune_theme_opencode::kit(cx.system_dark());
    let mut layer = Vec::new();
    let chosen = s.chosen();
    let main = match (&s.engine, chosen) {
        (Engine::Down(why), _) => engine_down(why, k),
        (Engine::Connecting, _) => {
            message(k, "Reaching kulube", "The app is looking for kulube's server, or starting one.")
        }
        (Engine::Up, None) if s.containers.is_empty() => no_containers(s, k),
        (Engine::Up, None) => message(k, "No container chosen", "Choose a container in the list."),
        (Engine::Up, Some(c)) => container(s, c, k),
    };
    let mut toolbar = Toolbar::new().title(chosen.map_or("kulube", |c| c.name.as_str()));
    if let Some(c) = chosen {
        toolbar = toolbar.trailing(controls(s, c, k));
    }
    if let Some(id) = &s.confirm_remove {
        let name = s.containers.iter().find(|c| &c.id == id).map_or(id.as_str(), |c| c.name.as_str());
        Dialog::new("remove", format!("Remove {name}?"))
            .open(true)
            .description("Its machine and its disk are deleted; named volumes stay. This cannot be undone.")
            .width(420.0)
            .fit()
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .justify_end()
                    .child(
                        Button::new("Cancel")
                            .variant(ButtonVariant::Ghost)
                            .on_press(|s: &mut App| s.confirm_remove = None)
                            .build(k)
                            .key("remove-cancel"),
                    )
                    .child(
                        Button::new("Remove")
                            .variant(ButtonVariant::Danger)
                            .on_press(|s: &mut App| s.confirm())
                            .build(k)
                            .key("remove-confirm"),
                    ),
            )
            .on_close(|s: &mut App| s.confirm_remove = None)
            .build(k, &mut layer);
    }
    let body = SplitView::new(main)
        .sidebar(&s.sidebar, |s: &mut App| &mut s.sidebar, sidebar(s, k))
        .toolbar(toolbar)
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(8.0)
        .toolbar_in_panel()
        .sidebar_padding(18.0, 10.0)
        .sidebar_toggle(SidebarToggle::new().size(ControlSize::Large).past_lights(16.0).edge(18.0).gap(4.0).in_header())
        .pane_motion(PaneMotion::new())
        .reduced_motion(cx.is_reduced_motion())
        .build(k);
    rune_kit::root(body, layer)
}

/// A small round mark of a container's state: green while it runs, grey when it does not.
fn state_dot(c: &Container, busy: bool, k: &Kit) -> El {
    let color = if busy {
        k.c.warning.icon
    } else if c.running() {
        k.c.success.icon
    } else {
        k.c.icon_faint
    };
    row().size(16.0, 16.0).center().child(el().size(8.0, 8.0).radius(4.0).fill(color))
}

fn sidebar(s: &App, k: &Kit) -> El {
    let mut bar = Sidebar::new().label("Containers").inset(0.0).header_padding(0.0, 12.0).row_gap(2.0);
    for group in groups(&s.containers) {
        let title = group.project.unwrap_or("Containers").to_string();
        let key = format!("group/{}", group.project.unwrap_or(""));
        let rows = group.containers.iter().map(|c| {
            let busy = s.busy.get(&c.id).copied();
            let id = c.id.clone();
            let shown = match (&c.service, group.project) {
                (Some(service), Some(_)) => service.clone(),
                _ => c.name.clone(),
            };
            SidebarRow::new(shown)
                .height(44.0)
                .avatar(state_dot(c, busy.is_some(), k))
                .subtitle(busy.map_or_else(|| c.status.clone(), |a| format!("{}…", a.doing())))
                .selected(s.selected.as_deref() == Some(c.id.as_str()))
                .on_select(move |s: &mut App, _| s.select(id.clone()))
                .build(k)
                .key(format!("row/{}", c.id))
        });
        bar = bar.section(SidebarSection::new(title).key(key).count(group.containers.len()).rows(rows));
    }
    bar.footer(engine_line(s, k)).build(k)
}

/// The sidebar's last line: whether the server answers, and where.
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

fn controls(s: &App, c: &Container, k: &Kit) -> El {
    let button = |label: &str, action: Action, variant: ButtonVariant| {
        let id = c.id.clone();
        let mut b = Button::new(label).variant(variant).control_size(ControlSize::Regular);
        if !s.busy.contains_key(&c.id) {
            b = b.on_press(move |s: &mut App| s.ask(id.clone(), action));
        }
        b.build(k).key(format!("do/{label}"))
    };
    let mut bar = row().gap(6.0).center_y();
    if c.running() {
        bar = bar.child(button("Stop", Action::Stop, ButtonVariant::Ghost)).child(button(
            "Restart",
            Action::Restart,
            ButtonVariant::Ghost,
        ));
    } else {
        bar = bar.child(button("Start", Action::Start, ButtonVariant::Ghost));
    }
    bar.child(button("Remove", Action::Remove, ButtonVariant::Ghost))
}

fn container(s: &App, c: &Container, k: &Kit) -> El {
    let label = |words: &str| text(words.to_owned()).font(k.ty.small).color(k.c.text_faint);
    let value = |words: String| text(words).font(k.ty.ui).color(k.c.text_base).truncate();
    let fact = |name: &str, words: String| col().gap(2.0).shrink().child(label(name)).child(value(words));
    let busy = s.busy.get(&c.id).map(|a| format!("{}…", a.doing()));
    let mut facts = row()
        .key("facts")
        .w_full()
        .gap(32.0)
        .child(fact("State", busy.unwrap_or_else(|| c.status.clone())))
        .child(fact("Image", c.image.clone()))
        .child(fact("ID", c.id.chars().take(12).collect()));
    if !c.ports.is_empty() {
        let links = c.ports.iter().fold(row().gap(10.0), |links, p| {
            let url = format!("http://localhost:{}", p.host);
            links.child(
                text(format!("{} → {}", p.host, p.container))
                    .font(k.ty.ui)
                    .color(k.c.text_accent)
                    .key(format!("port/{}", p.host))
                    .role("link")
                    .label(format!("Open {url}"))
                    .focusable(true)
                    .on_press_tx(move |_: &mut App, tx| {
                        let _ = tx.open_url(&url);
                    }),
            )
        });
        facts = facts.child(col().gap(2.0).child(label("Ports")).child(links));
    }
    let mut pane = col().key("container").w_full().h_full().min_h(0.0).padding(20.0).gap(16.0);
    if let Some(notice) = &s.notice {
        pane = pane.child(notice_line(notice, k));
    }
    pane.child(facts).child(log(s, k))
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

fn log(s: &App, k: &Kit) -> El {
    let frame = col()
        .key("log")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted);
    if s.logs.lines.is_empty() {
        let words = if s.logs.ended {
            "The container has said nothing."
        } else {
            "Waiting for the container to say something."
        };
        return frame.center().child(text(words).font(k.ty.ui).color(k.c.text_faint));
    }
    let (out, err, mono) = (k.c.text_base, k.c.danger.fg, k.ty.mono);
    frame.child(
        col()
            .key("log-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(12.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(col().key("log-lines").w_full().growth(GrowthSpec::default()).virtual_rows(
                s.logs.lines.len(),
                18.0,
                |s: &App, i| Cow::Owned((s.logs.dropped + i as u64).to_string()),
                move |s: &App, i| {
                    let (kind, line) = &s.logs.lines[i];
                    let color: Color = if *kind == Kind::Err { err } else { out };
                    text(line.clone()).font(mono).color(color).w_full().wrap()
                },
            )),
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

fn no_containers(s: &App, k: &Kit) -> El {
    let host = format!("DOCKER_HOST=\"unix://{}\"", s.socket.display());
    message(k, "No containers yet", "Start one with docker's command line or compose, pointed at kulube's server:")
        .child(
            row().mt(10.0).padding(10.0).radius(k.radius.md).fill(k.c.layer_01).child(
                text(format!("{host} docker run -d nginx")).font(k.ty.mono).color(k.c.text_base).selectable(true),
            ),
        )
}
