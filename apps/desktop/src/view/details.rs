//! A container's settings tab: its machine's size, its networks with its address on each, its volumes, its process
//! and its environment. The size and the networks can be changed; the rest is what the container was made with.

use super::fact;
use super::settings::size_form;
use crate::App;
use crate::model::Container;
use crate::settings::Inspected;
use rune::{El, ScrollSpec, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

pub(super) fn details(s: &App, c: &Container, k: &Kit) -> El {
    let frame = col().key("details").w_full().grow(1.0).min_h(0.0);
    let Some(info) = s.details.info.as_ref().filter(|_| s.details.of.as_ref() == Some(&c.id)) else {
        return frame.center().child(text("Loading the container's settings.").font(k.ty.ui).color(k.c.text_faint));
    };
    let body = col()
        .key("details-parts")
        .w_full()
        .gap(24.0)
        .pb(12.0)
        .child(size(s, c, k))
        .child(networks(s, info, k))
        .child(volumes(info, k))
        .child(process(info, k))
        .child(environment(info, k));
    frame.child(
        col()
            .key("details-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(body),
    )
}

fn part(k: &Kit, key: &str, title: &str) -> El {
    col()
        .key(key.to_owned())
        .w_full()
        .gap(8.0)
        .child(text(title.to_owned()).font(k.ty.body_medium).color(k.c.text_base))
}

fn faint(k: &Kit, words: impl Into<String>) -> El {
    text(words.into()).font(k.ty.ui).color(k.c.text_faint).wrap()
}

fn size(s: &App, c: &Container, k: &Kit) -> El {
    let mut part = part(k, "details-size", "Size");
    if c.running() {
        part =
            part.child(faint(k, "A running machine keeps its size until it starts again: Restart applies a new one."));
    }
    part.child(size_form(
        k,
        "size",
        &s.details.form,
        s.settings.host_cpus,
        (|s: &mut App| &mut s.details.form.memory, |s: &mut App| &mut s.details.form.cpus),
        |s: &mut App| s.save_size(),
    ))
}

fn small_button(k: &Kit, label: &str, key: String, enabled: bool, press: impl Fn(&mut App) + 'static) -> El {
    let mut b = Button::new(label).variant(ButtonVariant::Neutral).control_size(ControlSize::Small).disabled(!enabled);
    if enabled {
        b = b.on_press(press);
    }
    b.build(k).key(key)
}

fn networks(s: &App, info: &Inspected, k: &Kit) -> El {
    let mut part = part(k, "details-networks", "Networks");
    let free = s.details.changing.is_none();
    if info.networks.is_empty() {
        part = part.child(faint(k, "On no network: it reaches no other container and not the internet."));
    }
    for (name, address) in &info.networks {
        let address = if address.is_empty() { "Address given at its next start".to_string() } else { address.clone() };
        let leaving = s.details.changing.as_ref() == Some(name);
        let network = name.clone();
        part = part.child(
            row()
                .key(format!("joined/{name}"))
                .w_full()
                .gap(16.0)
                .center_y()
                .child(text(name.clone()).font(k.ty.ui).color(k.c.text_base).w(180.0).truncate())
                .child(text(address).font(k.ty.ui).color(k.c.text_muted).grow(1.0).truncate())
                .child(small_button(
                    k,
                    if leaving { "Leaving…" } else { "Leave" },
                    format!("leave/{name}"),
                    free,
                    move |s| s.change_network(network.clone(), false),
                )),
        );
    }
    let others: Vec<&str> = s
        .networks
        .iter()
        .filter(|n| !n.built_in() || n.name == "bridge")
        .map(|n| n.name.as_str())
        .filter(|n| !info.networks.iter().any(|(joined, _)| joined == n))
        .collect();
    if !others.is_empty() {
        let joins = others.into_iter().fold(row().gap(8.0).flex_wrap(), |joins, name| {
            let joining = s.details.changing.as_deref() == Some(name);
            let network = name.to_string();
            joins.child(small_button(
                k,
                &if joining { format!("Joining {name}…") } else { format!("Join {name}") },
                format!("join/{name}"),
                free,
                move |s| s.change_network(network.clone(), true),
            ))
        });
        part = part.child(joins);
    }
    part
}

fn volumes(info: &Inspected, k: &Kit) -> El {
    let part = part(k, "details-volumes", "Volumes");
    if info.mounts.is_empty() {
        return part.child(faint(k, "No volumes: its files live on its own disk."));
    }
    info.mounts.iter().fold(part, |part, (source, destination)| {
        part.child(
            row()
                .w_full()
                .gap(16.0)
                .child(text(source.clone()).font(k.ty.ui).color(k.c.text_base).w(180.0).truncate())
                .child(text(destination.clone()).font(k.ty.ui).color(k.c.text_muted).grow(1.0).truncate()),
        )
    })
}

fn process(info: &Inspected, k: &Kit) -> El {
    let or_none = |words: &str, none: &str| if words.is_empty() { none.to_string() } else { words.to_string() };
    part(k, "details-process", "Process").child(
        row()
            .w_full()
            .gap(32.0)
            .child(fact(k, "Command", or_none(&info.command, "The image's own")))
            .child(fact(k, "Working folder", or_none(&info.workdir, "/")))
            .child(fact(k, "Hostname", or_none(&info.hostname, "Its id"))),
    )
}

fn environment(info: &Inspected, k: &Kit) -> El {
    let part = part(k, "details-env", "Environment");
    if info.env.is_empty() {
        return part.child(faint(k, "No variables."));
    }
    let lines = info.env.iter().fold(col().w_full().gap(2.0), |lines, line| {
        lines.child(text(line.clone()).font(k.ty.mono).color(k.c.text_base).selectable(true).w_full().wrap())
    });
    part.child(
        col().w_full().padding(12.0).radius(k.radius.md).fill(k.c.layer_01).border(1.0, k.c.border_muted).child(lines),
    )
}
