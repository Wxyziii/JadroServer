//! What runs on a machine: its processes and services.
//!
//! The Agent reads them without any rights. Ending a process, controlling a service and reading
//! its log go through `jadro-helper`, if the machine has it and its file allows it.

pub mod contract;
#[cfg(target_os = "linux")]
mod host;
mod server;

#[cfg(target_os = "linux")]
pub use host::Host;
pub use server::{Names, act_on_service, capabilities, routes, services};
