//! The window's dialogs: the yes a removal waits for, pulling an image, making a volume or a network, and running a
//! container from an image.

use crate::App;
use crate::places::{Confirm, Place};
use crate::resources::short_id;
use crate::run::RunForm;
use rune::{El, TextEdit, col, row, text};
use rune_kit::{Button, ButtonVariant, Dialog, Field, Kit, Select, Switch, TextArea, TextInput};

/// The room a dialog's body keeps from its sides and bottom, as its header does.
const SIDE: f32 = 16.0;

/// A control with its name drawn above it.
fn labeled(k: &Kit, label: &str, control: El) -> El {
    Field::new().label(label).control(control).build(k)
}

/// What a dialog's button does.
type Press = fn(&mut App);

pub(super) fn all(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if let Some(what) = &s.confirm {
        confirm(s, what, k, layer);
    }
    if let Some(form) = &s.pull {
        pull(form, k, layer);
    }
    if let Some(form) = &s.new_volume {
        new(Place::Volumes, form, k, layer);
    }
    if let Some(form) = &s.new_network {
        new(Place::Networks, form, k, layer);
    }
    if let Some(form) = &s.run_form {
        run(s, form, k, layer);
    }
}

/// The dialog's last row: its error, if any, then Cancel and the button that does it.
fn buttons(k: &Kit, key: &str, error: Option<&str>, go: (&str, bool), cancel: fn(&mut App), press: fn(&mut App)) -> El {
    let (label, busy) = go;
    let mut go = Button::new(label).variant(ButtonVariant::Submit).disabled(busy);
    if !busy {
        go = go.on_press(press);
    }
    let mut bottom = col().w_full().gap(12.0);
    if let Some(error) = error {
        bottom =
            bottom.child(text(error.to_owned()).key(format!("{key}-error")).font(k.ty.ui).color(k.c.danger.fg).wrap());
    }
    bottom.child(
        row()
            .w_full()
            .gap(8.0)
            .justify_end()
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .on_press(cancel)
                    .build(k)
                    .key(format!("{key}-cancel")),
            )
            .child(go.build(k).key(format!("{key}-go"))),
    )
}

fn confirm(s: &App, what: &Confirm, k: &Kit, layer: &mut Vec<El>) {
    let named = |id: &str| s.containers.iter().find(|c| c.id == id).map_or(id.to_string(), |c| c.name.clone());
    let (title, words, go) = match what {
        Confirm::Container(id) => {
            let name = s.containers.iter().find(|c| &c.id == id).map_or(id.as_str(), |c| c.name.as_str());
            (
                format!("Remove {name}?"),
                "Its machine and its disk are deleted; named volumes stay. This cannot be undone.",
                "Remove",
            )
        }
        Confirm::Image(id) => {
            let name = s.images.iter().find(|i| &i.id == id).map_or_else(|| short_id(id), |i| i.name());
            (format!("Remove {name}?"), "The image and all its tags are deleted; it can be pulled again.", "Remove")
        }
        Confirm::Volume(name) => (
            format!("Remove {name}?"),
            "The volume's disk and all the data on it are deleted. This cannot be undone.",
            "Remove",
        ),
        Confirm::Network(name) => {
            (format!("Remove {name}?"), "The network is deleted; it can be made again.", "Remove")
        }
        Confirm::Restore(id, snapshot) => (
            format!("Put {} back to {snapshot}?", named(id)),
            "Its disk becomes the snapshot's, and what changed on it since is lost. Its volumes stay as they are.",
            "Put back",
        ),
        Confirm::Snapshot(id, snapshot) => (
            format!("Remove {snapshot} of {}?", named(id)),
            "The snapshot is deleted. The container stays as it is.",
            "Remove",
        ),
    };
    Dialog::new("remove", title)
        .open(true)
        .description(words)
        .width(420.0)
        .fit()
        .child(
            row()
                .w_full()
                .gap(8.0)
                .px(SIDE)
                .pb(SIDE)
                .justify_end()
                .child(
                    Button::new("Cancel")
                        .variant(ButtonVariant::Ghost)
                        .on_press(|s: &mut App| s.confirm = None)
                        .build(k)
                        .key("remove-cancel"),
                )
                .child(
                    Button::new(go)
                        .variant(ButtonVariant::Danger)
                        .on_press(|s: &mut App| s.confirm())
                        .build(k)
                        .key("remove-confirm"),
                ),
        )
        .on_close(|s: &mut App| s.confirm = None)
        .build(k, layer);
}

