//! ARK's configuration files: read and changed line by line, so comments, order and settings
//! Jadro doesn't know stay as they are.

use std::{collections::HashMap, sync::LazyLock};

use crate::ark_settings::{DINO_STORAGE, IN_MODE, IN_SERVER, STRUCTURES_PLUS};

/// One setting of the form. A mod's has its section in front: `StructuresPlus::EnableQuickClimb`.
pub struct Setting {
    pub key: &'static str,
    pub title: &'static str,
    pub group: &'static str,
    pub kind: Kind,
    pub default: &'static str,
    pub hint: &'static str,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Bool,
    Text,
    Whole(f64, f64),
    Number(f64, f64),
}

pub const FILES: [&str; 2] = jadro_containers::contract::ARK_CONFIGS;
pub const SERVER: &str = "ServerSettings";
pub const MODE: &str = "/script/shootergame.shootergamemode";
/// Passed on the command line by Jadro, so never taken from or shown in a file.
const PRIVATE: &str = "ServerAdminPassword";
/// Set by Jadro for each map, so they don't travel in a preset.
const OWN: [&str; 5] = [
    "ServerAdminPassword",
    "RCONEnabled",
    "RCONPort",
    "ActiveMods",
    "ServerPassword",
];

/// Sections beside the rules that Jadro or the game fills in; every other one is a mod's.
const NOT_MODS: [&str; 4] = [
    "SessionSettings",
    "MessageOfTheDay",
    "ScalabilityGroups",
    "ModInstaller",
];

/// Settings that belong together: the game's own or a mod's.
pub struct Area {
    pub title: &'static str,
    /// A mod's section and Workshop number.
    pub owner: Option<(&'static str, u64)>,
    pub file: usize,
    pub settings: &'static [Setting],
}
pub const AREAS: [Area; 4] = [
    Area {
        title: "Game",
        owner: None,
        file: 0,
        settings: IN_SERVER,
    },
    Area {
        title: "Game",
        owner: None,
        file: 1,
        settings: IN_MODE,
    },
    Area {
        title: "StructuresPlus",
        owner: Some(("StructuresPlus", 731_604_991)),
        file: 0,
        settings: STRUCTURES_PLUS,
    },
    Area {
        title: "Dino Storage v2",
        owner: Some(("DinoStorage2", 1_609_138_312)),
        file: 0,
        settings: DINO_STORAGE,
    },
];

/// By key in lower case: the game doesn't mind upper and lower case.
static BY_KEY: LazyLock<HashMap<String, (usize, &'static Setting)>> = LazyLock::new(|| {
    AREAS
        .iter()
        .flat_map(|a| a.settings.iter().map(move |s| (a.file, s)))
        .map(|(file, s)| (s.key.to_ascii_lowercase(), (file, s)))
        .collect()
});

/// The file (0 or 1) and entry of a setting's key.
pub fn known(key: &str) -> Option<(usize, &'static Setting)> {
    BY_KEY
        .get(&key.to_ascii_lowercase())
        .filter(|(_, s)| s.key == key)
        .copied()
}

/// The same for one file as people write it.
pub fn spelled(file: usize, key: &str) -> Option<&'static Setting> {
    BY_KEY
        .get(&key.to_ascii_lowercase())
        .filter(|(at, _)| *at == file)
        .map(|(_, s)| *s)
}

/// In front of keys from a mod's section in the second file.
const SECOND: &str = "Game.ini::";

/// The section and name a key stands for in a file.
pub fn place(file: usize, key: &str) -> (&str, &str) {
    key.strip_prefix(SECOND)
        .unwrap_or(key)
        .split_once("::")
        .unwrap_or((section(file), key))
}

/// Which file a setting belongs to: one Jadro knows, or any of a mod.
pub fn file_of(key: &str) -> Option<usize> {
    known(key).map(|k| k.0).or_else(|| {
        key.contains("::")
            .then(|| usize::from(key.starts_with(SECOND)))
    })
}

/// Whether a person may set this for a mod Jadro doesn't know.
pub fn is_mods(key: &str) -> bool {
    let (section, name) = place(0, key);
    let plain = |text: &str| {
        (1..=120).contains(&text.chars().count())
            && text.trim() == text
            && !text
                .chars()
                .any(|c| c.is_control() || matches!(c, '=' | ':'))
    };
    key.contains("::")
        && plain(section)
        && plain(name)
        && !section.contains(['[', ']'])
        && !name.starts_with([';', '#', '['])
        && belongs_to_mod(section)
}

