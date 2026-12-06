use serde::Deserialize;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    Create,
    Start,
    Stop,
    Restart,
    Remove,
    Inspect,
    Logs,
    Stats,
}

impl Operation {
    pub const ALL: [&'static str; 8] = [
        "create", "start", "stop", "restart", "remove", "inspect", "logs", "stats",
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Remove => "remove",
            Self::Inspect => "inspect",
            Self::Logs => "logs",
            Self::Stats => "stats",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "create" => Some(Self::Create),
            "start" => Some(Self::Start),
            "stop" => Some(Self::Stop),
            "restart" => Some(Self::Restart),
            "remove" => Some(Self::Remove),
            "inspect" => Some(Self::Inspect),
            "logs" => Some(Self::Logs),
            "stats" => Some(Self::Stats),
            _ => None,
        }
    }
}

pub fn valid_template(name: &str) -> bool {
    (1..=48).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub fn decode(action: &str) -> Option<(Operation, &str)> {
    let (operation, template) = action.strip_prefix("docker:")?.split_once(':')?;
    if !valid_template(template) {
        return None;
    }
    Some((Operation::parse(operation)?, template))
}
