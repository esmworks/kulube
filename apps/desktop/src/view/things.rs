//! The images, volumes and networks places: each one's list, and the chosen one's facts, the containers that use it,
//! and its controls (pull, run, create, remove). Something in use cannot be removed: the pane says which containers
//! hold it.

use super::{fact, message, pane, tool};
use crate::App;
use crate::model::Container;
use crate::places::{Confirm, NewForm, Place, PullForm};
use crate::resources::{ago, now, short_id, size};
use rune::{El, col, row, text};
use rune_kit::shell::{SidebarRow, SidebarSection, Toolbar};
use rune_kit::{Button, ButtonVariant, Kit};

fn section(title: &str, key: &str, rows: Vec<El>) -> Vec<SidebarSection> {
    if rows.is_empty() {
        return Vec::new();
    }
    vec![SidebarSection::new(title).key(key).count(rows.len()).rows(rows)]
}

pub(super) fn image_rows(s: &App, k: &Kit) -> Vec<SidebarSection> {
    let now = now();
    let rows = s.images.iter().map(|image| {
        let id = image.id.clone();
        let working = s.working.contains(&format!("image/{}", image.id));
        let words = if working {
            "Removing…".to_string()
        } else {
            [size(image.size), ago(now, image.created)]
                .into_iter()
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        };
        SidebarRow::new(image.name())
            .height(44.0)
            .subtitle(words)
            .selected(s.chosen_image.as_deref() == Some(image.id.as_str()))
            .on_select(move |s: &mut App, _| s.chosen_image = Some(id.clone()))
            .build(k)
            .key(format!("image/{}", image.id))
    });
    section("Images", "images", rows.collect())
}

pub(super) fn volume_rows(s: &App, k: &Kit) -> Vec<SidebarSection> {
    let rows = s.volumes.iter().map(|volume| {
        let name = volume.name.clone();
        let users = volume.users(&s.containers).len();
        let words = if s.working.contains(&format!("volume/{}", volume.name)) {
            "Removing…".to_string()
        } else {
            used_by_count(users)
        };
        SidebarRow::new(volume.name.clone())
            .height(44.0)
            .subtitle(words)
            .selected(s.chosen_volume.as_deref() == Some(volume.name.as_str()))
            .on_select(move |s: &mut App, _| s.chosen_volume = Some(name.clone()))
            .build(k)
            .key(format!("volume/{}", volume.name))
    });
    section("Volumes", "volumes", rows.collect())
}

pub(super) fn network_rows(s: &App, k: &Kit) -> Vec<SidebarSection> {
    let rows = s.networks.iter().map(|network| {
        let name = network.name.clone();
        let words = if s.working.contains(&format!("network/{}", network.name)) {
            "Removing…".to_string()
        } else if network.built_in() {
            "Docker's own".to_string()
        } else {
            used_by_count(network.users(&s.containers).len())
        };
        SidebarRow::new(network.name.clone())
            .height(44.0)
            .subtitle(words)
            .selected(s.chosen_network.as_deref() == Some(network.name.as_str()))
            .on_select(move |s: &mut App, _| s.chosen_network = Some(name.clone()))
            .build(k)
            .key(format!("network/{}", network.name))
    });
    section("Networks", "networks", rows.collect())
}

fn used_by_count(n: usize) -> String {
    match n {
        0 => "Not used".to_string(),
        1 => "Used by 1 container".to_string(),
        n => format!("Used by {n} containers"),
    }
}

/// The containers that use something, each a link to it in the containers place.
fn users(k: &Kit, users: &[&Container], none: &str) -> El {
    let title = text("Used by").font(k.ty.small).color(k.c.text_faint);
    let mut list = col().key("users").gap(6.0).child(title);
    if users.is_empty() {
        return list.child(text(none.to_owned()).font(k.ty.ui).color(k.c.text_muted));
    }
    for c in users {
        let id = c.id.clone();
        list = list.child(
            text(c.name.clone())
                .font(k.ty.ui)
                .color(k.c.text_accent)
                .key(format!("user/{}", c.id))
                .role("link")
                .label(format!("Show {}", c.name))
                .focusable(true)
                .on_press(move |s: &mut App| {
                    s.go(Place::Containers);
                    s.select(id.clone());
                }),
        );
    }
    list
}

fn facts(k: &Kit, facts: Vec<(&str, String)>) -> El {
    facts.into_iter().fold(row().key("facts").w_full().gap(32.0), |row, (name, words)| row.child(fact(k, name, words)))
}

/// A line under the facts that says why something cannot be removed.
fn held(k: &Kit, words: String) -> El {
    text(words).key("held").font(k.ty.ui).color(k.c.text_muted).wrap()
}

fn empty(k: &Kit, title: &str, words: &str, button: &str, press: impl Fn(&mut App) + 'static) -> El {
    message(k, title, words).child(row().pt(10.0).child(
        Button::new(button).variant(ButtonVariant::Neutral).on_press(press).build(k).key(format!("empty/{button}")),
    ))
}

