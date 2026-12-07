//! The containers place: the list grouped by compose project, and the chosen container's state, ports, controls and
//! followed log or shell.

use super::terminal::terminal;
use super::{fact, message, pane, tool};
use crate::App;
use crate::client::Kind;
use crate::live::Action;
use crate::model::{Container, groups};
use rune::{Color, El, GrowthSpec, ScrollSpec, col, el, row, text};
use rune_kit::shell::{SidebarRow, SidebarSection, Toolbar};
use rune_kit::{Kit, SegmentedControl};
use std::borrow::Cow;

/// A small round mark of a container's state: green while it runs, grey when it does not, amber while an action is
/// under way.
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

pub(super) fn sections(s: &App, k: &Kit) -> Vec<SidebarSection> {
    groups(&s.containers)
        .into_iter()
        .map(|group| {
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
            SidebarSection::new(title).key(key).count(group.containers.len()).rows(rows)
        })
        .collect()
}

pub(super) fn pane_and_toolbar(s: &App, k: &Kit) -> (El, Toolbar) {
    let Some(c) = s.chosen() else {
        let main = if s.containers.is_empty() {
            no_containers(s, k)
        } else {
            message(k, "No container chosen", "Choose a container in the list.")
        };
        return (main, Toolbar::new().title("Containers"));
    };
    (container(s, c, k), Toolbar::new().title(c.name.as_str()).trailing(controls(s, c, k)))
}

fn controls(s: &App, c: &Container, k: &Kit) -> El {
    let free = !s.busy.contains_key(&c.id);
    let button = |label: &str, action: Action| {
        let id = c.id.clone();
        tool(label, k, free, move |s: &mut App| s.ask(id.clone(), action))
    };
    let bar = row().gap(6.0).center_y();
    let bar = if c.running() {
        bar.child(button("Stop", Action::Stop)).child(button("Restart", Action::Restart))
    } else {
        bar.child(button("Start", Action::Start))
    };
    bar.child(button("Remove", Action::Remove))
}

fn container(s: &App, c: &Container, k: &Kit) -> El {
    let busy = s.busy.get(&c.id).map(|a| format!("{}…", a.doing()));
    let mut facts = row()
        .key("facts")
        .w_full()
        .gap(32.0)
        .child(fact(k, "State", busy.unwrap_or_else(|| c.status.clone())))
        .child(fact(k, "Image", c.image.clone()))
        .child(fact(k, "ID", c.id.chars().take(12).collect()));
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
        facts = facts.child(col().gap(2.0).child(text("Ports").font(k.ty.small).color(k.c.text_faint)).child(links));
    }
    let tabs = SegmentedControl::new(&["Logs", "Terminal"], Some(usize::from(s.show_terminal)))
        .label("Show")
        .as_tabs()
        .fit()
        .on_pick(|s: &mut App, i, tx| {
            s.show(i == 1);
            if i == 1 {
                tx.focus("terminal", false);
            }
        })
        .build(k);
    let tabs = row().key("show").child(tabs);
    let body = if s.show_terminal { terminal(s, k, c.running()) } else { log(s, k) };
    pane(s, k, "container").child(facts).child(tabs).child(body)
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

fn no_containers(s: &App, k: &Kit) -> El {
    let host = format!("DOCKER_HOST=\"unix://{}\"", s.socket.display());
    message(
        k,
        "No containers yet",
        "Run one from an image in Images, or with docker's command line or compose, pointed at kulube's server:",
    )
    .child(
        row()
            .mt(10.0)
            .padding(10.0)
            .radius(k.radius.md)
            .fill(k.c.layer_01)
            .child(text(format!("{host} docker run -d nginx")).font(k.ty.mono).color(k.c.text_base).selectable(true)),
    )
}