fn pull(form: &crate::places::PullForm, k: &Kit, layer: &mut Vec<El>) {
    let field = TextInput::new(&form.reference)
        .label("Image")
        .placeholder("nginx or ghcr.io/owner/app:1.0")
        .on_edit(|s: &mut App| match &mut s.pull {
            Some(form) => &mut form.reference,
            None => &mut s.spare,
        })
        .on_submit(|s: &mut App, _| s.start_pull())
        .width(None)
        .build(k)
        .key("pull-reference");
    let mut body = col().w_full().gap(12.0).px(SIDE).pb(SIDE).child(labeled(k, "Image", field));
    if let Some(progress) = form.progress.as_ref().filter(|_| form.pulling) {
        body = body.child(text(progress.clone()).key("pull-progress").font(k.ty.ui).color(k.c.text_muted).truncate());
    }
    let label = if form.pulling { "Pulling…" } else { "Pull" };
    let close = |s: &mut App| s.pull = None;
    Dialog::new("pull", "Pull an image")
        .open(true)
        .description("kulube downloads it from its registry; Docker Hub when the name says no other.")
        .width(460.0)
        .fit()
        .child(body.child(buttons(k, "pull", form.error.as_deref(), (label, form.pulling), close, |s| s.start_pull())))
        .on_close(close)
        .build(k, layer);
}

fn new(place: Place, form: &crate::places::NewForm, k: &Kit, layer: &mut Vec<El>) {
    let (key, title, words, placeholder) = match place {
        Place::Volumes => (
            "new-volume",
            "New volume",
            "A disk of its own that containers mount by name; its data stays when they are removed.",
            "Left empty, kulube names it",
        ),
        _ => ("new-network", "New network", "Containers on one network reach each other by name.", "shop"),
    };
    let edit: fn(&mut App) -> &mut TextEdit = match place {
        Place::Volumes => |s| match &mut s.new_volume {
            Some(form) => &mut form.name,
            None => &mut s.spare,
        },
        _ => |s| match &mut s.new_network {
            Some(form) => &mut form.name,
            None => &mut s.spare,
        },
    };
    let (close, go): (Press, Press) = match place {
        Place::Volumes => (|s| s.new_volume = None, |s| s.start_new(Place::Volumes)),
        _ => (|s| s.new_network = None, |s| s.start_new(Place::Networks)),
    };
    let name = TextInput::new(&form.name)
        .label("Name")
        .placeholder(placeholder)
        .on_edit(edit)
        .on_submit(move |s: &mut App, _| go(s))
        .width(None)
        .build(k)
        .key(format!("{key}-name"));
    let mut body = col().w_full().gap(12.0).px(SIDE).pb(SIDE).child(labeled(k, "Name", name));
    if place == Place::Networks {
        body = body.child(
            Switch::new(form.internal)
                .label("Only each other: its containers do not reach the internet")
                .on_toggle(|s: &mut App| {
                    if let Some(form) = &mut s.new_network {
                        form.internal = !form.internal;
                    }
                })
                .build(k)
                .key("new-network-internal"),
        );
    }
    let label = if form.sending { "Creating…" } else { "Create" };
    Dialog::new(key, title)
        .open(true)
        .description(words)
        .width(440.0)
        .fit()
        .child(body.child(buttons(k, key, form.error.as_deref(), (label, form.sending), close, go)))
        .on_close(close)
        .build(k, layer);
}

