//! What Linux tells about a process, where it belongs, and which ones may be ended.

use crate::Refusal;

/// From `/proc/PID/stat`.
#[derive(Clone, Debug, PartialEq)]
pub struct Stat {
    pub name: String,
    pub state: char,
    pub parent: u32,
    /// A part of the kernel, not a program.
    pub kernel: bool,
    /// Processor time in ticks.
    pub busy: u64,
    /// Its start, in ticks after the computer's.
    pub started: u64,
    pub pages: u64,
}

impl Stat {
    pub fn parse(text: &str) -> Option<Self> {
        // The name can contain anything, also spaces and brackets.
        let (open, close) = (text.find('(')?, text.rfind(')')?);
        let name = text.get(open + 1..close)?.to_owned();
        let rest: Vec<_> = text.get(close + 1..)?.split_whitespace().collect();
        let number = |field: usize| rest.get(field - 3)?.parse::<u64>().ok();
        Some(Self {
            name,
            state: rest.first()?.chars().next()?,
            parent: number(4)?.try_into().ok()?,
            kernel: number(9)? & 0x0020_0000 != 0,
            busy: number(14)? + number(15)?,
            started: number(22)?,
            pages: rest.get(21)?.parse::<i64>().ok()?.max(0) as u64,
        })
    }
}

/// Where a process belongs, from its control group.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    /// With the container's whole ID.
    Container(String),
    Service(String),
    /// A service that a person's account runs, with the account's number.
    UserService(String, u32),
    /// Someone signed in.
    Session(u32),
    System,
}

impl Place {
    /// `text` is `/proc/PID/cgroup` of a system with one hierarchy.
    pub fn parse(text: &str) -> Self {
        let path = text
            .lines()
            .find_map(|l| l.strip_prefix("0::"))
            .unwrap_or_default();
        let parts: Vec<_> = path.split('/').filter(|p| !p.is_empty()).collect();
        let container = parts.iter().find_map(|p| {
            let id = p.strip_prefix("docker-")?.strip_suffix(".scope")?;
            (id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_owned())
        });
        if let Some(id) = container {
            return Self::Container(id);
        }
        let person = parts.iter().find_map(|p| {
            let id = p.strip_prefix("user-")?.strip_suffix(".slice")?;
            id.parse().ok()
        });
        let mut services = parts.iter().filter(|p| p.ends_with(".service"));
        match person {
            Some(id) => match services.find(|s| !s.starts_with("user@")) {
                Some(service) => Self::UserService((*service).to_owned(), id),
                None if parts.iter().any(|p| p.starts_with("session-")) => Self::Session(id),
                None => Self::System,
            },
            None => services
                .next()
                .map_or(Self::System, |s| Self::Service((*s).to_owned())),
        }
    }
}

/// Whether a process may be asked to quit. The same check runs in the Agent, to show it, and in
/// the helper, where it counts.
pub fn may_end(pid: u32, stat: &Stat, owner: u32, place: &Place) -> Result<(), Refusal> {
    let no = |why: &str| Err(Refusal::new(409, why));
    if pid <= 1 || stat.kernel {
        return no("This is part of the system");
    }
    match place {
        Place::System => no("This is part of the system"),
        Place::Service(_) => no("This belongs to a service. Use Services instead"),
        Place::UserService(name, _)
            if name.starts_with("docker") || name.starts_with("containerd") =>
        {
            no("This is Docker itself. Ending it would stop every container")
        }
        _ if owner == 0 => no("This runs as root"),
        Place::Session(_)
            if ["sshd", "sudo", "su", "login", "systemd"]
                .iter()
                .any(|n| stat.name.starts_with(n)) =>
        {
            no("This keeps someone signed in")
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = "4242 (Web (Content) x) S 17 4242 4242 0 -1 4194560 100 0 0 0 250 50 0 0 20 0 12 0 987654 1000000 2048 18446744073709551615 1 1 0";

    fn stat(name: &str, kernel: bool) -> Stat {
        Stat {
            name: name.into(),
            kernel,
            ..Stat::parse(LINE).unwrap()
        }
    }

    #[test]
    fn names_may_contain_brackets() {
        let s = Stat::parse(LINE).unwrap();
        assert_eq!(
            (s.name.as_str(), s.state, s.parent),
            ("Web (Content) x", 'S', 17)
        );
        assert_eq!(
            (s.busy, s.started, s.pages, s.kernel),
            (300, 987654, 2048, false)
        );
        assert!(Stat::parse("1 (a").is_none() && Stat::parse("").is_none());
    }

    #[test]
    fn groups_say_where_a_process_belongs() {
        let id = "d678d35245fed5d1c60e173799c5ae645e0b392adb1d27bb2ced01fb290cf493";
        let user = "0::/user.slice/user-1001.slice/user@1001.service";
        assert_eq!(
            Place::parse(&format!("{user}/user.slice/docker-{id}.scope\n")),
            Place::Container(id.into())
        );
        assert_eq!(
            Place::parse(&format!("{user}/app.slice/docker.service")),
            Place::UserService("docker.service".into(), 1001)
        );
        assert_eq!(Place::parse(&format!("{user}/init.scope")), Place::System);
        assert_eq!(
            Place::parse("0::/user.slice/user-1002.slice/session-12.scope"),
            Place::Session(1002)
        );
        assert_eq!(
            Place::parse("0::/system.slice/systemd-udevd.service/udev"),
            Place::Service("systemd-udevd.service".into())
        );
        assert_eq!(Place::parse("0::/init.scope"), Place::System);
        assert_eq!(Place::parse(""), Place::System);
    }

    #[test]
    fn what_keeps_the_server_alive_cant_be_ended() {
        let end = |pid, name: &str, kernel, owner, place: Place| {
            may_end(pid, &stat(name, kernel), owner, &place).is_ok()
        };
        let container = || Place::Container("a".into());
        assert!(end(500, "java", false, 101_000, container()));
        assert!(end(
            500,
            "python3",
            false,
            1000,
            Place::UserService("web.service".into(), 1000)
        ));
        assert!(end(500, "vim", false, 1000, Place::Session(1000)));
        assert!(!end(1, "systemd", false, 0, Place::System));
        assert!(!end(500, "kworker", true, 0, Place::System));
        assert!(!end(
            500,
            "jadro-core",
            false,
            999,
            Place::Service("jadro-core.service".into())
        ));
        assert!(!end(
            500,
            "dockerd",
            false,
            1001,
            Place::UserService("docker.service".into(), 1001)
        ));
        assert!(
            !end(500, "java", false, 0, container()),
            "root outside a rootless container"
        );
        assert!(!end(500, "sshd-session", false, 1000, Place::Session(1000)));
        assert!(!end(500, "bash", false, 0, Place::Session(0)));
    }
}
