//! Unturned's files. `Config.txt` holds the settings of the game, each with a note above that says
//! what it does and its default, and without a value while the default counts. `Commands.dat` holds
//! commands the server runs at its start. Who is admin, banned or allowed is in three binary lists.

use crate::zomboid_files::{Kind, Setting};
use std::collections::BTreeMap;

/// The notes don't tell whole numbers from others, and the game ignores 1.5 for these.
const WHOLE: [&str; 58] = [
    "Server.Max_Ping_Milliseconds",
    "Server.Bad_Packet_Rate_Limit_Threshold",
    "Server.Rate_Limit_Kick_Threshold",
    "Server.Max_Clients_With_Same_IP_Address",
    "Vehicles.Decay_Time",
    "Vehicles.Max_Instances_Tiny",
    "Vehicles.Max_Instances_Small",
    "Vehicles.Max_Instances_Medium",
    "Vehicles.Max_Instances_Large",
    "Vehicles.Max_Instances_Insane",
    "Vehicles.Min_Natural_Vehicles",
    "Zombies.Min_Drops",
    "Zombies.Max_Drops",
    "Zombies.Min_Mega_Drops",
    "Zombies.Max_Mega_Drops",
    "Zombies.Min_Boss_Drops",
    "Zombies.Max_Boss_Drops",
    "Zombies.Beacon_Max_Rewards",
    "Zombies.Beacon_Max_Participants",
    "Animals.Max_Instances_Tiny",
    "Animals.Max_Instances_Small",
    "Animals.Max_Instances_Medium",
    "Animals.Max_Instances_Large",
    "Animals.Max_Instances_Insane",
    "Barricades.Decay_Time",
    "Structures.Decay_Time",
    "Players.Health_Default",
    "Players.Health_Regen_Min_Food",
    "Players.Health_Regen_Min_Water",
    "Players.Health_Regen_Ticks",
    "Players.Food_Default",
    "Players.Food_Use_Ticks",
    "Players.Food_Damage_Ticks",
    "Players.Water_Default",
    "Players.Water_Use_Ticks",
    "Players.Water_Damage_Ticks",
    "Players.Virus_Default",
    "Players.Virus_Infect",
    "Players.Virus_Use_Ticks",
    "Players.Virus_Damage_Ticks",
    "Players.Leg_Regen_Ticks",
    "Players.Bleed_Damage_Ticks",
    "Players.Bleed_Regen_Ticks",
    "Players.Lose_Skill_Levels_PvP",
    "Players.Lose_Skill_Levels_PvE",
    "Events.Arena_Min_Players",
    "Events.Arena_Compactor_Damage",
    "Events.Arena_Clear_Timer",
    "Events.Arena_Finale_Timer",
    "Events.Arena_Restart_Timer",
    "Events.Arena_Compactor_Delay_Timer",
    "Events.Arena_Compactor_Pause_Timer",
    "Gameplay.Repair_Level_Max",
    "Gameplay.Timer_Exit",
    "Gameplay.Timer_Respawn",
    "Gameplay.Timer_Home",
    "Gameplay.Timer_Leave_Group",
    "Gameplay.Max_Group_Members",
];

/// The token is a secret, two are lists, and the rest would stop the server behind Jadro's back.
const OWN: [&str; 11] = [
    "Browser.Login_Token",
    "Browser.BookmarkHost",
    "Browser.Links",
    "Server.Use_FakeIP",
    "Server.Enable_Scheduled_Shutdown",
    "Server.Scheduled_Shutdown_Time",
    "Server.Scheduled_Shutdown_Warnings",
    "Server.Enable_Update_Shutdown",
    "Server.Update_Steam_Beta_Name",
    "Server.Update_Shutdown_Warnings",
    "Server.VAC_Secure",
];

