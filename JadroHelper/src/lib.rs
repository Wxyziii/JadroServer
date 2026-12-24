//! What Jadro may do as root, and the checks around it.
//!
//! The Agent has no rights of its own. It asks `jadro-helper`, a program that runs as root, over a
//! socket only the Agent's user can open. The helper knows the operations in [`Request`] and
//! nothing else, never runs a command it is sent, and does only what a file that belongs to root
//! switches on. Some things it refuses whatever that file says.

pub mod permit;
pub mod process;
pub mod redact;
pub mod terminal;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// What the file switches on.
    Offers {},
    /// Asks a process to quit, or ends it. `started` is its start in the kernel's ticks, so that a
    /// number that was given to another process meanwhile hits nothing.
    Signal {
        pid: u32,
        started: u64,
        force: bool,
    },
    Service {
        unit: String,
        action: Action,
    },
    Log {
        unit: String,
        lines: u32,
    },
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Start,
    Stop,
    Restart,
}

impl Action {
    pub fn word(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

/// A refusal in a sentence for the person.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Refusal {
    pub status: u16,
    pub message: String,
}

impl Refusal {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

/// One line of a service's log.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Line {
    pub at: i64,
    /// `error`, `warning` or `info`.
    pub level: String,
    pub text: String,
}
