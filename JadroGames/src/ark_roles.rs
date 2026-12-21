//! Which ARK maps stay open, and what a player means when they name one.
//!
//! A map is Home (always on), kept open for a while and a reason, or on demand. When a player
//! starts a map from the chat, the machine's empty on-demand maps close, and those with players
//! close a few minutes after the last one has left. Nobody is ever thrown out.

use crate::{
    Games,
    ark::{Map, title},
};
use jadro_containers::contract::ARK_MAPS;
use serde::{Deserialize, Serialize};

/// How long a map that should close must be empty: someone may be loading in.
pub const EMPTY_FOR: u64 = 180;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Home,
    #[default]
    OnDemand,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Keep {
    /// Until released when missing.
    pub until: Option<i64>,
    #[serde(default)]
    pub reason: String,
}

impl Map {
    pub fn kept(&self, now: i64) -> Option<&Keep> {
        let keep = self.doc.keep.as_ref()?;
        keep.until.is_none_or(|until| until > now).then_some(keep)
    }
    /// Why it stays open whoever is on it, if it does.
    pub fn stays(&self, now: i64) -> Option<String> {
        if self.doc.role == Role::Home {
            return Some("is a home map".into());
        }
        let keep = self.kept(now)?;
        Some(if keep.reason.is_empty() {
            "is kept open".into()
        } else {
            format!("is kept open for {}", keep.reason)
        })
    }
}

/// `3h babies` as seconds and a reason. Without a time it holds until released.
pub fn keep_for(text: &str) -> (Option<i64>, String) {
    let (first, rest) = text.trim().split_once(' ').unwrap_or((text.trim(), ""));
    let digits = first.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit = match first[digits.len()..].to_ascii_lowercase().as_str() {
        "m" | "min" | "mins" => Some(60),
        "h" | "hour" | "hours" => Some(3600),
        "d" | "day" | "days" => Some(86400),
        _ => None,
    };
    let seconds = unit
        .zip(digits.parse::<i64>().ok())
        .map(|(unit, n)| unit * n)
        .filter(|s| (60..=30 * 86400).contains(s));
    let reason = if seconds.is_some() { rest } else { text };
    let reason: String = reason
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(60)
        .collect();
    (seconds, reason)
}

pub fn spell(seconds: i64) -> String {
    match seconds {
        s if s % 86400 == 0 => format!("{} d", s / 86400),
        s if s >= 3600 && s % 3600 == 0 => format!("{} h", s / 3600),
        s => format!("{} min", (s + 59) / 60),
    }
}

/// A map running where another should start.
pub struct Neighbour {
    pub name: String,
    pub memory_mb: u64,
    /// Why it can't close now.
    pub stays: Option<String>,
}

/// Whether others have to close first, or why there is no room even then.
pub fn make_room(
    name: &str,
    needs_mb: u64,
    free_mb: u64,
    limit: usize,
    running: &[Neighbour],
) -> Result<bool, String> {
    if free_mb >= needs_mb && running.len() < limit {
        return Ok(false);
    }
    let staying: Vec<&Neighbour> = running.iter().filter(|m| m.stays.is_some()).collect();
    let gained: u64 = running
        .iter()
        .filter(|m| m.stays.is_none())
        .map(|m| m.memory_mb)
        .sum();
    if free_mb + gained >= needs_mb && staying.len() < limit {
        return Ok(true);
    }
    let gb = |mb: u64| mb.div_ceil(1024);
    let mut text = if staying.len() >= limit {
        format!("No room for {name}: its machine runs as many maps as allowed")
    } else {
        format!(
            "No room for {name}: it needs {} GB and only {} GB can be made free",
            gb(needs_mb),
            (free_mb + gained) / 1024
        )
    };
    for map in staying {
        text.push_str(&format!(
            ". {} {}",
            map.name,
            map.stays.as_deref().unwrap_or("")
        ));
    }
    Err(text)
}

