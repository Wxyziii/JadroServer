//! ARK's configuration files: read and changed line by line, so comments, order and settings
//! Jadro doesn't know stay as they are.

/// The settings Jadro offers in a form. Everything else is reachable in the text editor.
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

const RATE: Kind = Kind::Number(0.0, 100_000.0);

macro_rules! settings {
    ($($group:literal { $($key:literal, $title:literal, $kind:expr, $default:literal, $hint:literal;)* })*) => {
        &[$($(Setting { key: $key, title: $title, group: $group, kind: $kind, default: $default, hint: $hint },)*)*]
    };
}

/// In `GameUserSettings.ini`, section `[ServerSettings]`.
pub const IN_SERVER: &[Setting] = settings! {
    "Rules" {
        "ServerPVE", "PvE", Kind::Bool, "False", "Players can't hurt each other.";
        "ServerHardcore", "Hardcore", Kind::Bool, "False", "A dead character starts again at level 1.";
        "ServerCrosshair", "Crosshair", Kind::Bool, "True", "";
        "AllowThirdPersonPlayer", "Third-Person View", Kind::Bool, "True", "";
        "ShowMapPlayerLocation", "Show Position on Map", Kind::Bool, "True", "";
        "AllowFlyerCarryPvE", "Flyers Carry Wild Creatures in PvE", Kind::Bool, "False", "";
        "DisableStructureDecayPvE", "No Structure Decay in PvE", Kind::Bool, "False", "";
        "DifficultyOffset", "Difficulty", Kind::Number(0.0, 1.0), "1.0", "From 0 to 1.";
        "OverrideOfficialDifficulty", "Highest Difficulty", Kind::Number(0.0, 100.0), "0.0", "5 gives wild creatures up to level 150. 0 leaves it to the map.";
    }
    "Rates" {
        "XPMultiplier", "Experience", RATE, "1.0", "";
        "HarvestAmountMultiplier", "Harvest Amount", RATE, "1.0", "";
        "HarvestHealthMultiplier", "Harvest Health", RATE, "1.0", "How long a resource lasts.";
        "TamingSpeedMultiplier", "Taming Speed", RATE, "1.0", "";
        "ResourcesRespawnPeriodMultiplier", "Resource Respawn Time", RATE, "1.0", "Lower is faster.";
        "ItemStackSizeMultiplier", "Stack Size", RATE, "1.0", "";
    }
    "Day and Night" {
        "DayCycleSpeedScale", "Day Cycle Speed", RATE, "1.0", "";
        "DayTimeSpeedScale", "Daytime Speed", RATE, "1.0", "Lower makes days longer.";
        "NightTimeSpeedScale", "Night Speed", RATE, "1.0", "Higher makes nights shorter.";
    }
    "Players" {
        "PlayerDamageMultiplier", "Damage", RATE, "1.0", "";
        "PlayerResistanceMultiplier", "Damage Taken", RATE, "1.0", "Lower is tougher.";
        "PlayerCharacterFoodDrainMultiplier", "Food Drain", RATE, "1.0", "";
        "PlayerCharacterWaterDrainMultiplier", "Water Drain", RATE, "1.0", "";
        "PlayerCharacterStaminaDrainMultiplier", "Stamina Drain", RATE, "1.0", "";
        "PlayerCharacterHealthRecoveryMultiplier", "Health Recovery", RATE, "1.0", "";
        "KickIdlePlayersPeriod", "Kick Idle Players After", Kind::Whole(0.0, 1_000_000.0), "3600", "Seconds.";
    }
    "Creatures" {
        "DinoCountMultiplier", "Number of Wild Creatures", RATE, "1.0", "More use more memory.";
        "DinoDamageMultiplier", "Damage", RATE, "1.0", "";
        "DinoResistanceMultiplier", "Damage Taken", RATE, "1.0", "Lower is tougher.";
        "DinoCharacterFoodDrainMultiplier", "Food Drain", RATE, "1.0", "";
        "MaxTamedDinos", "Most Tamed Creatures", Kind::Whole(0.0, 100_000.0), "5000", "";
    }
    "Structures" {
        "StructureDamageMultiplier", "Damage", RATE, "1.0", "";
        "StructureResistanceMultiplier", "Damage Taken", RATE, "1.0", "Lower is tougher.";
        "TheMaxStructuresInRange", "Most Structures in Range", Kind::Whole(1.0, 1_000_000.0), "10500", "";
    }
    "Server" {
        "AutoSavePeriodMinutes", "Save Every", Kind::Number(1.0, 1440.0), "15", "Minutes.";
    }
};