/// One line of text as a value.
pub fn is_line(text: &str) -> bool {
    text.len() <= 20_000 && !text.chars().any(char::is_control)
}

fn belongs_to_mod(section: &str) -> bool {
    !section.is_empty()
        && !section.to_ascii_lowercase().starts_with("/script/")
        && !section.eq_ignore_ascii_case(SERVER)
        && !NOT_MODS.iter().any(|n| n.eq_ignore_ascii_case(section))
}

/// A mod's section (`[Name]`) as single settings; anything else as it is.
pub fn opened(file: usize, key: String, lines: Vec<String>) -> Vec<(String, Vec<String>)> {
    let Some(section) = header(&key) else {
        return vec![(key, lines)];
    };
    let section = AREAS
        .iter()
        .filter_map(|a| a.owner)
        .find(|o| o.0.eq_ignore_ascii_case(section))
        .map_or(section, |o| o.0);
    let front = ["", SECOND][file];
    let mut found: Vec<(String, Vec<String>)> = Vec::new();
    for (name, value) in lines.iter().filter_map(|l| pair(l)) {
        let full = format!("{front}{section}::{name}");
        match spelled(file, &full) {
            // The last one counts, and only a text can be empty on purpose.
            Some(setting) => {
                found.retain(|(k, _)| k != setting.key);
                if !value.is_empty() || setting.kind == Kind::Text {
                    found.push((setting.key.to_owned(), vec![value.to_owned()]));
                }
            }
            None => match found
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case(&full))
            {
                Some((_, values)) => values.push(value.to_owned()),
                None => found.push((full, vec![value.to_owned()])),
            },
        }
    }
    found
}

/// A key as words: `EnableQuickClimb` is "Enable Quick Climb".
pub fn words(key: &str) -> String {
    let letters: Vec<char> = key.chars().collect();
    let mut out = String::new();
    let small_b = letters.len() > 1 && letters[0] == 'b' && letters[1].is_uppercase();
    for (i, c) in letters.iter().enumerate().skip(usize::from(small_b)) {
        if matches!(c, '_' | '[' | ']') {
            out.push(' ');
            continue;
        }
        let before = i.checked_sub(1).map(|n| letters[n]);
        let after = letters.get(i + 1);
        if c.is_uppercase()
            && before.is_some_and(|b| {
                b.is_lowercase()
                    || b.is_ascii_digit()
                    || (b.is_uppercase() && after.is_some_and(|a| a.is_lowercase()))
            })
        {
            out.push(' ');
        }
        out.push(*c);
    }
    let text = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut rest = text.chars();
    rest.next()
        .map(|first| first.to_uppercase().chain(rest).collect())
        .unwrap_or_default()
}

/// What Steam's descriptions use between brackets.
const MARKUP: [&str; 24] = [
    "b",
    "i",
    "u",
    "h1",
    "h2",
    "h3",
    "h4",
    "hr",
    "url",
    "img",
    "list",
    "olist",
    "*",
    "quote",
    "code",
    "noparse",
    "table",
    "tr",
    "td",
    "th",
    "strike",
    "spoiler",
    "previewyoutube",
    "p",
];