fn plain(key: &str) -> bool {
    key.starts_with(|c: char| c.is_ascii_alphabetic())
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `Default: 1`, or `Easy: 1    Normal: 2    Hard: 3`.
fn default(note: &str, mode: &str) -> Option<String> {
    if let Some(value) = note.strip_prefix("Default: ") {
        return Some(value.trim().to_owned());
    }
    if !note.starts_with("Easy: ") {
        return None;
    }
    let after = note.split_once(&format!("{mode}: "))?.1;
    after.split_whitespace().next().map(str::to_owned)
}

/// `[0 to 1]`
fn limits(about: &str) -> Option<(f64, f64)> {
    about.split('[').skip(1).find_map(|part| {
        let (low, high) = part.split_once(']')?.0.split_once(" to ")?;
        Some((low.parse().ok()?, high.parse().ok()?))
    })
}

fn unquote(value: &str) -> String {
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut out = String::new();
    let mut escaped = false;
    for c in inner.chars() {
        if c == '\\' && !escaped {
            escaped = true;
        } else {
            out.push(c);
            escaped = false;
        }
    }
    out
}

fn describe(notes: &[String], key: String, value: &str, mode: &str, line: usize) -> Setting {
    let mut about = String::new();
    let (mut standard, mut choices) = (None, Vec::new());
    for note in notes {
        if let Some(value) = default(note, mode) {
            standard = Some(value);
        } else if let Some(list) = note.strip_prefix("Options: ") {
            choices = list
                .split(',')
                .map(|c| (c.trim().to_owned(), c.trim().to_owned()))
                .collect();
        } else if !note.is_empty() && !note.starts_with('`') && !note.starts_with("Documentation:")
        {
            if !about.is_empty() {
                about.push(' ');
            }
            about.push_str(note);
        }
    }
    let switch = |v: &str| v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("false");
    let kind = match &standard {
        _ if !choices.is_empty() => Kind::Choice,
        Some(v) if switch(v) => Kind::Switch,
        Some(_) if WHOLE.contains(&key.as_str()) => Kind::Whole,
        Some(v) if v.parse::<f64>().is_ok() => Kind::Number,
        _ => Kind::Text,
    };
    let tidy = |v: String| {
        if kind == Kind::Switch {
            v.to_lowercase()
        } else {
            v
        }
    };
    let standard = standard.map(tidy);
    let value = if value.is_empty() {
        standard.clone().unwrap_or_default()
    } else {
        tidy(unquote(value))
    };
    let number = matches!(kind, Kind::Whole | Kind::Number);
    let limits = limits(&about).filter(|_| number);
    Setting {
        min: limits.map(|l| l.0).or((kind == Kind::Whole).then_some(0.0)),
        max: limits.map(|l| l.1),
        key,
        kind,
        about,
        value,
        default: standard,
        choices,
        line,
    }
}

/// What can be set in `Config.txt`, with the defaults of a mode. A key has its group before a dot.
pub fn config(text: &str, mode: &str) -> Vec<Setting> {
    let mut found = Vec::new();
    let mut notes = Vec::new();
    let (mut group, mut last, mut depth) = (String::new(), "", 0);
    for (number, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if let Some(note) = line.strip_prefix("//") {
            // Notes of the owner stay out.
            if let Some(note) = note.trim_start().strip_prefix('>') {
                notes.push(note.trim().to_owned());
            }
            continue;
        }
        match line {
            "{" | "[" => {
                depth += 1;
                if depth == 1 {
                    group = last.to_owned();
                } else if depth == 2 {
                    // The key before it held a list, which can't be set here.
                    found.pop();
                }
            }
            "}" | "]" => depth -= 1,
            _ if depth == 1 => {
                let (key, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
                let full = format!("{group}.{key}");
                if plain(key) {
                    found.push(describe(&notes, full, value.trim(), mode, number));
                }
            }
            _ => {}
        }
        last = line;
        notes.clear();
    }
    found.retain(|s: &Setting| !OWN.contains(&s.key.as_str()));
    found
}

/// The file with new values, everything else as it was. A default is no value, so that it follows
/// the mode.
pub fn change(
    text: &str,
    settings: &[Setting],
    values: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    for (key, value) in values {
        let setting = settings
            .iter()
            .find(|s| s.key == *key)
            .ok_or_else(|| format!("The server has no setting “{key}”"))?;
        let own = key.rsplit('.').next().unwrap_or(key);
        let same = |v: &str| match (&setting.default, setting.kind) {
            (Some(d), Kind::Whole | Kind::Number) => d.parse::<f64>().ok() == v.parse().ok(),
            (Some(d), _) => d == v,
            (None, _) => v.is_empty(),
        };
        let value = setting.accept(value)?;
        lines[setting.line] = if same(&value) {
            format!("\t{own}")
        } else {
            let value = match setting.kind {
                Kind::Switch if value == "true" => "True".into(),
                Kind::Switch => "False".into(),
                Kind::Number => value.strip_suffix(".0").unwrap_or(&value).to_owned(),
                Kind::Text => {
                    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
                }
                Kind::Whole | Kind::Choice => value,
            };
            format!("\t{own} {value}")
        };
    }
    Ok(lines.join("\n") + "\n")
}

/// `Commands.dat` with Jadro's commands instead of the same ones that were there. What the owner
/// added otherwise stays.
pub fn commands(text: &str, own: &[(&str, Option<String>)]) -> String {
    let managed = |line: &str| {
        let word = line.split_whitespace().next().unwrap_or_default();
        own.iter().any(|(key, _)| key.eq_ignore_ascii_case(word))
    };
    let mut lines: Vec<String> = own
        .iter()
        .filter_map(|(key, value)| {
            let line = format!("{key} {}", value.as_ref()?);
            Some(line.trim_end().to_owned())
        })
        .collect();
    let rest = text.trim_start_matches('\u{feff}').lines();
    lines.extend(rest.filter(|l| !managed(l)).map(str::to_owned));
    lines.join("\n") + "\n"
}

/// Reads the game's binary files.
struct River<'a>(&'a [u8]);

impl River<'_> {
    fn bytes(&mut self, count: usize) -> Option<&[u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }
    fn byte(&mut self) -> Option<u8> {
        self.bytes(1).map(|b| b[0])
    }
    fn short(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes(self.bytes(2)?.try_into().ok()?))
    }
    fn number(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn account(&mut self) -> Option<String> {
        let id = u64::from_le_bytes(self.bytes(8)?.try_into().ok()?);
        Some(id.to_string())
    }
    fn text(&mut self) -> Option<()> {
        let count = self.byte()?;
        self.bytes(count.into()).map(drop)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum List {
    Admins,
    Bans,
    Allowed,
}

/// The accounts in one of the server's lists, without bans that are over at `now`.
pub fn accounts(data: &[u8], list: List, now: i64) -> Vec<String> {
    let mut river = River(data);
    let mut found = Vec::new();
    let version = river.byte().unwrap_or(0);
    let count = if version > 1 { river.short() } else { None };
    for _ in 0..count.unwrap_or(0) {
        let Some(id) = entry(&mut river, list, version, now) else {
            break;
        };
        found.extend(id);
    }
    found
}

fn entry(river: &mut River, list: List, version: u8, now: i64) -> Option<Option<String>> {
    let id = river.account()?;
    let mut over = false;
    match list {
        List::Admins => drop(river.account()?),
        List::Allowed => {
            river.text()?;
            river.account()?;
        }
        List::Bans => {
            if version > 2 {
                river.number()?;
            }
            river.account()?;
            river.text()?;
            let (duration, since) = (river.number()?, river.number()?);
            over = i64::from(since) + i64::from(duration) <= now;
            if version >= 4 {
                for _ in 0..river.number()? {
                    let count = river.short()?;
                    river.bytes(count.into())?;
                }
            }
        }
    }
    Some((!over).then_some(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "\u{feff}// > Unturned\nVersion 1\n\nBrowser\n{\n\t// > Short text.\n\tDesc_Hint\n\n\t\
        // > How it earns.\n\t// > Options: None, Any\n\t// > Default: None\n\tMonetization\n\n\t// > Buttons:\n\t\
        // > ` Links\n\tLinks\n\t[\n\t\t{\n\t\t\tMessage Hi\n\t\t}\n\t]\n}\n\nZombies\n{\n\t\
        // > Percentage [0 to 1] of zombie spawns to use.\n\t// > Easy: 0.2    Normal: 0.25    Hard: 0.3\n\tSpawn_Chance\n\n\t\
        // my note\n\t// > How many.\n\t// > Default: 1\n\tMax_Drops 3\n\n\t// > Easy: False    Normal: True    Hard: True\n\tCan_Stun False\n}\n";

    fn one<'a>(all: &'a [Setting], key: &str) -> &'a Setting {
        all.iter().find(|s| s.key == key).unwrap()
    }
    fn set(values: &[(&str, &str)]) -> Result<String, String> {
        let values = values
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        change(CONFIG, &config(CONFIG, "Normal"), &values)
    }

    #[test]
    fn the_games_notes_say_what_can_be_set() {
        let all = config(CONFIG, "Hard");
        let keys: Vec<_> = all.iter().map(|s| s.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "Browser.Desc_Hint",
                "Browser.Monetization",
                "Zombies.Spawn_Chance",
                "Zombies.Max_Drops",
                "Zombies.Can_Stun"
            ]
        );
        let spawns = one(&all, "Zombies.Spawn_Chance");
        assert_eq!((spawns.kind, spawns.value.as_str()), (Kind::Number, "0.3"));
        assert_eq!((spawns.min, spawns.max), (Some(0.0), Some(1.0)));
        assert_eq!(one(&all, "Zombies.Max_Drops").kind, Kind::Whole);
        assert_eq!(one(&all, "Zombies.Max_Drops").about, "How many.");
        let stun = one(&all, "Zombies.Can_Stun");
        assert_eq!(
            (stun.value.as_str(), stun.default.as_deref()),
            ("false", Some("true"))
        );
        assert_eq!(one(&all, "Browser.Monetization").choices.len(), 2);
    }

    #[test]
    fn a_default_is_no_value() {
        let next = set(&[
            ("Zombies.Max_Drops", "1"),
            ("Zombies.Can_Stun", "true"),
            ("Zombies.Spawn_Chance", "0.5"),
            ("Browser.Desc_Hint", "Say \"hi\""),
        ])
        .unwrap();
        for line in [
            "\tMax_Drops\n",
            "\tCan_Stun\n",
            "\tSpawn_Chance 0.5\n",
            "\tDesc_Hint \"Say \\\"hi\\\"\"\n",
            "// my note\n",
        ] {
            assert!(next.contains(line), "{line}");
        }
        assert_eq!(
            one(&config(&next, "Normal"), "Browser.Desc_Hint").value,
            "Say \"hi\""
        );
        assert!(set(&[("Zombies.Spawn_Chance", "2")]).is_err());
        assert!(set(&[("Zombies.Max_Drops", "1.5")]).is_err());
        assert!(set(&[("Browser.Login_Token", "x")]).is_err());
    }

    #[test]
    fn the_owners_commands_stay() {
        let own = [
            ("Name", Some("Red".to_owned())),
            ("PvE", None),
            ("Cheats", Some(String::new())),
        ];
        assert_eq!(
            commands("// mine\nname Old\nPvE\nOwner 1\n", &own),
            "Name Red\nCheats\n// mine\nOwner 1\n"
        );
    }

    #[test]
    fn reads_who_is_on_a_list() {
        let id = 76561190000000001_u64;
        let mut bans = vec![4, 2, 0];
        for (n, duration) in [(0, 50_u32), (1, 500)] {
            bans.extend((id + n).to_le_bytes());
            bans.extend(0_u32.to_le_bytes());
            bans.extend(0_u64.to_le_bytes());
            bans.extend([3, b'b', b'a', b'd']);
            bans.extend(duration.to_le_bytes());
            bans.extend(1000_u32.to_le_bytes());
            bans.extend(1_u32.to_le_bytes());
            bans.extend([2, 0, 7, 7]);
        }
        assert_eq!(accounts(&bans, List::Bans, 1100), ["76561190000000002"]);
        let mut admins = vec![2, 1, 0];
        admins.extend(id.to_le_bytes());
        admins.extend(0_u64.to_le_bytes());
        assert_eq!(accounts(&admins, List::Admins, 0), ["76561190000000001"]);
        assert!(accounts(&[2, 9, 0, 1], List::Allowed, 0).is_empty());
        assert!(accounts(&[], List::Admins, 0).is_empty());
    }
}
