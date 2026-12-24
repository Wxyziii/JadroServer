//! Live calls to an Agent. An Agent that doesn't know them says so.

use jadro_helper::Action;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Call {
    Processes,
    ProcessSignal { pid: u32, started: u64, force: bool },
    Services,
    ServiceAction { unit: String, action: Action },
    ServiceLog { unit: String, lines: u32 },
}
