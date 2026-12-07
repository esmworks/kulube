//! The window's places besides the containers (images, volumes and networks) and what a person does in them: choose
//! one, pull, create, remove, and run a container from an image.

use crate::App;
use crate::resources::{Image, Network, Volume};
use crate::run::RunForm;
use rune::TextEdit;

/// Where the window is. Settings is reached from the sidebar's foot, not with the four places at its top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Containers,
    Images,
    Volumes,
    Networks,
    Settings,
}

impl Place {
    pub const ALL: [Place; 4] = [Place::Containers, Place::Images, Place::Volumes, Place::Networks];

    pub fn title(self) -> &'static str {
        match self {
            Place::Containers => "Containers",
            Place::Images => "Images",
            Place::Volumes => "Volumes",
            Place::Networks => "Networks",
            Place::Settings => "Settings",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Place::Containers => "containers",
            Place::Images => "images",
            Place::Volumes => "volumes",
            Place::Networks => "networks",
            Place::Settings => "settings",
        }
    }
}

/// A removal that waits for a yes: what is removed, by its id or name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Confirm {
    Container(String),
    Image(String),
    Volume(String),
    Network(String),
    /// Putting container `.0` back to its snapshot `.1`.
    Restore(String, String),
    /// Removing container `.0`'s snapshot `.1`.
    Snapshot(String, String),
}

/// The pull dialog.
#[derive(Default)]
pub struct PullForm {
    pub reference: TextEdit,
    /// The server's last word on the pull while it runs.
    pub progress: Option<String>,
    pub error: Option<String>,
    pub pulling: bool,
}

/// The dialog that makes a volume or a network.
#[derive(Default)]
pub struct NewForm {
    pub name: TextEdit,
    /// For a network: whether its containers reach only each other.
    pub internal: bool,
    pub error: Option<String>,
    pub sending: bool,
}

impl App {
    pub fn go(&mut self, place: Place) {
        self.place = place;
        self.notice = None;
    }

    pub fn image(&self) -> Option<&Image> {
        self.chosen_image.as_ref().and_then(|id| self.images.iter().find(|i| &i.id == id))
    }

    pub fn volume(&self) -> Option<&Volume> {
        self.chosen_volume.as_ref().and_then(|name| self.volumes.iter().find(|v| &v.name == name))
    }

    pub fn network(&self) -> Option<&Network> {
        self.chosen_network.as_ref().and_then(|name| self.networks.iter().find(|n| &n.name == name))
    }

    pub fn set_images(&mut self, images: Vec<Image>) {
        self.images = images;
        if let Some(wanted) = &self.wanted_image {
            let latest = format!("{wanted}:latest");
            if let Some(image) = self.images.iter().find(|i| i.tags.iter().any(|t| t == wanted || *t == latest)) {
                self.chosen_image = Some(image.id.clone());
                self.wanted_image = None;
            }
        }
        if self.image().is_none() {
            self.chosen_image = self.images.first().map(|i| i.id.clone());
        }
    }

    pub fn set_volumes(&mut self, volumes: Vec<Volume>) {
        self.volumes = volumes;
        if self.volume().is_none() {
            self.chosen_volume = self.volumes.first().map(|v| v.name.clone());
        }
    }

    pub fn set_networks(&mut self, networks: Vec<Network>) {
        self.networks = networks;
        if self.network().is_none() {
            self.chosen_network = self.networks.first().map(|n| n.name.clone());
        }
    }

    /// A person asked to remove something: it waits for a yes.
    pub fn ask_removal(&mut self, what: Confirm) {
        self.confirm = Some(what);
    }

