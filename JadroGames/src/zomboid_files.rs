//! Project Zomboid's two settings files. The game writes a note above every setting with its limits,
//! default and choices, and mods add theirs to the sandbox file, so what can be set is read from the
//! files themselves. Changing a value touches nothing else in them.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Switch,
    Whole,
    Number,
    Choice,
    Text,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Setting {
    /// With its group before a dot in the sandbox file, such as `ZombieLore.Speed`.
    pub key: String,
    pub kind: Kind,
    pub about: String,
    pub value: String,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub default: Option<String>,
    /// Number and name, in the game's order.
    pub choices: Vec<(String, String)>,
    #[serde(skip)]
    pub(crate) line: usize,
}

/// Takes the last `label` and what follows it off the note.
fn cut(about: &mut String, label: &str) -> Option<String> {
    let at = about.rfind(label)?;
    // "Min: 0" may also be the end of a word.
    if at > 0 && !about[..at].ends_with(char::is_whitespace) {
        return None;
    }
    let value = about[at + label.len()..].trim().to_owned();
    about.truncate(at);
    about.truncate(about.trim_end().len());
    Some(value)
}

fn describe(notes: &[String], key: String, value: String, quoted: bool, line: usize) -> Setting {
    let mut about = String::new();
    let mut choices = Vec::new();
    for note in notes {
        let choice = note
            .split_once(" = ")
            .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        match choice {
            Some((number, name)) => choices.push((number.to_owned(), name.trim().to_owned())),
            None => {
                if !about.is_empty() {
                    about.push(' ');
                }
                about.push_str(note.trim());
            }
        }
    }
    let named = cut(&mut about, "Default = ");
    let default = cut(&mut about, "Default: ");
    let max = cut(&mut about, "Max: ").and_then(|v| v.parse().ok());
    let min = cut(&mut about, "Min: ").and_then(|v| v.parse().ok());
    let default = match named {
        Some(name) => choices
            .iter()
            .find(|c| c.1 == name)
            .map(|c| c.0.clone())
            .or(Some(name)),
        None => default,
    };
    let kind = if quoted {
        Kind::Text
    } else if matches!(value.as_str(), "true" | "false") {
        Kind::Switch
    } else if !choices.is_empty() {
        Kind::Choice
    } else if value.parse::<i64>().is_ok() {
        Kind::Whole
    } else if value.parse::<f64>().is_ok() {
        Kind::Number
    } else {
        Kind::Text
    };
    Setting {
        key,
        kind,
        about,
        value,
        min,
        max,
        default,
        choices,
        line,
    }
}

/// The settings of `<name>.ini`.
pub fn server(text: &str) -> Vec<Setting> {
    let mut found = Vec::new();
    let mut notes = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if let Some(note) = line.strip_prefix('#') {
            notes.push(note.trim().to_owned());
        } else if let Some((key, value)) = line.split_once('=') {
            // A text that happens to be a number, such as a password, isn't one.
            let words = matches!(key, "Password" | "PublicName" | "ServerWelcomeMessage");
            found.push(describe(
                &notes,
                key.trim().to_owned(),
                value.to_owned(),
                words,
                number,
            ));
            notes.clear();
        } else {
            notes.clear();
        }
    }
    found
}

fn plain_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The settings of `<name>_SandboxVars.lua`, mods' groups included.
pub fn sandbox(text: &str) -> Vec<Setting> {
    let mut found = Vec::new();
    let mut notes = Vec::new();
    let mut groups: Vec<String> = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if let Some(note) = line.strip_prefix("--") {
            notes.push(note.trim().to_owned());
            continue;
        }
        if line.starts_with('}') {
            groups.pop();
        } else if let Some((key, value)) = line.split_once('=') {
            let (key, value) = (key.trim(), value.trim());
            if value == "{" {
                groups.push(key.to_owned());
            } else if plain_key(key) && !groups.is_empty() && !key.eq_ignore_ascii_case("version") {
                let value = value.strip_suffix(',').unwrap_or(value).trim_end();
                let inner = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
                let mut full = groups[1..].join(".");
                if !full.is_empty() {
                    full.push('.');
                }
                full.push_str(key);
                let words = inner.map(unquote);
                let quoted = words.is_some();
                let value = words.unwrap_or_else(|| value.to_owned());
                found.push(describe(&notes, full, value, quoted, number));
            }
        }
        notes.clear();
    }
    found
}