/// The map a player means.
pub enum Choice<'a> {
    /// One the cluster has.
    Has(&'a Map),
    /// One of the game's maps that the cluster doesn't have yet.
    New(&'static str),
}

/// What players call the maps, besides their titles.
const SHORT: [(&str, &str); 24] = [
    ("island", "TheIsland"),
    ("center", "TheCenter"),
    ("centre", "TheCenter"),
    ("scorched", "ScorchedEarth_P"),
    ("scorch", "ScorchedEarth_P"),
    ("se", "ScorchedEarth_P"),
    ("rag", "Ragnarok"),
    ("ab", "Aberration_P"),
    ("aberration", "Aberration_P"),
    ("ext", "Extinction"),
    ("val", "Valguero_P"),
    ("valguero", "Valguero_P"),
    ("genesis", "Genesis"),
    ("genesis1", "Genesis"),
    ("gen", "Genesis"),
    ("gen1", "Genesis"),
    ("genesis2", "Gen2"),
    ("crystal", "CrystalIsles"),
    ("crystalisles", "CrystalIsles"),
    ("ci", "CrystalIsles"),
    ("lost", "LostIsland"),
    ("li", "LostIsland"),
    ("fjord", "Fjordur"),
    ("fj", "Fjordur"),
];

/// Letters and digits only, so case, spaces, `_` and `:` don't matter.
fn squash(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Letters to add, drop or change to get from one word to the other.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut corner = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let next = (corner + usize::from(x != *y))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            corner = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[b.len()]
}

pub fn choose<'a>(maps: &'a [Map], wanted: &str) -> Result<Choice<'a>, String> {
    let word = squash(wanted);
    if word.is_empty() {
        return Err("Say which map, for example !map extinction".into());
    }
    let of_kind = |kind: &'static str| {
        let mut have = maps.iter().filter(|m| m.doc.map == kind);
        match (have.next(), have.next()) {
            (None, _) => Ok(Choice::New(kind)),
            (Some(one), None) => Ok(Choice::Has(one)),
            _ => Err(format!(
                "This cluster has {} more than once; say the map's own name",
                title(kind)
            )),
        }
    };
    let names = |m: &Map| {
        [
            squash(&m.name),
            squash(&m.doc.map),
            squash(title(&m.doc.map)),
        ]
    };
    let mut own = maps.iter().filter(|m| squash(&m.name) == word);
    if let (Some(one), None) = (own.next(), own.next()) {
        return Ok(Choice::Has(one));
    }
    let kinds = || ARK_MAPS.iter().copied();
    let exact = kinds()
        .find(|k| squash(k) == word || squash(title(k)) == word)
        .or_else(|| SHORT.iter().find(|(short, _)| *short == word).map(|s| s.1));
    if let Some(kind) = exact {
        return of_kind(kind);
    }
    let part: Vec<&Map> = maps
        .iter()
        .filter(|m| names(m).iter().any(|n| n.contains(&word)))
        .collect();
    match part.as_slice() {
        [one] => return Ok(Choice::Has(one)),
        [] => {}
        _ => return Err("That fits more than one map; say more of its name".into()),
    }
    let part: Vec<&'static str> = kinds()
        .filter(|k| squash(k).contains(&word) || squash(title(k)).contains(&word))
        .collect();
    match part.as_slice() {
        [one] => return of_kind(one),
        [] => {}
        _ => return Err("That fits more than one map; say more of its name".into()),
    }
    // A slip of the finger: one letter in short names, two in long ones.
    let slips = match word.chars().count() {
        0..=3 => 0,
        4..=6 => 1,
        _ => 2,
    };
    let mut near: Vec<(usize, &'static str)> = kinds()
        .map(|k| {
            let known = SHORT.iter().filter(|(s, of)| *of == k && s.len() > 3);
            let away = known
                .map(|(s, _)| distance(&word, s))
                .chain([
                    distance(&word, &squash(k)),
                    distance(&word, &squash(title(k))),
                ])
                .min();
            (away.unwrap_or(usize::MAX), k)
        })
        .filter(|(away, _)| *away <= slips)
        .collect();
    near.sort_unstable();
    match near.as_slice() {
        [(_, one)] => of_kind(one),
        [(a, one), (b, _), ..] if a < b => of_kind(one),
        [] => Err(format!("ARK has no map called “{}”", wanted.trim())),
        _ => Err("That fits more than one map; say more of its name".into()),
    }
}

/// When a Home map that stopped by itself is started again: at once, then after two and ten
/// minutes. After that something is wrong that starting it won't fix.
pub fn try_again(tries: u32, seconds_since: u64) -> bool {
    match tries {
        0 => true,
        1 => seconds_since >= 120,
        2 => seconds_since >= 600,
        _ => false,
    }
}