    /// The yes to the removal that waited for it.
    pub fn confirm(&mut self) {
        let Some(what) = self.confirm.take() else { return };
        let Some(live) = self.live.clone() else { return };
        self.notice = None;
        match what {
            Confirm::Container(id) => {
                // A container removed by a person is not kept on screen as one gone by itself is.
                if self.selected.as_ref() == Some(&id) {
                    self.selected = None;
                    self.departed = None;
                }
                self.run(id, crate::live::Action::Remove)
            }
            what @ (Confirm::Restore(..) | Confirm::Snapshot(..)) => self.confirm_snapshot(what),
            Confirm::Image(id) => {
                self.working.insert(format!("image/{id}"));
                live.remove("images", id);
            }
            Confirm::Volume(name) => {
                self.working.insert(format!("volume/{name}"));
                live.remove("volumes", name);
            }
            Confirm::Network(name) => {
                self.working.insert(format!("network/{name}"));
                live.remove("networks", name);
            }
        }
    }

    pub fn start_pull(&mut self) {
        let Some(form) = &mut self.pull else { return };
        let reference = form.reference.text.trim().to_string();
        if reference.is_empty() || reference.contains(char::is_whitespace) {
            form.error = Some("Name an image, as nginx or ghcr.io/owner/app:1.0".into());
            return;
        }
        let Some(live) = &self.live else { return };
        form.error = None;
        form.progress = None;
        form.pulling = true;
        live.pull(reference);
    }

    /// The pull of `reference` ended: the image is chosen, or the dialog says why it failed.
    pub fn pulled(&mut self, reference: &str, failure: Option<String>) {
        match failure {
            Some(why) => {
                if let Some(form) = &mut self.pull {
                    form.pulling = false;
                    form.error = Some(why);
                }
            }
            None => {
                self.pull = None;
                self.wanted_image = Some(reference.to_string());
            }
        }
    }

    pub fn start_new(&mut self, place: Place) {
        let form = match place {
            Place::Volumes => &mut self.new_volume,
            Place::Networks => &mut self.new_network,
            _ => return,
        };
        let Some(form) = form else { return };
        let name = form.name.text.trim().to_string();
        if !name.is_empty() && !valid_name(&name) {
            form.error = Some(format!("{name} is not a name: use letters, digits and _ . - and start with a letter"));
            return;
        }
        let Some(live) = &self.live else { return };
        form.error = None;
        form.sending = true;
        live.create(place, name, form.internal);
    }

    /// The volume or network `name` was made, or was refused for `failure`.
    pub fn made(&mut self, place: Place, name: String, failure: Option<String>) {
        let form = if place == Place::Volumes { &mut self.new_volume } else { &mut self.new_network };
        match failure {
            Some(why) => {
                if let Some(form) = form {
                    form.sending = false;
                    form.error = Some(why);
                }
            }
            None => {
                *form = None;
                if place == Place::Volumes {
                    self.chosen_volume = Some(name);
                } else {
                    self.chosen_network = Some(name);
                }
            }
        }
    }

    pub fn open_run(&mut self, image: &str) {
        self.run_form = Some(RunForm::new(image));
    }

    pub fn start_run(&mut self) {
        let Some(form) = &mut self.run_form else { return };
        match form.request() {
            Err(why) => form.error = Some(why),
            Ok(request) => {
                let Some(live) = &self.live else { return };
                form.error = None;
                form.sending = true;
                live.run(request);
            }
        }
    }

    /// The run ended: `created` is the new container, if one was made; `failure` says what went wrong. A container
    /// that was made but did not start is still shown, with the reason as a notice.
    pub fn ran(&mut self, created: Option<String>, failure: Option<String>) {
        match (created, failure) {
            (None, Some(why)) => {
                if let Some(form) = &mut self.run_form {
                    form.sending = false;
                    form.error = Some(why);
                }
            }
            (created, failure) => {
                self.run_form = None;
                self.place = Place::Containers;
                if let Some(id) = created {
                    self.select(id);
                }
                self.notice = failure;
            }
        }
    }
}

/// Docker's rule for volume and network names.
fn valid_name(name: &str) -> bool {
    name.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}
