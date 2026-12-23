//! Valheim, the first game that comes from Steam. A machine has one copy of it, which all its
//! servers run from. The server takes no commands: its settings are arguments, and who may do what
//! is in three text files that it reads again when they change.

use crate::{
    Doc, Game, Games, lock,
    steam::{self, Place},
};
use jadro_containers::contract::FileCall;
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const KIND: &str = "valheim";
const WORLDS: &str = "worlds_local";

const PRESETS: [&str; 7] = [
    "normal",
    "casual",
    "easy",
    "hard",
    "hardcore",
    "immersive",
    "hammer",
];
const MODIFIERS: [(&str, &[&str]); 5] = [
    ("combat", &["veryeasy", "easy", "hard", "veryhard"]),
    (
        "deathpenalty",
        &["casual", "veryeasy", "easy", "hard", "hardcore"],
    ),
    (
        "resources",
        &["muchless", "less", "more", "muchmore", "most"],
    ),
    ("raids", &["none", "muchless", "less", "more", "muchmore"]),
    ("portals", &["casual", "hard", "veryhard"]),
];
const KEYS: [&str; 4] = ["nobuildcost", "playerevents", "passivemobs", "nomap"];

/// File, what a player in it is, and the actions that put them in and take them out.
const LISTS: [(&str, &str, &str, &str); 3] = [
    ("adminlist.txt", "operator", "op", "deop"),
    ("bannedlist.txt", "banned", "ban", "pardon"),
    (
        "permittedlist.txt",
        "whitelisted",
        "whitelist",
        "unwhitelist",
    ),
];

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Valheim {
    pub password: String,
    /// Through the game makers' relay, with a join code, also for players outside Steam.
    pub crossplay: bool,
    pub preset: String,
    pub modifiers: BTreeMap<String, String>,
    pub keys: BTreeSet<String>,
    /// Names of the characters that accounts came with.
    pub names: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub struct Draft {
    name: String,
    machine_id: String,
    memory_bytes: u64,
    port: Option<u16>,
    networks: Vec<String>,
    /// Anyone on the internet can join through playit, on top of the network.
    #[serde(default)]
    playit: bool,
    world: String,
    #[serde(flatten)]
    rules: Rules,
}

#[derive(Deserialize)]
pub struct Rules {
    password: String,
    #[serde(default)]
    crossplay: bool,
    #[serde(default)]
    preset: String,
    #[serde(default)]
    modifiers: BTreeMap<String, String>,
    #[serde(default)]
    keys: BTreeSet<String>,
}

#[derive(Deserialize)]
pub struct Change {
    revision: i64,
    /// A name that isn't there yet makes a new world.
    world: String,
    #[serde(flatten)]
    rules: Rules,
}

impl Rules {
    fn check(&self, name: &str) -> Reply<()> {
        check_password(&self.password, name)?;
        if !self.preset.is_empty() && !PRESETS.contains(&self.preset.as_str()) {
            return Err(Fault::invalid("Choose a preset from the list"));
        }
        let known = |(key, value): (&String, &String)| {
            MODIFIERS
                .iter()
                .any(|(k, values)| k == key && values.contains(&value.as_str()))
        };
        if !self.modifiers.iter().all(known)
            || !self.keys.iter().all(|k| KEYS.contains(&k.as_str()))
        {
            return Err(Fault::invalid("The world's modifiers are invalid"));
        }
        Ok(())
    }
    fn put(self, into: &mut Valheim) {
        into.password = self.password;
        into.crossplay = self.crossplay;
        into.preset = self.preset;
        into.modifiers = self.modifiers;
        into.keys = self.keys;
    }
}

/// The game doesn't start with a password that is short or part of the server's name.
pub(crate) fn check_password(password: &str, name: &str) -> Reply<()> {
    let count = password.chars().count();
    if !(5..=64).contains(&count) || password.chars().any(|c| c.is_control() || c == '"') {
        return Err(Fault::invalid("The password needs 5 to 64 characters"));
    }
    if name.to_lowercase().contains(&password.to_lowercase()) {
        return Err(Fault::invalid(
            "The password can't be part of the server's name",
        ));
    }
    Ok(())
}

fn world_name(name: &str) -> bool {
    (1..=32).contains(&name.chars().count())
        && name.trim() == name
        && !name.starts_with(['.', '-'])
        && !name.ends_with('.')
        && !name.contains("_backup_")
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '_' | '-' | '.'))
}