impl Games {
    /// Marks a map kept open, or releases it.
    pub(crate) async fn set_keep(&self, id: &str, keep: Option<Keep>) -> jadro_link::Reply<Map> {
        self.change_map(id, |m| {
            if keep.is_some() {
                m.doc.leaving = false;
            }
            m.doc.keep = keep;
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ark::MapDoc;

    fn map(id: &str, kind: &str, name: &str) -> Map {
        Map {
            id: id.into(),
            cluster: "c".into(),
            machine: "m".into(),
            name: name.into(),
            port: 7777,
            revision: 1,
            doc: MapDoc {
                map: kind.into(),
                ..Default::default()
            },
        }
    }
    fn meant(maps: &[Map], wanted: &str) -> String {
        match choose(maps, wanted) {
            Ok(Choice::Has(m)) => m.id.clone(),
            Ok(Choice::New(kind)) => format!("+{kind}"),
            Err(_) => "?".into(),
        }
    }

    #[test]
    fn finds_the_map_meant() {
        let maps = [
            map("isl", "TheIsland", "My cluster The Island"),
            map("cen", "TheCenter", "My cluster The Center"),
            map("des", "ScorchedEarth_P", "Desert"),
        ];
        for (wanted, id) in [
            ("TheCenter", "cen"),
            ("THE CENTER", "cen"),
            ("center", "cen"),
            ("island", "isl"),
            ("se", "des"),
            ("desert", "des"),
            ("Scorched Earth", "des"),
            ("extinction", "+Extinction"),
            ("Extinction", "+Extinction"),
            ("EXT", "+Extinction"),
            ("extintion", "+Extinction"),
            ("ragnorok", "+Ragnarok"),
            ("genesis 2", "+Gen2"),
            ("genesis part 2", "+Gen2"),
            ("Genesis", "+Genesis"),
            ("lost island", "+LostIsland"),
            ("crystal isles", "+CrystalIsles"),
            ("aberation", "+Aberration_P"),
            ("fjordur", "+Fjordur"),
            ("my cluster", "?"),
            ("narnia", "?"),
            ("", "?"),
        ] {
            assert_eq!(meant(&maps, wanted), id, "{wanted}");
        }
        let twice = [map("a", "Extinction", "One"), map("b", "Extinction", "Two")];
        assert_eq!(meant(&twice, "extinction"), "?");
        assert_eq!(meant(&twice, "two"), "b");
    }

    #[test]
    fn every_short_name_is_a_real_map() {
        for (_, kind) in SHORT {
            assert!(ARK_MAPS.contains(&kind), "{kind}");
        }
    }

    #[test]
    fn keeps_for_a_while_or_until_released() {
        assert_eq!(keep_for("3h babies"), (Some(10800), "babies".into()));
        assert_eq!(keep_for("30min"), (Some(1800), String::new()));
        assert_eq!(keep_for("raising babies"), (None, "raising babies".into()));
        assert_eq!(keep_for(""), (None, String::new()));
        // Not a time Jadro takes, so it is part of the reason.
        assert_eq!(keep_for("99999d x"), (None, "99999d x".into()));
        assert_eq!(spell(10800), "3 h");
        assert_eq!(spell(5400), "90 min");
    }

    #[test]
    fn what_stays_open() {
        let mut m = map("a", "TheIsland", "A");
        assert_eq!(m.stays(100), None);
        m.doc.keep = Some(Keep {
            until: Some(200),
            reason: "babies".into(),
        });
        assert_eq!(m.stays(100).as_deref(), Some("is kept open for babies"));
        assert_eq!(m.stays(200), None);
        m.doc.role = Role::Home;
        assert_eq!(m.stays(200).as_deref(), Some("is a home map"));
    }

    #[test]
    fn makes_room_only_when_it_helps() {
        let n = |name: &str, stays: Option<&str>| Neighbour {
            name: name.into(),
            memory_mb: 6144,
            stays: stays.map(str::to_owned),
        };
        assert_eq!(make_room("E", 7168, 8192, 2, &[n("A", None)]), Ok(false));
        assert_eq!(make_room("E", 7168, 2048, 2, &[n("A", None)]), Ok(true));
        assert_eq!(
            make_room("E", 4096, 9000, 2, &[n("A", None), n("B", Some("x"))]),
            Ok(true)
        );
        let no = make_room(
            "E",
            7168,
            0,
            3,
            &[n("A", Some("has players")), n("B", None)],
        );
        assert_eq!(
            no.unwrap_err(),
            "No room for E: it needs 7 GB and only 6 GB can be made free. A has players"
        );
        assert!(make_room("E", 1024, 9000, 1, &[n("A", Some("is a home map"))]).is_err());
    }

    #[test]
    fn a_home_map_is_not_started_forever() {
        assert!(try_again(0, 0));
        assert!(!try_again(1, 60));
        assert!(try_again(1, 120));
        assert!(try_again(2, 600));
        assert!(!try_again(3, 99999));
    }
}
