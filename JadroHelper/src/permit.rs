//! The file that says what is allowed, such as `/etc/jadro/helper.conf`:
//!
//! ```text
//! allow processes
//! allow service smbd.service
//! allow log jadro-core.service
//! ```

use crate::Refusal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Permit {
    /// Processes may be asked to quit or be ended.
    pub processes: bool,
    /// Services that may be started, stopped and restarted.
    pub services: BTreeSet<String>,
    /// Services whose log may be read; it may be for those above too.
    pub logs: BTreeSet<String>,
}

pub fn valid_unit(name: &str) -> bool {
    (9..=128).contains(&name.len())
        && name.ends_with(".service")
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@' | b':'))
}

/// Without these nobody reaches the server anymore, or they would end Jadro in the middle of it.
pub fn protected(unit: &str) -> bool {
    const NAMES: &[&str] = &[
        "NetworkManager",
        "containerd",
        "dbus",
        "docker",
        "getty@",
        "jadro-agent",
        "jadro-core",
        "jadro-helper",
        "jadro-lan",
        "jadro-shell",
        "jadro-tailnet",
        "netplan-",
        "networkd-dispatcher",
        "polkit",
        "serial-getty@",
        "ssh",
        "systemd-",
        "tailscaled",
        "user-runtime-dir@",
        "user@",
        "wpa_supplicant",
    ];
    NAMES.iter().any(|name| unit.starts_with(name))
}

impl Permit {
    /// Anything that isn't understood makes the whole file count for nothing.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut permit = Self::default();
        for (number, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default();
            let words: Vec<_> = line.split_whitespace().collect();
            let wrong = |why: &str| Err(format!("line {}: {why}", number + 1));
            match words[..] {
                [] => {}
                ["allow", "processes"] => permit.processes = true,
                ["allow", "service", unit] if !valid_unit(unit) => {
                    return wrong("this isn't a service's name, such as smbd.service");
                }
                ["allow", "service", unit] if protected(unit) => {
                    return wrong("Jadro never controls this service");
                }
                ["allow", "service", unit] => {
                    permit.services.insert(unit.to_owned());
                }
                ["allow", "log", unit] if valid_unit(unit) => {
                    permit.logs.insert(unit.to_owned());
                }
                _ => return wrong("not understood"),
            }
        }
        permit.logs.extend(permit.services.iter().cloned());
        Ok(permit)
    }

    pub fn service(&self, unit: &str) -> Result<(), Refusal> {
        // Checked again, so that no other way to a permit can go past it.
        if valid_unit(unit) && !protected(unit) && self.services.contains(unit) {
            Ok(())
        } else {
            Err(Refusal::new(403, "Jadro may not control this service"))
        }
    }

    pub fn log(&self, unit: &str) -> Result<(), Refusal> {
        if valid_unit(unit) && self.logs.contains(unit) {
            Ok(())
        } else {
            Err(Refusal::new(403, "Jadro may not read this service's log"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_written_down_is_allowed() {
        let text =
            "# Samba\nallow service smbd.service # restarts\n\nallow log jadro-core.service\n";
        let p = Permit::parse(text).unwrap();
        assert!(!p.processes);
        assert!(p.service("smbd.service").is_ok() && p.log("smbd.service").is_ok());
        assert!(p.log("jadro-core.service").is_ok() && p.service("jadro-core.service").is_err());
        assert!(p.service("nginx.service").is_err() && p.log("nginx.service").is_err());
        assert_eq!(Permit::parse("").unwrap(), Permit::default());
        assert!(Permit::parse("allow processes").unwrap().processes);
    }

    #[test]
    fn a_file_with_a_mistake_allows_nothing() {
        for bad in [
            "allow everything",
            "allow service",
            "allow service smbd",
            "allow service --now.service",
            "allow service a.service b.service",
            "allow service ssh.service",
            "allow service jadro-core.service",
            "allow service docker.service",
            "allow service systemd-journald.service",
            "allow service user@1000.service",
            "allow log ../../etc/shadow.service",
            "deny processes",
        ] {
            assert!(
                Permit::parse(&format!("allow processes\n{bad}")).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn protected_services_are_refused_however_they_got_in() {
        let mut p = Permit::default();
        p.services.insert("ssh.service".into());
        assert!(p.service("ssh.service").is_err());
    }
}