fn open_pull(s: &mut App) {
    s.pull = Some(PullForm::default());
}

pub(super) fn images(s: &App, k: &Kit) -> (El, Toolbar) {
    let pull = tool("Pull", k, true, open_pull);
    let Some(image) = s.image() else {
        let main = if s.images.is_empty() {
            empty(
                k,
                "No images yet",
                "Pull one from a registry, as nginx or ghcr.io/owner/app:1.0.",
                "Pull an image",
                open_pull,
            )
        } else {
            message(k, "No image chosen", "Choose an image in the list.")
        };
        return (main, Toolbar::new().title("Images").trailing(pull));
    };
    let used = image.users(&s.containers);
    let working = s.working.contains(&format!("image/{}", image.id));
    let (id, name) = (image.id.clone(), image.name());
    let controls = row()
        .gap(6.0)
        .center_y()
        .child(pull)
        .child(tool("Run", k, !working, move |s: &mut App| s.open_run(&name)))
        .child(tool("Remove", k, used.is_empty() && !working, move |s: &mut App| {
            s.ask_removal(Confirm::Image(id.clone()))
        }));
    let tags = if image.tags.is_empty() { "None".to_string() } else { image.tags.join(", ") };
    let mut main = pane(s, k, "image").child(facts(
        k,
        vec![
            ("Tags", tags),
            ("ID", short_id(&image.id)),
            ("Size", size(image.size)),
            ("Created", ago(now(), image.created)),
        ],
    ));
    if !used.is_empty() {
        main = main.child(held(k, "Containers made from it use it: remove them before the image.".into()));
    }
    let main = main.child(users(k, &used, "No container was made from it."));
    (main, Toolbar::new().title(image.name()).trailing(controls))
}

fn open_new_volume(s: &mut App) {
    s.new_volume = Some(NewForm::default());
}

pub(super) fn volumes(s: &App, k: &Kit) -> (El, Toolbar) {
    let new = tool("New volume", k, true, open_new_volume);
    let Some(volume) = s.volume() else {
        let main = if s.volumes.is_empty() {
            empty(
                k,
                "No volumes yet",
                "A volume is a disk of its own that keeps its data when the containers using it are removed.",
                "New volume",
                open_new_volume,
            )
        } else {
            message(k, "No volume chosen", "Choose a volume in the list.")
        };
        return (main, Toolbar::new().title("Volumes").trailing(new));
    };
    let used = volume.users(&s.containers);
    let working = s.working.contains(&format!("volume/{}", volume.name));
    let name = volume.name.clone();
    let controls = row().gap(6.0).center_y().child(new).child(tool(
        "Remove",
        k,
        used.is_empty() && !working,
        move |s: &mut App| s.ask_removal(Confirm::Volume(name.clone())),
    ));
    let mut list = vec![("Name", volume.name.clone())];
    if let Some(project) = &volume.project {
        list.push(("Compose project", project.clone()));
    }
    if !volume.created.is_empty() {
        list.push(("Created", volume.created.replace('T', " ").trim_end_matches('Z').to_string()));
    }
    let mut main = pane(s, k, "volume").child(facts(k, list));
    if !used.is_empty() {
        main = main.child(held(k, "Containers mount it: remove them before the volume.".into()));
    }
    let main = main.child(users(k, &used, "No container mounts it."));
    (main, Toolbar::new().title(volume.name.as_str()).trailing(controls))
}

fn open_new_network(s: &mut App) {
    s.new_network = Some(NewForm::default());
}

pub(super) fn networks(s: &App, k: &Kit) -> (El, Toolbar) {
    let new = tool("New network", k, true, open_new_network);
    let Some(network) = s.network() else {
        return (
            message(k, "No network chosen", "Choose a network in the list."),
            Toolbar::new().title("Networks").trailing(new),
        );
    };
    let used = network.users(&s.containers);
    let working = s.working.contains(&format!("network/{}", network.name));
    let mut controls = row().gap(6.0).center_y().child(new);
    if !network.built_in() {
        let name = network.name.clone();
        controls = controls.child(tool("Remove", k, used.is_empty() && !working, move |s: &mut App| {
            s.ask_removal(Confirm::Network(name.clone()))
        }));
    }
    let reach = if network.internal { "Only each other" } else { "Each other and the internet" };
    let mut list =
        vec![("Name", network.name.clone()), ("ID", short_id(&network.id)), ("Containers reach", reach.into())];
    if let Some(project) = &network.project {
        list.push(("Compose project", project.clone()));
    }
    let mut main = pane(s, k, "network").child(facts(k, list));
    if network.built_in() {
        main = main.child(held(k, "Docker always has this network; it cannot be removed.".into()));
    } else if !used.is_empty() {
        main = main.child(held(k, "Containers are on it: remove them before the network.".into()));
    }
    let main = main.child(users(k, &used, "No container is on it."));
    (main, Toolbar::new().title(network.name.as_str()).trailing(controls))
}
