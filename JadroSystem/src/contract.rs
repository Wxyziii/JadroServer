//! Live calls to an Agent. An Agent that doesn't know them says so.

use jadro_helper::Action;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Call {
    Processes,
    ProcessSignal {
        pid: u32,
        started: u64,
        force: bool,
    },
    Services,
    ServiceAction {
        unit: String,
        action: Action,
    },
    ServiceLog {
        unit: String,
        lines: u32,
    },
    /// Whether a terminal can be opened now, and as whom.
    TerminalState,
    /// Bytes the terminal shows come back. Each message to it starts with 0 for keys, or 1 for a
    /// new size as two big-endian numbers, as for a container's console.
    Terminal {
        rows: u16,
        cols: u16,
    },
}