/// A Steam account's number gets the platform that Valheim puts before it.
fn account(id: &str) -> Option<String> {
    let id = id.trim();
    if jadro_containers::contract::valid_steam_id(id) {
        return Some(format!("Steam_{id}"));
    }
    let (platform, rest) = id.split_once('_')?;
    let plain = |t: &str| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric());
    (id.len() <= 80 && plain(platform) && plain(rest)).then(|| id.to_owned())
}

/// The players in one of the lists. Lines with `//` are notes.
fn listed(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//"))
        .filter_map(account)
        .collect()
}

/// The list with or without a player; everything else stays.
fn relist(text: &str, id: &str, add: bool) -> String {
    let mut lines: Vec<&str> = text
        .lines()
        .filter(|l| account(l).as_deref() != Some(id) || l.trim().starts_with("//"))
        .collect();
    if add {
        lines.push(id);
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn arguments(game: &Game) -> String {
    let doc = &game.doc;
    let rules = doc.valheim.clone().unwrap_or_default();
    let mut list: Vec<&str> = vec![
        "-name",
        &game.name,
        "-world",
        &doc.world,
        "-password",
        &rules.password,
        "-saveinterval",
        "600",
    ];
    if rules.crossplay {
        list.push("-crossplay");
    }
    // The world remembers its modifiers; a preset is what clears them, so it always comes first.
    let preset = if rules.preset.is_empty() {
        "normal"
    } else {
        &rules.preset
    };
    list.extend(["-preset", preset]);
    for (key, value) in &rules.modifiers {
        list.extend(["-modifier", key, value]);
    }
    for key in &rules.keys {
        list.extend(["-setkey", key]);
    }
    list.join("\n") + "\n"
}

impl Game {
    pub fn is_valheim(&self) -> bool {
        self.doc.kind == KIND
    }
}

impl Games {
    pub(crate) async fn create_valheim(&self, draft: Draft) -> Reply<Game> {
        let name = steam::check_name(&draft.name)?;
        draft.rules.check(name)?;
        if !world_name(&draft.world) {
            return Err(Fault::invalid("Give the world a plain name"));
        }
        let mut rules = Valheim::default();
        draft.rules.put(&mut rules);
        let place = Place {
            machine: draft.machine_id,
            memory_bytes: draft.memory_bytes,
            port: draft.port,
            networks: draft.networks,
        };
        let doc = Doc {
            playit: draft.playit,
            world: draft.world,
            // The game's own limit.
            max_players: 10,
            valheim: Some(rules),
            ..Default::default()
        };
        let title = steam::title(KIND).ok_or_else(Fault::internal)?;
        self.create_steam(title, name, place, doc).await
    }

    pub(crate) async fn ready_valheim(&self, game: &Game) -> Reply<()> {
        self.write(game, ".jadro/arguments", arguments(game).as_bytes())
            .await
    }

    pub(crate) fn valheim_options() -> Value {
        json!({
            "presets": PRESETS, "keys": KEYS,
            "modifiers": MODIFIERS.iter().map(|(id, values)| json!({"id":id,"values":values})).collect::<Vec<_>>(),
        })
    }

    pub(crate) fn valheim_settings(&self, game: &Game) -> Value {
        let rules = game.doc.valheim.clone().unwrap_or_default();
        json!({
            "revision": game.revision, "world": game.doc.world, "password": rules.password,
            "crossplay": rules.crossplay, "preset": if rules.preset.is_empty() { "normal" } else { &rules.preset },
            "modifiers": rules.modifiers, "keys": rules.keys, "options": Self::valheim_options(),
        })
    }

    /// They count from the next start.
    pub(crate) async fn set_valheim(&self, game: &Game, change: Change) -> Reply<Game> {
        if change.revision != game.revision {
            return Err(Fault::conflict(
                "The server changed meanwhile. Reload and try again",
            ));
        }
        change.rules.check(&game.name)?;
        crate::playit::check_change(game, |doc| {
            doc.valheim.get_or_insert_default().crossplay = change.rules.crossplay;
        })?;
        if change.world != game.doc.world {
            if self.running(game) {
                return Err(Fault::conflict("Stop the server first"));
            }
            if !world_name(&change.world) {
                return Err(Fault::invalid("Give the world a plain name"));
            }
        }
        self.change(&game.id, |g| {
            g.doc.world = change.world;
            change.rules.put(g.doc.valheim.get_or_insert_default());
        })
        .await
    }

    /// Keeps the version and the names of new players from what the log said.
    pub(crate) async fn note_valheim(&self, game: &Game, status: &Value) {
        let version = status["version"].as_str().unwrap_or(&game.doc.version);
        let known = game.doc.valheim.as_ref().map(|v| &v.names);
        let new: Vec<(String, String)> = status["sample"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| Some((account(p["id"].as_str()?)?, p["name"].as_str()?.to_owned())))
            .filter(|(id, name)| known.and_then(|k| k.get(id)) != Some(name))
            .take(50)
            .collect();
        if version == game.doc.version && new.is_empty() {
            return;
        }
        let stored = self.change(&game.id, |g| {
            g.doc.version = version.chars().take(32).collect();
            let names = &mut g.doc.valheim.get_or_insert_default().names;
            if names.len() < 1000 {
                names.extend(new);
            }
        });
        if let Err(fault) = stored.await {
            tracing::warn!(error = %fault.message, "cannot keep who played Valheim");
        }
    }

    pub(crate) async fn valheim_players(&self, game: &Game) -> Reply<Vec<Value>> {
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        let names = game
            .doc
            .valheim
            .as_ref()
            .map(|v| v.names.clone())
            .unwrap_or_default();
        let row = |id: &str, name: Option<&str>| {
            json!({"uuid":id,"name":name.unwrap_or(id),"online":false,"operator":false,
                "whitelisted":false,"banned":false,"last_seen_at":null})
        };
        let mut players: BTreeMap<String, Value> = names
            .iter()
            .map(|(id, name)| (id.clone(), row(id, Some(name))))
            .collect();
        for (file, flag, _, _) in LISTS {
            let data = self.read(game, file).await?.unwrap_or_default();
            for id in listed(&String::from_utf8_lossy(&data)) {
                let player = players
                    .entry(id.clone())
                    .or_insert_with(|| row(&id, names.get(&id).map(String::as_str)));
                player[flag] = true.into();
            }
        }
        if self.running(game) {
            let status = lock(&self.live)
                .get(&game.id)
                .map(|l| l.row["status"].clone())
                .unwrap_or_default();
            for p in status["sample"].as_array().into_iter().flatten() {
                let (Some(id), Some(name)) = (p["id"].as_str(), p["name"].as_str()) else {
                    continue;
                };
                // Through the relay an account may be one the lists don't know.
                let id = account(id).unwrap_or_else(|| id.to_owned());
                let player = players
                    .entry(id.clone())
                    .or_insert_with(|| row(&id, Some(name)));
                player["online"] = true.into();
            }
        }
        let mut players: Vec<_> = players.into_values().collect();
        players.sort_by_key(|p| {
            let name = p["name"].as_str().unwrap_or_default().to_lowercase();
            (p["online"] != true, name)
        });
        Ok(players)
    }

    /// The game reads the lists again by itself, also while it runs.
    pub(crate) async fn act_in_valheim(&self, game: &Game, id: &str, action: &str) -> Reply<()> {
        let id = account(id).ok_or_else(|| {
            Fault::invalid(
                "Enter the player's Steam ID, 17 digits, or the ID the game shows with F2",
            )
        })?;
        if action == "kick" {
            return Err(Fault::conflict(
                "Valheim's server can't kick from outside. An admin can do it in the game with F5",
            ));
        }
        let (file, add) = LISTS
            .iter()
            .find_map(|(file, _, put, take)| match action {
                a if a == *put => Some((*file, true)),
                a if a == *take => Some((*file, false)),
                _ => None,
            })
            .ok_or_else(|| Fault::invalid("Unknown action"))?;
        if game.doc.image.is_empty() {
            return Err(Fault::conflict("Wait until the server is installed"));
        }
        let _busy = self.claim(&game.id, "saving")?;
        let data = self.read(game, file).await?.unwrap_or_default();
        let next = relist(&String::from_utf8_lossy(&data), &id, add);
        self.write(game, file, next.as_bytes()).await
    }

    pub(crate) async fn valheim_worlds(&self, game: &Game) -> Reply<Vec<Value>> {
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        // Without the folder there is no world yet.
        let top = self.list(game, "", 1).await?;
        if !top.iter().any(|e| e.folder && e.path == WORLDS) {
            return Ok(Vec::new());
        }
        let mut found = BTreeMap::<String, (i64, u64, bool)>::new();
        for entry in self.list(game, WORLDS, 1).await? {
            let name = entry.path.rsplit('/').next().unwrap_or_default();
            // A folder per world, or before version 1.0 two files.
            let world = if entry.folder {
                Some(name)
            } else {
                name.strip_suffix(".fwl").or(name.strip_suffix(".db"))
            };
            let Some(world) = world.filter(|w| world_name(w)) else {
                continue;
            };
            let seen = found.entry(world.to_owned()).or_default();
            seen.0 = seen.0.max(entry.modified);
            if entry.folder {
                seen.2 = true;
            } else {
                seen.1 += entry.size;
            }
        }
        let mut worlds = Vec::new();
        for (name, (modified, mut size, folder)) in found {
            if folder {
                size += self.valheim_size(game, &name).await?;
            }
            let active = name == game.doc.world;
            if active {
                self.measured(&game.id, size);
            }
            worlds.push(
                json!({"name":name,"active":active,"size_bytes":size,"seed":null,
                "last_played_at":modified}),
            );
        }
        Ok(worlds)
    }

    pub(crate) async fn valheim_size(&self, game: &Game, world: &str) -> Reply<u64> {
        let path = format!("{WORLDS}/{world}");
        let data = self.files(game, FileCall::Size { path }).await?;
        String::from_utf8_lossy(&data)
            .trim()
            .parse()
            .map_err(|_| Fault::internal())
    }

    /// Paths of a world, new and old.
    async fn valheim_world(&self, game: &Game, name: &str) -> Reply<Vec<String>> {
        let worlds = self.valheim_worlds(game).await?;
        if !worlds.iter().any(|w| w["name"] == name) {
            return Err(Fault::missing());
        }
        let all = self.list(game, WORLDS, 1).await?;
        let own = [
            format!("{WORLDS}/{name}"),
            format!("{WORLDS}/{name}.db"),
            format!("{WORLDS}/{name}.fwl"),
        ];
        Ok(all
            .into_iter()
            .map(|e| e.path)
            .filter(|p| own.contains(p))
            .collect())
    }

    pub(crate) async fn take_valheim_world(
        &self,
        game: &Game,
        name: &str,
    ) -> Reply<crate::files::Ready> {
        let paths = self.valheim_world(game, name).await?;
        self.zipped(game, paths, format!("{WORLDS}/"), name).await
    }

    pub(crate) async fn delete_valheim_world(&self, game: &Game, name: &str) -> Reply<()> {
        if name == game.doc.world {
            return Err(Fault::conflict(
                "The server plays this world. Switch to another one first",
            ));
        }
        let paths = self.valheim_world(game, name).await?;
        let _busy = self.claim(&game.id, "saving")?;
        self.remove(game, paths).await
    }

    pub(crate) async fn activate_valheim(&self, game: &Game, name: &str) -> Reply<()> {
        if self.running(game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        self.valheim_world(game, name).await?;
        self.change(&game.id, |g| g.doc.world = name.into())
            .await
            .map(drop)
    }
}

/// What belongs to the world that is being played.
pub(crate) fn played(world: &str, path: &str) -> bool {
    path == WORLDS
        || path
            .strip_prefix(WORLDS)
            .and_then(|p| p.strip_prefix('/')?.split('/').next())
            .is_some_and(|top| {
                [
                    world.to_owned(),
                    format!("{world}.db"),
                    format!("{world}.fwl"),
                ]
                .iter()
                .any(|own| own == top)
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(password: &str) -> Rules {
        serde_json::from_value(json!({"password": password})).unwrap()
    }

    #[test]
    fn passwords_are_what_the_game_accepts() {
        assert!(rules("secret77").check("My Server").is_ok());
        assert!(rules("abcd").check("My Server").is_err());
        assert!(rules("SERVER").check("My Server").is_err());
        assert!(rules("two\nlines").check("My Server").is_err());
        let mut wrong = rules("secret77");
        wrong.modifiers.insert("raids".into(), "lots".into());
        assert!(wrong.check("A").is_err());
        wrong.modifiers = [("raids".to_owned(), "none".to_owned())].into();
        assert!(wrong.check("A").is_ok());
    }

    #[test]
    fn a_preset_always_clears_what_the_world_remembers() {
        let mut game = Game {
            id: "a".into(),
            machine: "m".into(),
            name: "Longhouse".into(),
            port: 2456,
            revision: 1,
            doc: Doc {
                world: "Midgard".into(),
                valheim: Some(Valheim {
                    password: "two words".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        };
        let text = arguments(&game);
        assert!(text.starts_with("-name\nLonghouse\n-world\nMidgard\n-password\ntwo words\n"));
        assert!(text.ends_with("-preset\nnormal\n"));
        let rules = game.doc.valheim.as_mut().unwrap();
        rules.crossplay = true;
        rules.modifiers.insert("raids".into(), "none".into());
        rules.keys.insert("nomap".into());
        assert!(
            arguments(&game)
                .ends_with("-crossplay\n-preset\nnormal\n-modifier\nraids\nnone\n-setkey\nnomap\n")
        );
    }

    #[test]
    fn lists_keep_their_notes() {
        let id = "76561190000000001";
        let text = "// List admin players ID  ONE per line\nXbox_123\n";
        let added = relist(text, &format!("Steam_{id}"), true);
        assert_eq!(added, format!("{text}Steam_{id}\n"));
        assert_eq!(listed(&added), ["Xbox_123", &format!("Steam_{id}")]);
        assert_eq!(relist(&added, &format!("Steam_{id}"), false), text);
        // The number alone is the same player.
        assert_eq!(
            relist(&format!("{id}\n"), &format!("Steam_{id}"), true),
            format!("Steam_{id}\n")
        );
        assert_eq!(account("../x_1"), None);
        assert_eq!(account("hello"), None);
    }

    #[test]
    fn only_the_played_world_is_closed() {
        for path in [
            "worlds_local",
            "worlds_local/A",
            "worlds_local/A/x.db2",
            "worlds_local/A.db",
        ] {
            assert!(played("A", path), "{path}");
        }
        for path in ["worlds_local/B/x", "adminlist.txt", "worlds_local/AB.db"] {
            assert!(!played("A", path), "{path}");
        }
    }
}