fn without_markup(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find('[') {
        out.push_str(&rest[..at]);
        let Some(end) = rest[at..].find(']') else {
            break;
        };
        let inside = &rest[at + 1..at + end];
        let name = inside.trim_start_matches('/');
        let name = name.split(['=', ' ']).next().unwrap_or_default();
        if !MARKUP.iter().any(|m| m.eq_ignore_ascii_case(name)) {
            out.push_str(&rest[at..=at + end]);
        }
        rest = &rest[at + end + 1..];
        if rest.is_empty() {
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// A setting a mod's page names, with what the page says after the equals sign.
#[derive(Clone, Debug, PartialEq)]
pub struct Named {
    pub section: String,
    pub name: String,
    pub text: String,
}

/// The settings a mod's Workshop page names: a `[Section]` line and `Name=value` lines below it.
pub fn named(page: &str) -> Vec<Named> {
    let mut found: Vec<Named> = Vec::new();
    let mut section: Option<String> = None;
    for line in page.lines() {
        let line = without_markup(line);
        let line = line.trim();
        if let Some(name) = header(line) {
            let fine = name.chars().count() <= 60
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ' '))
                && belongs_to_mod(name);
            section = fine.then(|| name.to_owned());
            continue;
        }
        let (Some(section), Some((name, text))) = (&section, pair(line)) else {
            continue;
        };
        let fine = name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.len() <= 100
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '[' | ']'))
            && !name.eq_ignore_ascii_case("ModID");
        let known = found
            .iter()
            .any(|f| f.section.eq_ignore_ascii_case(section) && f.name.eq_ignore_ascii_case(name));
        if fine && !known && found.len() < 1000 {
            found.push(Named {
                section: section.clone(),
                name: name.to_owned(),
                text: text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(300)
                    .collect(),
            });
        }
    }
    found
}

pub fn section(file: usize) -> &'static str {
    [SERVER, MODE][file]
}

/// The value as the game writes it, or what is wrong with it.
pub fn check(setting: &Setting, value: &serde_json::Value) -> Result<String, String> {
    let text = match value {
        serde_json::Value::String(text) => text.trim().to_owned(),
        other => other.to_string(),
    };
    if setting.kind == Kind::Text {
        return if is_line(&text) {
            Ok(text)
        } else {
            Err(format!("{} takes one line of text", setting.title))
        };
    }
    if setting.kind == Kind::Bool {
        return match text.to_ascii_lowercase().as_str() {
            "true" => Ok("True".into()),
            "false" => Ok("False".into()),
            _ => Err(format!("{} is on or off", setting.title)),
        };
    }
    let (low, high, whole) = match setting.kind {
        Kind::Whole(low, high) => (low, high, true),
        Kind::Number(low, high) => (low, high, false),
        Kind::Bool | Kind::Text => unreachable!(),
    };
    let number: f64 = text
        .replace(',', ".")
        .parse()
        .map_err(|_| format!("{} takes a number", setting.title))?;
    if !(low..=high).contains(&number) || (whole && number.fract() != 0.0) {
        return Err(format!(
            "{} takes a number from {low} to {high}",
            setting.title
        ));
    }
    Ok(number.to_string())
}

