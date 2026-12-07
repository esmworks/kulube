//! The refusals a caller can act on, apart from failures: what was named does not exist, is in use or is in the wrong
//! state. The command line says them in docker's words, which programs that drive docker match on, and the Engine API
//! answers them with the status docker gives.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    NoSuchContainer(String),
    NoSuchImage(String),
    NoSuchVolume(String),
    NoSuchExec(String),
    NoSuchNetwork(String),
    /// A path in a container: the container's name and the path.
    NoSuchPath(String, String),
    InvalidName(String),
    NameInUse(String),
    /// The container's id.
    NotRunning(String),
    /// The container's name.
    StillRunning(String),
    VolumeInUse(String),
    ImageInUse {
        name: String,
        container: String,
        id: String,
    },
    Unsupported(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NoSuchContainer(name) => write!(f, "No such container: {name}"),
            Refusal::NoSuchImage(name) => write!(f, "No such image: {name}"),
            Refusal::NoSuchVolume(name) => write!(f, "get {name}: no such volume"),
            Refusal::NoSuchExec(id) => write!(f, "No such exec instance: {id}"),
            Refusal::NoSuchNetwork(name) => write!(f, "network {name} not found"),
            Refusal::NoSuchPath(container, path) => {
                write!(f, "Could not find the file {path} in container {container}")
            }
            Refusal::InvalidName(name) => write!(f, "Invalid container name ({name})"),
            Refusal::NameInUse(name) => write!(f, "Conflict. The container name \"/{name}\" is already in use."),
            Refusal::NotRunning(id) => write!(f, "container {id} is not running"),
            Refusal::StillRunning(name) => write!(
                f,
                "cannot remove container \"/{name}\": container is running: stop the container before removing or force remove"
            ),
            Refusal::VolumeInUse(name) => write!(f, "remove {name}: volume is in use"),
            Refusal::ImageInUse { name, container, id } => write!(
                f,
                "conflict: unable to remove repository reference \"{name}\" - container {container} is using its referenced image {id}"
            ),
            Refusal::Unsupported(what) => write!(f, "{what} is not supported"),
        }
    }
}

impl std::error::Error for Refusal {}

impl Refusal {
    /// The HTTP status docker's Engine API answers it with.
    pub fn status(&self) -> u16 {
        match self {
            Refusal::NoSuchContainer(_)
            | Refusal::NoSuchImage(_)
            | Refusal::NoSuchVolume(_)
            | Refusal::NoSuchExec(_)
            | Refusal::NoSuchNetwork(_)
            | Refusal::NoSuchPath(..) => 404,
            Refusal::InvalidName(_) | Refusal::Unsupported(_) => 400,
            Refusal::NameInUse(_)
            | Refusal::NotRunning(_)
            | Refusal::StillRunning(_)
            | Refusal::VolumeInUse(_)
            | Refusal::ImageInUse { .. } => 409,
        }
    }

    /// The exit code docker's command line gives for it.
    pub fn exit_code(&self) -> i32 {
        match self {
            Refusal::NameInUse(_) => 125,
            _ => 1,
        }
    }
}

/// The refusal an error carries, if it is one.
pub fn of(error: &anyhow::Error) -> Option<&Refusal> {
    error.downcast_ref::<Refusal>()
}