fn run(s: &App, form: &RunForm, k: &Kit, layer: &mut Vec<El>) {
    fn field(form: &mut Option<RunForm>, pick: fn(&mut RunForm) -> &mut TextEdit) -> Option<&mut TextEdit> {
        form.as_mut().map(pick)
    }
    macro_rules! edit {
        ($field:ident) => {
            |s: &mut App| match field(&mut s.run_form, |f| &mut f.$field) {
                Some(edit) => edit,
                None => &mut s.spare,
            }
        };
    }
    let line = |label: &str, key: &str, value: &TextEdit, placeholder: &str, edit: fn(&mut App) -> &mut TextEdit| {
        let input = TextInput::new(value).label(label).placeholder(placeholder).on_edit(edit).width(None);
        labeled(k, label, input.build(k).key(format!("run-{key}")))
    };
    let lines = |label: &str, key: &str, value: &TextEdit, placeholder: &str, edit: fn(&mut App) -> &mut TextEdit| {
        let area = TextArea::new(value).label(label).placeholder(placeholder).rows(2).on_edit(edit).width(None);
        labeled(k, label, area.build(k).key(format!("run-{key}")))
    };
    let mut networks: Vec<&str> = vec!["Default"];
    networks.extend(s.networks.iter().filter(|n| !n.built_in() || n.name == "none").map(|n| n.name.as_str()));
    // The network list opens above the dialog, so it is drawn after it.
    let mut popups = Vec::new();
    let network = Select::new("run-network", &networks)
        .label("Network")
        .fill()
        .current(Some(form.network.as_deref().unwrap_or("Default")))
        .open(form.network_open)
        .on_toggle(|s: &mut App| {
            if let Some(form) = &mut s.run_form {
                form.network_open = !form.network_open;
            }
        })
        .on_close(|s: &mut App| {
            if let Some(form) = &mut s.run_form {
                form.network_open = false;
            }
        })
        .on_choose(|s: &mut App, choice: &str, _| {
            if let Some(form) = &mut s.run_form {
                form.network = (choice != "Default").then(|| choice.to_string());
                form.network_open = false;
            }
        })
        .build(k, &mut popups);
    let network = labeled(k, "Network", network);
    let untrusted = Switch::new(form.untrusted())
        .label("Untrusted code")
        .description("No network and no internet, 1 GB of memory unless set below, and removed when it stops.")
        .on_toggle(|s: &mut App| {
            if let Some(form) = &mut s.run_form {
                let on = !form.untrusted();
                form.set_untrusted(on);
            }
        })
        .build(k)
        .key("run-untrusted");
    let usual_memory =
        s.settings.defaults.map_or_else(|| "kulube's default".to_string(), |(mb, _)| format!("Default, {mb}"));
    let body = col()
        .w_full()
        .gap(12.0)
        .px(SIDE)
        .pb(SIDE)
        .child(untrusted)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(line("Name", "name", &form.name, "Left empty, kulube names it", edit!(name)).grow(1.0))
                .child(line("Memory, MB", "memory", &form.memory, &usual_memory, edit!(memory)).w(160.0)),
        )
        .child(line("Command", "command", &form.command, "The image's own", edit!(command)))
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(lines("Ports", "ports", &form.ports, "8080:80", edit!(ports)).grow(1.0).w(0.0))
                .child(
                    lines("Volumes", "volumes", &form.volumes, "data:/var/lib/data", edit!(volumes)).grow(1.0).w(0.0),
                ),
        )
        .child(lines("Environment", "env", &form.env, "KEY=value", edit!(env)))
        .child(network)
        .child(
            Switch::new(!form.no_internet)
                .label("Reach the internet")
                .on_toggle(|s: &mut App| {
                    if let Some(form) = &mut s.run_form {
                        form.no_internet = !form.no_internet;
                    }
                })
                .build(k)
                .key("run-internet"),
        )
        .child(
            Switch::new(form.remove_when_stopped)
                .label("Remove the container when it stops")
                .on_toggle(|s: &mut App| {
                    if let Some(form) = &mut s.run_form {
                        form.remove_when_stopped = !form.remove_when_stopped;
                    }
                })
                .build(k)
                .key("run-remove"),
        );
    let label = if form.sending { "Starting…" } else { "Run" };
    let close = |s: &mut App| s.run_form = None;
    Dialog::new("run", format!("Run {}", form.image))
        .open(true)
        .description("A container of its own machine, made from the image and started.")
        .width(560.0)
        .fit()
        .child(body.child(buttons(k, "run", form.error.as_deref(), (label, form.sending), close, |s| s.start_run())))
        .on_close(close)
        .build(k, layer);
    layer.extend(popups);
}