fn unquote(text: &str) -> String {
    let mut out = String::new();
    let mut escaped = false;
    for c in text.chars() {
        match c {
            _ if escaped => {
                out.push(if c == 'n' { '\n' } else { c });
                escaped = false;
            }
            '\\' => escaped = true,
            _ => out.push(c),
        }
    }
    out
}

impl Setting {
    /// The value as the file takes it, or what is wrong with it.
    pub(crate) fn accept(&self, value: &str) -> Result<String, String> {
        let name = &self.key;
        let limits = |number: f64| {
            let low = self.min.is_some_and(|min| number < min);
            let high = self.max.is_some_and(|max| number > max);
            match (self.min, self.max) {
                (Some(min), Some(max)) if low || high => {
                    Err(format!("“{name}” takes {min} to {max}"))
                }
                _ if low || high => Err(format!("“{name}” is out of range")),
                _ => Ok(()),
            }
        };
        let value = value.trim();
        match self.kind {
            Kind::Switch if matches!(value, "true" | "false") => Ok(value.into()),
            Kind::Switch => Err(format!("“{name}” is on or off")),
            Kind::Choice if self.choices.iter().any(|c| c.0 == value) => Ok(value.into()),
            Kind::Choice => Err(format!("Choose “{name}” from its list")),
            Kind::Whole => {
                let number: i64 = value
                    .parse()
                    .map_err(|_| format!("“{name}” takes a whole number"))?;
                limits(number as f64)?;
                Ok(number.to_string())
            }
            Kind::Number => {
                let number: f64 = value
                    .parse()
                    .ok()
                    .filter(|n: &f64| n.is_finite())
                    .ok_or_else(|| format!("“{name}” takes a number"))?;
                limits(number)?;
                // The game writes 1.0 for 1.
                Ok(format!("{number:?}"))
            }
            Kind::Text if value.len() > 4000 || value.chars().any(char::is_control) => {
                Err(format!("“{name}” takes one line of text"))
            }
            Kind::Text => Ok(value.into()),
        }
    }
}