/// UTF-8, or the UTF-16 the game writes once a file holds other letters.
pub fn decode(data: &[u8]) -> String {
    let wide = |little: bool| {
        let units: Vec<u16> = data[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| {
                if little {
                    u16::from_le_bytes([p[0], p[1]])
                } else {
                    u16::from_be_bytes([p[0], p[1]])
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match data {
        [0xff, 0xfe, ..] => wide(true),
        [0xfe, 0xff, ..] => wide(false),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(data).into_owned(),
    }
}

pub fn encode(text: &str) -> Vec<u8> {
    if text.is_ascii() {
        return text.as_bytes().to_vec();
    }
    let mut data = vec![0xff, 0xfe];
    data.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    data
}

pub struct Ini(Vec<String>);

impl Ini {
    pub fn parse(text: &str) -> Self {
        Self(
            text.lines()
                .map(|l| l.trim_end_matches('\r').to_owned())
                .collect(),
        )
    }

    /// Without the password Jadro gives the map.
    pub fn without_password(mut self) -> Self {
        self.0
            .retain(|line| !pair(line).is_some_and(|(key, _)| key.eq_ignore_ascii_case(PRIVATE)));
        self
    }

    /// With the version line of `GameUserSettings.ini`. The game deletes a file without it at the
    /// start and makes one with its own defaults, so a new map would lose every setting.
    pub fn with_version(mut self) -> Self {
        const SECTION: &str = "/Script/ShooterGame.ShooterGameUserSettings";
        let empty = self.0.iter().all(|line| line.trim().is_empty());
        if !empty && self.get(SECTION, "Version").is_none() {
            self.set(SECTION, "Version", &["5".into()]);
        }
        self
    }

    pub fn text(&self) -> String {
        let mut text = self.0.join("\n");
        if !text.is_empty() {
            text.push('\n');
        }
        text
    }

    /// Indexes and pairs of a section's lines.
    fn within<'a>(&'a self, section: &'a str) -> impl Iterator<Item = (usize, &'a str, &'a str)> {
        let mut inside = false;
        self.0.iter().enumerate().filter_map(move |(at, line)| {
            if let Some(name) = header(line) {
                inside = name.eq_ignore_ascii_case(section);
                return None;
            }
            inside
                .then(|| pair(line).map(|(k, v)| (at, k, v)))
                .flatten()
        })
    }

    /// The last value of every setting, by section and name in lower case.
    pub fn index(&self) -> HashMap<(String, String), String> {
        let mut section = String::new();
        let mut found = HashMap::new();
        for line in &self.0 {
            if let Some(name) = header(line) {
                section = name.to_ascii_lowercase();
            } else if let Some((key, value)) = pair(line) {
                found.insert(
                    (section.clone(), key.to_ascii_lowercase()),
                    value.to_owned(),
                );
            }
        }
        found
    }

    /// What one of the two files holds beside a map's own things, with mods' settings.
    pub fn whole(&self, file: usize) -> Vec<(String, Vec<String>)> {
        let mut found = self.portable(section(file));
        found.extend(
            self.mods()
                .into_iter()
                .flat_map(|(key, lines)| opened(file, key, lines)),
        );
        found
    }

    pub fn get(&self, section: &str, key: &str) -> Option<String> {
        self.within(section)
            .filter(|(_, k, _)| k.eq_ignore_ascii_case(key))
            .last()
            .map(|(_, _, v)| v.to_owned())
    }

    /// Every setting of a section that isn't this map's own, with repeated keys together.
    pub fn portable(&self, section: &str) -> Vec<(String, Vec<String>)> {
        let mut found: Vec<(String, Vec<String>)> = Vec::new();
        for (_, key, value) in self.within(section) {
            if OWN.iter().any(|own| own.eq_ignore_ascii_case(key)) {
                continue;
            }
            match found.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
                Some((_, values)) => values.push(value.to_owned()),
                None => found.push((key.to_owned(), vec![value.to_owned()])),
            }
        }
        found
    }

    /// The sections that belong to mods, each as `[Name]` with its lines.
    pub fn mods(&self) -> Vec<(String, Vec<String>)> {
        let mut found: Vec<(String, Vec<String>)> = Vec::new();
        let mut current = None;
        for line in &self.0 {
            if let Some(name) = header(line) {
                let theirs = belongs_to_mod(name);
                let key = format!("[{name}]");
                current = theirs.then(|| {
                    found
                        .iter()
                        .position(|(k, _)| k.eq_ignore_ascii_case(&key))
                        .unwrap_or_else(|| {
                            found.push((key, Vec::new()));
                            found.len() - 1
                        })
                });
            } else if let Some(at) = current
                && pair(line).is_some()
            {
                found[at].1.push(line.trim().to_owned());
            }
        }
        found.retain(|(_, lines)| !lines.is_empty());
        found
    }

    pub fn has(&self, section: &str) -> bool {
        self.0
            .iter()
            .any(|l| header(l).is_some_and(|n| n.eq_ignore_ascii_case(section)))
    }

    /// The settings of a section that Jadro sets itself and so doesn't take over.
    pub fn left_out(&self, section: &str) -> Vec<&'static str> {
        OWN.into_iter()
            .filter(|own| self.get(section, own).is_some())
            .collect()
    }

    /// Sets what a key stands for in this file.
    pub fn put(&mut self, file: usize, key: &str, values: &[String]) {
        let (section, name) = place(file, key);
        self.set(section, name, values);
    }

    /// Replaces every line of `key` in the section; no values removes it.
    pub fn set(&mut self, section: &str, key: &str, values: &[String]) {
        let old: Vec<usize> = self
            .within(section)
            .filter(|(_, k, _)| k.eq_ignore_ascii_case(key))
            .map(|(at, _, _)| at)
            .collect();
        for at in old.iter().rev() {
            self.0.remove(*at);
        }
        if values.is_empty() {
            return;
        }
        let at = old.first().copied().or_else(|| {
            let start = self
                .0
                .iter()
                .position(|l| header(l).is_some_and(|n| n.eq_ignore_ascii_case(section)))?;
            let end = self.0[start + 1..]
                .iter()
                .position(|l| header(l).is_some())
                .map_or(self.0.len(), |n| start + 1 + n);
            // Before the blank lines that part the sections.
            Some(
                (start + 1..end)
                    .rev()
                    .find(|i| !self.0[*i].trim().is_empty())
                    .map_or(start + 1, |i| i + 1),
            )
        });
        let at = at.unwrap_or_else(|| {
            if self.0.last().is_some_and(|l| !l.trim().is_empty()) {
                self.0.push(String::new());
            }
            self.0.push(format!("[{section}]"));
            self.0.len()
        });
        for (n, value) in values.iter().enumerate() {
            self.0.insert(at + n, format!("{key}={value}"));
        }
    }
}

fn header(line: &str) -> Option<&str> {
    line.trim().strip_prefix('[')?.strip_suffix(']')
}

fn pair(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.starts_with([';', '#', '[']) {
        return None;
    }
    line.split_once('=').map(|(k, v)| (k.trim(), v.trim()))
}

/// Ready-made presets: id, name, what it is for, and its settings. An empty value means default.
pub type Ready = (
    &'static str,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);
pub const READY: [Ready; 5] = [
    (
        "official",
        "Standard Rates",
        "The game's own rates, as a way back.",
        &[
            ("XPMultiplier", ""),
            ("HarvestAmountMultiplier", ""),
            ("TamingSpeedMultiplier", ""),
            ("MatingIntervalMultiplier", ""),
            ("EggHatchSpeedMultiplier", ""),
            ("BabyMatureSpeedMultiplier", ""),
            ("BabyCuddleIntervalMultiplier", ""),
            ("BabyFoodConsumptionSpeedMultiplier", ""),
            ("GlobalSpoilingTimeMultiplier", ""),
            ("CropGrowthSpeedMultiplier", ""),
        ],
    ),
    (
        "small-group",
        "Small Group",
        "A few friends who play in the evening: 3× harvest, 5× taming and breeding.",
        &[
            ("XPMultiplier", "2"),
            ("HarvestAmountMultiplier", "3"),
            ("TamingSpeedMultiplier", "5"),
            ("MatingIntervalMultiplier", "0.5"),
            ("EggHatchSpeedMultiplier", "5"),
            ("BabyMatureSpeedMultiplier", "5"),
            ("BabyCuddleIntervalMultiplier", "0.2"),
            ("GlobalSpoilingTimeMultiplier", "2"),
            ("CropGrowthSpeedMultiplier", "2"),
        ],
    ),
    (
        "boosted",
        "Boosted",
        "Quick progress: 5× harvest and experience, 10× taming, 20× growth.",
        &[
            ("XPMultiplier", "5"),
            ("HarvestAmountMultiplier", "5"),
            ("TamingSpeedMultiplier", "10"),
            ("MatingIntervalMultiplier", "0.1"),
            ("EggHatchSpeedMultiplier", "10"),
            ("BabyMatureSpeedMultiplier", "20"),
            ("BabyCuddleIntervalMultiplier", "0.05"),
            ("GlobalSpoilingTimeMultiplier", "3"),
            ("CropGrowthSpeedMultiplier", "5"),
        ],
    ),
    (
        "breeding",
        "Fast Breeding",
        "Only breeding: 25× hatching and 50× growth, with cuddles to match.",
        &[
            ("MatingIntervalMultiplier", "0.05"),
            ("EggHatchSpeedMultiplier", "25"),
            ("BabyMatureSpeedMultiplier", "50"),
            ("BabyCuddleIntervalMultiplier", "0.02"),
            ("BabyFoodConsumptionSpeedMultiplier", "0.5"),
        ],
    ),
    (
        "level-150",
        "Wild Creatures to Level 150",
        "Difficulty 5, as on the official servers.",
        &[
            ("DifficultyOffset", "1"),
            ("OverrideOfficialDifficulty", "5"),
        ],
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "; mine\r\n[ServerSettings]\r\nXPMultiplier=1.0\r\nServerAdminPassword=secret\r\nActiveMods=1,2\r\n\r\n[SessionSettings]\r\nSessionName=X\r\nXPMultiplier=9\r\n";

    #[test]
    fn sections_of_mods_are_found() {
        let theirs = Ini::parse(
            "[ServerSettings]\nXPMultiplier=2\n[StructuresPlus]\n; note\nA=1\nA=2\n\n[/Script/Engine.GameSession]\nMaxPlayers=70\n[SessionSettings]\nSessionName=X\n[Empty]\n[structuresplus]\nB=3\n",
        )
        .mods();
        assert_eq!(
            theirs,
            [(
                "[StructuresPlus]".to_owned(),
                vec!["A=1".to_owned(), "A=2".into(), "B=3".into()]
            )]
        );
    }

    #[test]
    fn settings_of_known_mods_stand_alone() {
        let ini = Ini::parse(
            "[ServerSettings]\nXPMultiplier=2\n[structuresplus]\nenablequickclimb=true\nElevatorSpeed=1\nElevatorSpeed=2\nOmniToolBlacklist=\nTurbineMaxPowerDistanceInFoundations=\nNewOne=5\n[Other]\nA=1\n",
        );
        let row = |key: &str, value: &str| (key.to_owned(), vec![value.to_owned()]);
        let found = ini.whole(0);
        assert_eq!(
            found,
            [
                row("XPMultiplier", "2"),
                row("StructuresPlus::EnableQuickClimb", "true"),
                row("StructuresPlus::ElevatorSpeed", "2"),
                row("StructuresPlus::OmniToolBlacklist", ""),
                row("StructuresPlus::NewOne", "5"),
                row("Other::A", "1"),
            ]
        );
        let mut other = Ini::parse("[ServerSettings]\nA=1\n");
        for (key, lines) in &found {
            other.put(0, key, lines);
        }
        assert_eq!(other.whole(0).len(), 7);
        assert!(
            other
                .text()
                .contains("[StructuresPlus]\nEnableQuickClimb=true")
        );
        other.put(0, "StructuresPlus::ElevatorSpeed", &[]);
        assert!(!other.text().contains("ElevatorSpeed"));
    }

    #[test]
    fn a_mods_page_names_its_settings() {
        let page = "[h1]Setup[/h1]\r\nA=0\r\n[quote][DeathRecovery]\r\nDelayTimer=15\r\n[*]UseOnce=true[/quote]\r\nuseonce=true breaks the stone.\r\n[url=https://x.y/?a=b]c=d[/url]\r\nScan= (in m.) default [b]5[/b]\r\nModID= 5\r\n[ServerSettings]\r\nB=1\r\n[b]\r\nC=1";
        let row = |name: &str, text: &str| Named {
            section: "DeathRecovery".into(),
            name: name.into(),
            text: text.into(),
        };
        assert_eq!(
            named(page),
            [
                row("DelayTimer", "15"),
                row("UseOnce", "true"),
                row("c", "d"),
                row("Scan", "(in m.) default 5")
            ]
        );
        assert!(named("no settings [b]here[/b] = 1").is_empty());
    }

    #[test]
    fn any_mod_can_have_settings() {
        assert!(is_mods("AutoEngrams::ForceUnlock") && is_mods("Game.ini::X::Y[0]"));
        for bad in [
            "ForceUnlock",
            "ServerSettings::ServerAdminPassword",
            "/Script/A.B::C",
            "A]\n[B::C",
            "A::B=C",
            "::B",
            "A::",
            "SessionSettings::SessionName",
            "A::;B",
        ] {
            assert!(!is_mods(bad), "{bad}");
        }
        assert_eq!(
            (file_of("A::B"), file_of("Game.ini::A::B"), file_of("Mine")),
            (Some(0), Some(1), None)
        );
        assert_eq!(place(1, "Game.ini::A::B"), ("A", "B"));
        let second = Ini::parse("[M]\nX=1\nX=2\n").whole(1);
        assert_eq!(
            second,
            [(
                "Game.ini::M::X".to_owned(),
                vec!["1".to_owned(), "2".into()]
            )]
        );
        assert_eq!(words("bUseHTTPServer_Now[2]"), "Use HTTP Server Now 2");
        assert_eq!(words("useGlobalTimer"), "Use Global Timer");
    }

    #[test]
    fn every_setting_is_listed_once() {
        let all: usize = AREAS.iter().map(|a| a.settings.len()).sum();
        assert_eq!(BY_KEY.len(), all);
        for area in &AREAS {
            for s in area.settings {
                let (section, name) = place(area.file, s.key);
                assert_eq!(
                    section,
                    area.owner.map_or(self::section(area.file), |o| o.0)
                );
                assert!(s.key.ends_with(name) && !s.title.is_empty());
                assert!(
                    s.default.is_empty() || check(s, &s.default.into()).is_ok(),
                    "{}",
                    s.key
                );
            }
        }
    }

    #[test]
    fn changes_only_what_is_asked() {
        let mut ini = Ini::parse(TEXT).without_password();
        assert!(!ini.text().contains("secret"));
        assert_eq!(
            ini.get("serversettings", "xpmultiplier").as_deref(),
            Some("1.0")
        );
        ini.set(SERVER, "XPMultiplier", &["3".into()]);
        ini.set(SERVER, "TamingSpeedMultiplier", &["5".into()]);
        ini.set(
            MODE,
            "OverrideNamedEngramEntries",
            &["(a)".into(), "(b)".into()],
        );
        assert_eq!(
            ini.text(),
            "; mine\n[ServerSettings]\nXPMultiplier=3\nActiveMods=1,2\nTamingSpeedMultiplier=5\n\n[SessionSettings]\nSessionName=X\nXPMultiplier=9\n\n[/script/shootergame.shootergamemode]\nOverrideNamedEngramEntries=(a)\nOverrideNamedEngramEntries=(b)\n"
        );
        assert_eq!(
            ini.portable(MODE),
            [(
                "OverrideNamedEngramEntries".to_owned(),
                vec!["(a)".to_owned(), "(b)".to_owned()]
            )]
        );
        assert_eq!(ini.portable(SERVER).len(), 2);
        ini.set(SERVER, "XPMultiplier", &[]);
        assert_eq!(ini.get(SERVER, "XPMultiplier"), None);
    }

    #[test]
    fn starts_an_empty_file() {
        let mut ini = Ini::parse("");
        ini.set(MODE, "EggHatchSpeedMultiplier", &["10".into()]);
        assert_eq!(
            ini.text(),
            format!("[{MODE}]\nEggHatchSpeedMultiplier=10\n")
        );
    }

    #[test]
    fn values_are_checked() {
        let of = |key: &str, value: serde_json::Value| check(known(key).unwrap().1, &value);
        assert_eq!(of("XPMultiplier", "2,5".into()).unwrap(), "2.5");
        assert_eq!(of("XPMultiplier", 0.001.into()).unwrap(), "0.001");
        assert_eq!(of("ServerPVE", true.into()).unwrap(), "True");
        assert!(of("ServerPVE", "maybe".into()).is_err());
        assert!(of("XPMultiplier", "NaN".into()).is_err());
        assert!(of("XPMultiplier", "1\nEvil=1".into()).is_err());
        assert!(of("DifficultyOffset", 2.into()).is_err());
        assert!(of("MaxTamedDinos", 1.5.into()).is_err());
    }

    #[test]
    fn ready_presets_use_known_settings() {
        for (_, name, _, values) in READY {
            for (key, value) in values {
                let (_, setting) = known(key).unwrap_or_else(|| panic!("{name}: {key}"));
                assert!(
                    value.is_empty() || check(setting, &(*value).into()).is_ok(),
                    "{name}: {key}"
                );
            }
        }
    }

    #[test]
    fn a_first_settings_file_has_the_line_the_game_looks_for() {
        let line = "[/Script/ShooterGame.ShooterGameUserSettings]\nVersion=5\n";
        let made = Ini::parse("[ServerSettings]\nHarvestAmountMultiplier=4\n").with_version();
        assert!(made.text().ends_with(line));
        assert_eq!(
            made.get("ServerSettings", "HarvestAmountMultiplier")
                .as_deref(),
            Some("4")
        );
        // Once there, it is the game's.
        let once = made.text();
        assert_eq!(Ini::parse(&once).with_version().text(), once);
        let theirs = line.replace('5', "6");
        assert_eq!(Ini::parse(&theirs).with_version().text(), theirs);
        assert_eq!(Ini::parse("").with_version().text(), "");
    }

    #[test]
    fn other_letters_survive() {
        assert_eq!(decode(&encode("Name=Łódź")), "Name=Łódź");
        assert_eq!(encode("Name=x"), b"Name=x");
    }
}