/// In `Game.ini`, section `[/script/shootergame.shootergamemode]`.
pub const IN_MODE: &[Setting] = settings! {
    "Breeding" {
        "MatingIntervalMultiplier", "Time Between Matings", RATE, "1.0", "Lower is faster.";
        "EggHatchSpeedMultiplier", "Egg Hatch Speed", RATE, "1.0", "";
        "BabyMatureSpeedMultiplier", "Baby Growth Speed", RATE, "1.0", "";
        "BabyFoodConsumptionSpeedMultiplier", "Baby Food Drain", RATE, "1.0", "";
        "BabyCuddleIntervalMultiplier", "Time Between Cuddles", RATE, "1.0", "Lower it when babies grow faster, or they can't be fully imprinted.";
        "BabyImprintAmountMultiplier", "Imprint per Cuddle", RATE, "1.0", "";
        "LayEggIntervalMultiplier", "Time Between Eggs", RATE, "1.0", "Lower is faster.";
    }
    "Items and Crops" {
        "GlobalSpoilingTimeMultiplier", "Spoiling Time", RATE, "1.0", "Higher keeps food longer.";
        "GlobalItemDecompositionTimeMultiplier", "Dropped Item Time", RATE, "1.0", "";
        "GlobalCorpseDecompositionTimeMultiplier", "Body Time", RATE, "1.0", "";
        "CropGrowthSpeedMultiplier", "Crop Growth Speed", RATE, "1.0", "";
        "FuelConsumptionIntervalMultiplier", "Fuel Time", RATE, "1.0", "Higher makes fuel last longer.";
        "SupplyCrateLootQualityMultiplier", "Supply Crate Quality", RATE, "1.0", "";
        "FishingLootQualityMultiplier", "Fishing Quality", RATE, "1.0", "";
    }
    "Experience" {
        "KillXPMultiplier", "Killing", RATE, "1.0", "";
        "HarvestXPMultiplier", "Harvesting", RATE, "1.0", "";
        "CraftXPMultiplier", "Crafting", RATE, "1.0", "";
        "GenericXPMultiplier", "Over Time", RATE, "1.0", "";
    }
    "Progress" {
        "bAutoUnlockAllEngrams", "Unlock All Engrams", Kind::Bool, "False", "";
        "bAllowUnlimitedRespecs", "Unlimited Mindwipes", Kind::Bool, "False", "";
        "bDisableStructurePlacementCollision", "Build Through Terrain", Kind::Bool, "False", "";
    }
};

/// The file (0 or 1) and entry of a setting's key.
pub fn known(key: &str) -> Option<(usize, &'static Setting)> {
    [IN_SERVER, IN_MODE]
        .iter()
        .enumerate()
        .find_map(|(file, list)| list.iter().find(|s| s.key == key).map(|s| (file, s)))
}

/// The same for one file as people write it: the game doesn't mind upper and lower case.
pub fn spelled(file: usize, key: &str) -> Option<&'static Setting> {
    let list = [IN_SERVER, IN_MODE][file];
    list.iter().find(|s| s.key.eq_ignore_ascii_case(key))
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
        Kind::Bool => unreachable!(),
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

    /// The sections that belong to mods, each as `[Name]` with its lines. `set` takes them so.
    pub fn mods(&self) -> Vec<(String, Vec<String>)> {
        let mut found: Vec<(String, Vec<String>)> = Vec::new();
        let mut current = None;
        for line in &self.0 {
            if let Some(name) = header(line) {
                let theirs = !name.is_empty()
                    && !name.to_ascii_lowercase().starts_with("/script/")
                    && !name.eq_ignore_ascii_case(SERVER)
                    && !NOT_MODS.iter().any(|n| n.eq_ignore_ascii_case(name));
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

    /// Replaces a whole section, or adds it at the end.
    fn set_section(&mut self, name: &str, lines: &[String]) {
        let mut inside = false;
        self.0.retain(|line| {
            if let Some(n) = header(line) {
                inside = n.eq_ignore_ascii_case(name);
            }
            !inside
        });
        if lines.is_empty() {
            return;
        }
        if self.0.last().is_some_and(|l| !l.trim().is_empty()) {
            self.0.push(String::new());
        }
        self.0.push(format!("[{name}]"));
        self.0.extend(lines.iter().cloned());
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

    /// Replaces every line of `key` in the section; no values removes it. A `[Name]` for a key
    /// stands for that whole section, with its lines for values.
    pub fn set(&mut self, section: &str, key: &str, values: &[String]) {
        if let Some(name) = header(key) {
            return self.set_section(name, values);
        }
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
    fn sections_of_mods_travel_whole() {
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
        let mut mine = Ini::parse("[STRUCTURESPLUS]\nOld=1\n\n[ServerSettings]\nXPMultiplier=1\n");
        mine.set(SERVER, &theirs[0].0, &theirs[0].1);
        assert_eq!(
            mine.text(),
            "[ServerSettings]\nXPMultiplier=1\n\n[StructuresPlus]\nA=1\nA=2\nB=3\n"
        );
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
    fn other_letters_survive() {
        assert_eq!(decode(&encode("Name=Łódź")), "Name=Łódź");
        assert_eq!(encode("Name=x"), b"Name=x");
    }
}