/// The file with new values, everything else as it was. Keys it doesn't have are refused.
pub fn change<'a>(
    text: &str,
    settings: &[Setting],
    lua: bool,
    values: impl Iterator<Item = (&'a String, &'a String)>,
) -> Result<String, String> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    for (key, value) in values {
        let setting = settings
            .iter()
            .find(|s| s.key == *key)
            .ok_or_else(|| format!("The server has no setting “{key}”"))?;
        let value = setting.accept(value)?;
        let line = &mut lines[setting.line];
        let at = line.find('=').unwrap_or(line.len() - 1) + 1;
        if lua {
            let value = if setting.kind == Kind::Text {
                format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
            } else {
                value
            };
            let comma = if line.trim_end().ends_with(',') {
                ","
            } else {
                ""
            };
            *line = format!("{} {value}{comma}", &line[..at]);
        } else {
            *line = format!("{}{value}", &line[..at]);
        }
    }
    let mut text = lines.join("\n");
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INI: &str = "# Players can hurt and kill other players\nPVP=true\n\nChatStreams=s,r,a\n\n\
        # Ping limit. (Set to 0 to disable) Min: 0 Max: 100 Default: 0\nPingLimit=5\n\n\
        # Two lines.\n# WARNING: many players. Min: 1 Max: 254 Default: 32\nMaxPlayers=32\n\n\
        # Min: 10.00 Max: 150.00 Default: 70.00\nSpeedLimit=70.0\n\n# Clients must know it\nPassword=1234\n";
    const LUA: &str = "SandboxVars = {\n    VERSION = 6,\n    -- How many. Default = Normal\n    -- 1 = Insane\n    \
        -- 4 = Normal\n    Zombies = 4,\n    WorldItemRemovalList = \"Base.Hat, Base.Worm\",\n    Map = {\n        \
        AllowMiniMap = false,\n    },\n    ZombieLore = {\n        -- Min: 0.00 Max: 100.00 Default: 2.00\n        \
        ZombiesArmorFactor = 2.0,\n    },\n}\n";

    fn one<'a>(all: &'a [Setting], key: &str) -> &'a Setting {
        all.iter().find(|s| s.key == key).unwrap()
    }
    fn set(text: &str, lua: bool, key: &str, value: &str) -> Result<String, String> {
        let all = if lua { sandbox(text) } else { server(text) };
        change(
            text,
            &all,
            lua,
            [(&key.to_owned(), &value.to_owned())].into_iter(),
        )
    }

    #[test]
    fn the_games_notes_say_what_can_be_set() {
        let all = server(INI);
        assert_eq!(all.len(), 6);
        assert_eq!(one(&all, "PVP").kind, Kind::Switch);
        let ping = one(&all, "PingLimit");
        assert_eq!(ping.about, "Ping limit. (Set to 0 to disable)");
        assert_eq!((ping.min, ping.max), (Some(0.0), Some(100.0)));
        assert_eq!(ping.default.as_deref(), Some("0"));
        let players = one(&all, "MaxPlayers");
        assert_eq!(players.about, "Two lines. WARNING: many players.");
        assert_eq!(one(&all, "SpeedLimit").kind, Kind::Number);
        assert_eq!(one(&all, "Password").kind, Kind::Text);
        assert_eq!(one(&all, "ChatStreams").about, "");
    }

    #[test]
    fn the_sandbox_has_groups_and_choices() {
        let all = sandbox(LUA);
        let keys: Vec<_> = all.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "Zombies",
                "WorldItemRemovalList",
                "Map.AllowMiniMap",
                "ZombieLore.ZombiesArmorFactor"
            ]
        );
        let zombies = one(&all, "Zombies");
        assert_eq!(zombies.kind, Kind::Choice);
        assert_eq!(zombies.about, "How many.");
        assert_eq!(zombies.default.as_deref(), Some("4"));
        assert_eq!(zombies.choices[0], ("1".into(), "Insane".into()));
        assert_eq!(
            one(&all, "WorldItemRemovalList").value,
            "Base.Hat, Base.Worm"
        );
    }

    #[test]
    fn a_change_leaves_the_rest_alone() {
        assert_eq!(
            set(INI, false, "PingLimit", "50").unwrap(),
            INI.replace("PingLimit=5", "PingLimit=50")
        );
        assert_eq!(
            set(LUA, true, "ZombieLore.ZombiesArmorFactor", "3").unwrap(),
            LUA.replace("Factor = 2.0,", "Factor = 3.0,")
        );
        let text = set(LUA, true, "WorldItemRemovalList", "a\"b\\").unwrap();
        assert!(text.contains(r#"List = "a\"b\\","#), "{text}");
        assert_eq!(one(&sandbox(&text), "WorldItemRemovalList").value, "a\"b\\");
    }

    #[test]
    fn what_the_game_would_not_take_is_refused() {
        for (key, value) in [
            ("PingLimit", "101"),
            ("PingLimit", "1.5"),
            ("PVP", "yes"),
            ("SpeedLimit", "NaN"),
            ("Password", "a\nPVP=false"),
            ("Unknown", "1"),
        ] {
            assert!(set(INI, false, key, value).is_err(), "{key}={value}");
        }
        assert!(set(LUA, true, "Zombies", "2").is_err());
        assert!(set(LUA, true, "Zombies", "1").is_ok());
    }
}
