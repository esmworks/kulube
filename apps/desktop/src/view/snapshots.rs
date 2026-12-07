//! The chosen container's snapshots: copies of its disk to take, put it back to, and remove.

use crate::App;
use crate::model::Container;
use crate::places::Confirm;
use crate::resources::{ago, now};
use rune::{El, ScrollSpec, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

pub(super) fn snapshots(s: &App, c: &Container, k: &Kit) -> El {
    let shown = s.snapshots.of.as_ref() == Some(&c.id);
    let doing = s.snapshots.doing.filter(|_| shown);
    let free = doing.is_none() && s.live.is_some();
    let mut take = Button::new(doing.map_or_else(|| "Take a snapshot".to_string(), |d| format!("{d}…")))
        .variant(ButtonVariant::Outline)
        .control_size(ControlSize::Regular)
        .disabled(!free || !shown || s.snapshots.list.is_none());
    if free {
        take = take.on_press(|s: &mut App| s.take_snapshot());
    }
    let about = if c.running() {
        "A copy of the container's disk as it is now; its volumes are not in it. It can be put back once the container \
         is stopped."
    } else {
        "A copy of the container's disk as it is now; its volumes are not in it."
    };
    let head = row()
        .w_full()
        .gap(16.0)
        .center_y()
        .child(text(about).font(k.ty.ui).color(k.c.text_muted).wrap().grow(1.0).w(0.0))
        .child(take.build(k).key("snapshot-take"));
    let frame = col()
        .key("snapshots")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted);
    let list = match s.snapshots.list.as_ref().filter(|_| shown) {
        None => frame.center().child(text("Loading the snapshots…").font(k.ty.ui).color(k.c.text_faint)),
        Some(list) if list.is_empty() => {
            frame.center().child(text("No snapshots of this container yet.").font(k.ty.ui).color(k.c.text_faint))
        }
        Some(list) => {
            let today = now();
            let rows = list.iter().enumerate().fold(col().w_full().padding(6.0), |rows, (at, snapshot)| {
                let line = row()
                    .key(format!("snapshot/{}", snapshot.name))
                    .w_full()
                    .gap(8.0)
                    .px(10.0)
                    .py(8.0)
                    .center_y()
                    .child(
                        col()
                            .gap(2.0)
                            .grow(1.0)
                            .w(0.0)
                            .child(text(snapshot.name.clone()).font(k.ty.ui).color(k.c.text_base).truncate())
                            .child(
                                text(ago(today, snapshot.created)).font(k.ty.small).color(k.c.text_faint).truncate(),
                            ),
                    )
                    .child(action(k, "Put back", free && !c.running(), &c.id, &snapshot.name, Confirm::Restore))
                    .child(action(k, "Remove", free, &c.id, &snapshot.name, Confirm::Snapshot));
                let rows = if at > 0 { rows.child(rune::el().w_full().h(1.0).fill(k.c.border_muted)) } else { rows };
                rows.child(line)
            });
            frame.child(
                col()
                    .key("snapshots-scroll")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(rows),
            )
        }
    };
    col().w_full().grow(1.0).min_h(0.0).gap(12.0).child(head).child(list)
}

fn action(k: &Kit, label: &str, enabled: bool, id: &str, name: &str, ask: fn(String, String) -> Confirm) -> El {
    let mut button =
        Button::new(label).variant(ButtonVariant::Ghost).control_size(ControlSize::Regular).disabled(!enabled);
    if enabled {
        let (id, name) = (id.to_string(), name.to_string());
        button = button.on_press(move |s: &mut App| s.confirm = Some(ask(id.clone(), name.clone())));
    }
    button.build(k).key(format!("snapshot-{}/{name}", label.to_lowercase().replace(' ', "-")))
}
