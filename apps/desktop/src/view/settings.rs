//! The settings place: the server the app talks to, the line and the context that point docker's command line at it,
//! and the size new containers get.

use super::pane;
use crate::App;
use crate::settings::{Said, SizeForm};
use rune::{El, TextEdit, col, row, text};
use rune_kit::shell::Toolbar;
use rune_kit::{Button, ButtonVariant, Kit, TextInput};

pub(super) fn page(s: &App, k: &Kit) -> (El, Toolbar) {
    let body = col()
        .key("settings-body")
        .w_full()
        .gap(28.0)
        .child(server(s, k))
        .child(docker(s, k))
        .child(new_containers(s, k));
    (pane(s, k, "settings").child(body), Toolbar::new().title("Settings"))
}

/// A part of the page: its title, a sentence on what it is for, and its controls.
fn part(k: &Kit, key: &str, title: &str, words: &str) -> El {
    col()
        .key(key.to_owned())
        .w_full()
        .gap(10.0)
        .child(text(title.to_owned()).font(k.ty.body_medium).color(k.c.text_base))
        .child(text(words.to_owned()).font(k.ty.ui).color(k.c.text_muted).wrap().max_w(620.0))
}

/// What the server last said about a change: done in the muted color, refused in the danger one.
pub(super) fn said(k: &Kit, key: &str, said: Option<&Said>) -> Option<El> {
    let (words, color) = match said? {
        Said::Done(words) => (words, k.c.text_muted),
        Said::Refused(words) => (words, k.c.danger.fg),
    };
    Some(text(words.clone()).key(key.to_owned()).font(k.ty.ui).color(color).wrap().max_w(620.0))
}

fn server(s: &App, k: &Kit) -> El {
    let version = s.settings.version.clone().unwrap_or_else(|| "…".into());
    let line = |name: &str, value: String| {
        row()
            .w_full()
            .gap(12.0)
            .child(text(name.to_owned()).font(k.ty.ui).color(k.c.text_faint).w(110.0))
            .child(text(value).font(k.ty.ui).color(k.c.text_base).selectable(true).wrap().grow(1.0).shrink())
    };
    part(k, "settings-server", "Server", "kulube's server, which this app and docker's command line talk to.")
        .child(line("Version", version))
        .child(line("Socket", s.socket.display().to_string()))
        .child(line("Data folder", crate::server::home().display().to_string()))
}

fn docker(s: &App, k: &Kit) -> El {
    let line = format!("export DOCKER_HOST=\"unix://{}\"", s.socket.display());
    let copied = line.clone();
    let code = row()
        .key("docker-host")
        .grow(1.0)
        .shrink()
        .padding(10.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .child(text(line).font(k.ty.mono).color(k.c.text_base).selectable(true).wrap().grow(1.0).shrink());
    let copy = Button::new("Copy")
        .variant(ButtonVariant::Neutral)
        .on_press_tx(move |_: &mut App, tx| tx.copy(copied.clone()))
        .build(k)
        .key("docker-host-copy");
    let label = if s.settings.making_context { "Making the context…" } else { "Make a docker context" };
    let mut make = Button::new(label).variant(ButtonVariant::Neutral).disabled(s.settings.making_context);
    if !s.settings.making_context {
        make = make.on_press(|s: &mut App| s.make_context());
    }
    let mut part = part(
        k,
        "settings-docker",
        "docker's command line",
        "docker, compose and other tools reach kulube with this line in a terminal, or through a docker context of \
         its own. The context is made only when asked for, and docker keeps using its current one.",
    )
    .child(row().w_full().gap(8.0).center_y().child(code).child(copy))
    .child(row().gap(8.0).child(make.build(k).key("make-context")));
    if let Some(words) = said(k, "context-said", s.settings.context.as_ref()) {
        part = part.child(words);
    }
    part
}

fn new_containers(s: &App, k: &Kit) -> El {
    let words = "The memory and CPUs of a container's machine when it is made without its own size: here, with docker \
                 or with compose. Containers made before keep theirs.";
    let part = part(k, "settings-new", "New containers", words);
    if s.settings.loaded && s.settings.defaults.is_none() {
        return part
            .child(text("This server does not keep a size for new containers.").font(k.ty.ui).color(k.c.text_faint));
    }
    part.child(size_form(
        k,
        "defaults",
        &s.settings.form,
        s.settings.host_cpus,
        (|s: &mut App| &mut s.settings.form.memory, |s: &mut App| &mut s.settings.form.cpus),
        |s: &mut App| s.save_defaults(),
    ))
}

/// What a size form's fields edit.
pub(super) type Edits = (fn(&mut App) -> &mut TextEdit, fn(&mut App) -> &mut TextEdit);

/// Memory and CPU fields with a Save button and the server's word below them.
pub(super) fn size_form(
    k: &Kit,
    key: &str,
    form: &SizeForm,
    host_cpus: Option<u64>,
    (memory, cpus): Edits,
    save: fn(&mut App),
) -> El {
    let field = |label: &str, name: &str, value: &TextEdit, edit: fn(&mut App) -> &mut TextEdit, width: f32| {
        let input = TextInput::new(value)
            .label(label)
            .on_edit(edit)
            .on_submit(move |s: &mut App, _| save(s))
            .width(Some(width))
            .build(k)
            .key(format!("{key}-{name}"));
        col().gap(4.0).child(text(label.to_owned()).font(k.ty.small).color(k.c.text_faint)).child(input)
    };
    let label = if form.saving { "Saving…" } else { "Save" };
    let mut button = Button::new(label).variant(ButtonVariant::Neutral).disabled(form.saving);
    if !form.saving {
        button = button.on_press(save);
    }
    let mut fields = row()
        .gap(12.0)
        .items_end()
        .child(field("Memory, MB", "memory", &form.memory, memory, 140.0))
        .child(field("CPUs", "cpus", &form.cpus, cpus, 90.0))
        .child(button.build(k).key(format!("{key}-save")));
    if let Some(most) = host_cpus {
        fields = fields.child(
            row()
                .h(32.0)
                .center_y()
                .child(text(format!("This computer has {most} CPUs.")).font(k.ty.small).color(k.c.text_faint)),
        );
    }
    let mut form_el = col().gap(8.0).child(fields);
    if let Some(words) = said(k, &format!("{key}-said"), form.said.as_ref()) {
        form_el = form_el.child(words);
    }
    form_el
}
