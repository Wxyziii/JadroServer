//! Project Zomboid. What can be set is read from the files the server writes at its first start,
//! mods' settings included. The server downloads its Workshop mods itself; Jadro tells it which, and
//! which of the mods inside each one to use. A server has one world.

use crate::{
    Doc, Game, Games, lock,
    steam::{self, Place},
    web::Scratch,
    zomboid_files::{self as files, Setting},
};
use jadro_containers::contract::{FileCall, valid_steam_id};
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::collections::BTreeMap;

pub const KIND: &str = "zomboid";
/// The game itself on Steam, which its Workshop belongs to.
const GAME: u64 = 108600;
const INI: &str = "Server/jadro.ini";
const SANDBOX: &str = "Server/jadro_SandboxVars.lua";
const SAVES: &str = "Saves/Multiplayer/jadro";
const PLAYERS: &str = "db/jadro.db";
const WORKSHOP: &str = ".jadro/workshop/content/108600";
/// Names of the game's own files with starting settings.
const PRESETS: [&str; 5] = [
    "Apocalypse",
    "Outbreak",
    "Extinction",
    "Rising",
    "SixMonthsLater",
];
/// What Jadro decides, or what would break the server or its players' characters.
const OWN: [&str; 14] = [
    "DefaultPort",
    "UDPPort",
    "UPnP",
    "Password",
    "MaxPlayers",
    "PublicName",
    "WorkshopItems",
    "Mods",
    "Map",
    "RCONPort",
    "RCONPassword",
    "ResetID",
    "ServerPlayerID",
    "server_browser_announced_ip",
];
const MOST_MODS: usize = 200;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Zomboid {
    /// What players enter to join. Empty lets everyone in who reaches the server.
    pub password: String,
    /// Of the account `admin`, which the server insists on.
    pub admin_password: String,
    pub preset: String,
    pub mods: Vec<Mod>,
    /// The mods changed while the server ran, so only its next start uses them.
    pub restart: bool,
}

/// An item of the Workshop, which can hold several mods and maps.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Mod {
    pub id: u64,
    pub name: String,
    /// The mods inside, at first as the description names them.
    pub ids: Vec<String>,
    pub on: Vec<String>,
    pub maps: Vec<String>,
    /// Other mods that these don't work without.
    pub requires: Vec<String>,
    /// `ids` and `maps` come from the downloaded files.
    pub seen: bool,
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
    #[serde(default)]
    password: String,
    preset: String,
    max_players: u32,
}

#[derive(Deserialize)]
pub struct Change {
    revision: i64,
    password: String,
    max_players: u32,
    #[serde(default)]
    server: BTreeMap<String, String>,
    #[serde(default)]
    sandbox: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub struct Mods {
    revision: i64,
    /// Items in the order the game loads them, each with the mods inside that are used.
    mods: Vec<Choice>,
}
#[derive(Deserialize)]
struct Choice {
    id: String,
    on: Vec<String>,
}

fn check_password(password: &str) -> Reply<()> {
    if password.chars().count() > 64 || password.chars().any(|c| c.is_control() || c == '"') {
        return Err(Fault::invalid(
            "The password can have up to 64 characters, without quotation marks",
        ));
    }
    Ok(())
}
fn check_players(count: u32) -> Reply<()> {
    if (1..=100).contains(&count) {
        Ok(())
    } else {
        Err(Fault::invalid("A server takes 1 to 100 players"))
    }
}
fn check_preset(preset: &str) -> Reply<()> {
    if PRESETS.contains(&preset) {
        Ok(())
    } else {
        Err(Fault::invalid("Choose a preset from the list"))
    }
}

/// A name that can stand inside quotation marks in a command.
fn account(name: &str) -> bool {
    (1..=64).contains(&name.chars().count())
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '\\'))
}

/// A mod's or map's name as it can stand in the settings, where `;` separates them.
fn part(name: &str) -> bool {
    (1..=120).contains(&name.chars().count())
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c, ';' | '\\' | '/' | '='))
}

/// The settings file with a value, at its place or at the end.
fn put(text: &str, key: &str, value: &str) -> String {
    let mut found = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.split_once('=').is_some_and(|(k, _)| k.trim() == key) {
            if !found {
                lines.push(format!("{key}={value}"));
            }
            found = true;
        } else {
            lines.push(line.to_owned());
        }
    }
    if !found {
        lines.push(format!("{key}={value}"));
    }
    lines.join("\n") + "\n"
}

/// What Jadro decides in the server's settings.
fn own(game: &Game) -> Vec<(&'static str, String)> {
    let doc = &game.doc;
    let rules = doc.zomboid.clone().unwrap_or_default();
    let on = |m: &&Mod| !m.on.is_empty();
    let join = |list: Vec<String>| list.join(";");
    let items = rules.mods.iter().map(|m| m.id.to_string()).collect();
    // Since Build 42 a mod's ID has a backslash before it.
    let mods = rules.mods.iter().flat_map(|m| &m.on);
    let mods = mods.map(|id| format!("\\{id}")).collect();
    // The game's own map comes last, so the mods' maps can replace parts of it.
    let maps = rules.mods.iter().filter(on).flat_map(|m| m.maps.clone());
    let maps = maps.chain(["Muldraugh, KY".to_owned()]).collect();
    vec![
        ("PublicName", game.name.clone()),
        ("Password", rules.password),
        ("MaxPlayers", doc.max_players.to_string()),
        ("UPnP", "false".into()),
        ("RCONPassword", String::new()),
        ("WorkshopItems", join(items)),
        ("Mods", join(mods)),
        ("Map", join(maps)),
    ]
}

/// The IDs and map folders that a Workshop description names, as most do in its last lines.
fn named(description: &str) -> (Vec<String>, Vec<String>) {
    let (mut ids, mut maps) = (Vec::new(), Vec::new());
    for line in description.lines() {
        let mut plain = String::new();
        let mut inside = false;
        for c in line.chars() {
            match c {
                '[' => inside = true,
                ']' => inside = false,
                c if !inside => plain.push(c),
                _ => {}
            }
        }
        let Some((label, value)) = plain.split_once(':') else {
            continue;
        };
        let label: String = label
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let value = value.trim().trim_start_matches('\\');
        let list = match label.as_str() {
            "mod id" | "modid" => &mut ids,
            "map folder" => &mut maps,
            _ => continue,
        };
        if part(value) && !list.iter().any(|v| v == value) {
            list.push(value.to_owned());
        }
    }
    (ids, maps)
}

/// What a downloaded item holds: the `mod.info` of each mod for this version of the game, and maps.
fn inside(
    paths: impl Iterator<Item = (String, bool)>,
    version: &str,
) -> BTreeMap<u64, (Vec<String>, Vec<String>)> {
    let mut infos = BTreeMap::<(u64, String), (String, String)>::new();
    let mut maps = BTreeMap::<u64, Vec<String>>::new();
    for (path, folder) in paths {
        let Some(rest) = path
            .strip_prefix(WORKSHOP)
            .and_then(|p| p.strip_prefix('/'))
        else {
            continue;
        };
        let parts: Vec<&str> = rest.split('/').collect();
        let [id, "mods", own, tail @ ..] = parts.as_slice() else {
            continue;
        };
        let Ok(id) = id.parse::<u64>() else {
            continue;
        };
        let maps = maps.entry(id).or_default();
        if let (true, [.., "media", "maps", map]) = (folder, tail) {
            if part(map) && !maps.iter().any(|m| m == map) {
                maps.push((*map).to_owned());
            }
            continue;
        }
        // A mod can have a folder for each version of the game, and the newest that fits counts.
        let fits = match tail {
            _ if folder => continue,
            ["mod.info"] => "0",
            ["common", "mod.info"] => "1",
            [own, "mod.info"] if own.starts_with(|c: char| c.is_ascii_digit()) => own,
            _ => continue,
        };
        if !version.is_empty() && crate::software::compare(fits, version).is_gt() {
            continue;
        }
        let best = infos
            .entry((id, (*own).to_owned()))
            .or_insert_with(|| ("0".into(), path.clone()));
        if crate::software::compare(fits, &best.0).is_gt() {
            *best = (fits.to_owned(), path.clone());
        }
    }
    let mut found: BTreeMap<_, _> = maps
        .into_iter()
        .map(|(id, maps)| (id, (Vec::new(), maps)))
        .collect();
    for ((id, _), (_, path)) in infos {
        found.entry(id).or_default().0.push(path);
    }
    found
}

/// A mod's ID and the mods it requires.
fn info(text: &str) -> Option<(String, Vec<String>)> {
    let value = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(key).map(str::trim))
    };
    let id = value("id=")?;
    let requires = value("require=").unwrap_or_default().split(',');
    let requires = requires
        .map(|r| r.trim().trim_start_matches('\\').to_owned())
        .filter(|r| part(r))
        .collect();
    part(id).then(|| (id.to_owned(), requires))
}

/// The items a Workshop page says are required.
fn required(page: &str) -> Vec<u64> {
    let mut ids = Vec::new();
    for link in page.split("filedetails/?id=").skip(1) {
        let digits: String = link.chars().take_while(char::is_ascii_digit).collect();
        let near: String = link.chars().take(200).collect();
        if near.contains("class=\"requiredItem\"")
            && let Ok(id) = digits.parse()
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

fn shown(settings: Vec<Setting>) -> Vec<Setting> {
    settings
        .into_iter()
        .filter(|s| !OWN.contains(&s.key.as_str()))
        .collect()
}

/// Mods that used ones require and that aren't used themselves.
fn missing(mods: &[Mod]) -> Vec<String> {
    let used: Vec<&String> = mods.iter().flat_map(|m| &m.on).collect();
    let needed = mods.iter().filter(|m| !m.on.is_empty());
    let mut missing: Vec<String> = Vec::new();
    for need in needed.flat_map(|m| &m.requires) {
        // An item with several mods may need one of its own.
        if !used.contains(&need) && !missing.contains(need) {
            missing.push(need.clone());
        }
    }
    missing
}

impl Mod {
    /// Takes what the files say instead of the description, and keeps what is used if it exists.
    fn learn(&mut self, ids: Vec<String>, maps: Vec<String>) -> bool {
        let before = (self.on.clone(), self.maps.clone());
        self.seen = true;
        if !ids.is_empty() {
            self.on.retain(|id| ids.contains(id));
            if self.on.is_empty() && (!before.0.is_empty() || self.ids.is_empty()) {
                self.on.push(ids[0].clone());
            }
            self.ids = ids;
        }
        self.maps = maps;
        before != (self.on.clone(), self.maps.clone())
    }
}

impl Game {
    pub fn is_zomboid(&self) -> bool {
        self.doc.kind == KIND
    }
}

impl Games {
    pub(crate) fn zomboid_options() -> Value {
        json!({"presets": PRESETS})
    }

    pub(crate) async fn create_zomboid(&self, draft: Draft) -> Reply<Game> {
        let name = steam::check_name(&draft.name)?;
        check_password(&draft.password)?;
        check_players(draft.max_players)?;
        check_preset(&draft.preset)?;
        let place = Place {
            machine: draft.machine_id,
            memory_bytes: draft.memory_bytes,
            port: draft.port,
            networks: draft.networks,
        };
        let doc = Doc {
            playit: draft.playit,
            world: "jadro".into(),
            max_players: draft.max_players,
            zomboid: Some(Zomboid {
                password: draft.password,
                admin_password: uuid::Uuid::new_v4().simple().to_string()[..16].to_owned(),
                preset: draft.preset,
                ..Default::default()
            }),
            ..Default::default()
        };
        let title = steam::title(KIND).ok_or_else(Fault::internal)?;
        self.create_steam(title, name, place, doc).await
    }

    pub(crate) async fn ready_zomboid(&self, game: &Game) -> Reply<()> {
        let rules = game.doc.zomboid.clone().unwrap_or_default();
        let before = self.read(game, INI).await?.unwrap_or_default();
        let mut text = String::from_utf8_lossy(&before).into_owned();
        for (key, value) in own(game) {
            text = put(&text, key, &value);
        }
        if text.as_bytes() != before {
            self.write(game, INI, text.as_bytes()).await?;
        }
        // The container takes the preset from the game's files if the server has no settings yet.
        self.write(game, ".jadro/preset", rules.preset.as_bytes())
            .await?;
        let arguments = format!(
            "-servername\njadro\n-adminusername\nadmin\n-adminpassword\n{}\n",
            rules.admin_password
        );
        self.write(game, ".jadro/arguments", arguments.as_bytes())
            .await?;
        if rules.restart {
            self.change(&game.id, |g| {
                g.doc.zomboid.get_or_insert_default().restart = false
            })
            .await?;
        }
        Ok(())
    }

    async fn settings_file(&self, game: &Game, path: &str) -> Reply<Option<String>> {
        if game.doc.image.is_empty() {
            return Ok(None);
        }
        let data = self.read(game, path).await?;
        Ok(data.map(|d| String::from_utf8_lossy(&d).into_owned()))
    }

    pub(crate) async fn zomboid_settings(&self, game: &Game) -> Reply<Value> {
        let rules = game.doc.zomboid.clone().unwrap_or_default();
        let (ini, lua) = tokio::try_join!(
            self.settings_file(game, INI),
            self.settings_file(game, SANDBOX)
        )?;
        // Before the first start there is at most what Jadro wrote itself.
        let ready = lua.is_some();
        let server = ini.filter(|_| ready).map(|t| shown(files::server(&t)));
        let sandbox = lua.map(|t| files::sandbox(&t));
        Ok(json!({
            "revision": game.revision, "password": rules.password, "max_players": game.doc.max_players,
            "admin_password": rules.admin_password, "preset": rules.preset, "ready": ready,
            "server": server.unwrap_or_default(), "sandbox": sandbox.unwrap_or_default(),
            "options": Self::zomboid_options(),
        }))
    }

    /// They count from the next start; the server doesn't write these files while it runs.
    pub(crate) async fn set_zomboid(&self, game: &Game, change: Change) -> Reply<Game> {
        if change.revision != game.revision {
            return Err(stale());
        }
        check_password(&change.password)?;
        check_players(change.max_players)?;
        crate::playit::check_change(game, |doc| {
            doc.zomboid.get_or_insert_default().password = change.password.clone();
        })?;
        let _busy = self.claim(&game.id, "saving")?;
        let mut writes = Vec::new();
        for (path, values, lua) in [
            (INI, &change.server, false),
            (SANDBOX, &change.sandbox, true),
        ] {
            if values.is_empty() {
                continue;
            }
            let text = self.settings_file(game, path).await?.ok_or_else(|| {
                Fault::conflict("These settings exist after the server's first start")
            })?;
            let known = if lua {
                files::sandbox(&text)
            } else {
                shown(files::server(&text))
            };
            let next = files::change(&text, &known, lua, values.iter()).map_err(Fault::invalid)?;
            writes.push((path, next));
        }
        for (path, text) in writes {
            self.write(game, path, text.as_bytes()).await?;
        }
        self.change(&game.id, |g| {
            g.doc.max_players = change.max_players;
            g.doc.zomboid.get_or_insert_default().password = change.password;
        })
        .await
    }

    /// Throws the world away, after a backup, and starts over with a preset.
    pub(crate) async fn restart_zomboid(&self, id: &str, preset: &str) -> Reply<()> {
        check_preset(preset)?;
        let game = self.find(id).await?;
        if self.running(&game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        if self.entry(&game, SAVES).await?.is_some() {
            self.back_up(&game, "new_world").await?;
            self.remove(&game, vec![SAVES.into()]).await?;
        }
        if self.entry(&game, SANDBOX).await?.is_some() {
            self.remove(&game, vec![SANDBOX.into()]).await?;
        }
        self.change(id, |g| {
            g.doc.zomboid.get_or_insert_default().preset = preset.into()
        })
        .await
        .map(drop)
    }

    // ---- Mods ----

    pub(crate) async fn zomboid_search(&self, words: &str) -> Reply<Vec<Value>> {
        self.search_workshop(GAME, words).await
    }

    pub(crate) async fn zomboid_mods(&self, game: &Game) -> Reply<Value> {
        let rules = game.doc.zomboid.clone().unwrap_or_default();
        let ids: Vec<u64> = rules.mods.iter().map(|m| m.id).collect();
        // Without Steam the names Jadro kept will do.
        let details = self.workshop_details(&ids, GAME).await.unwrap_or_default();
        let items: Vec<Value> = rules
            .mods
            .iter()
            .map(|m| {
                let own = m.id.to_string();
                let row = details
                    .iter()
                    .map(|r| self.describe_mod(r))
                    .find(|r| r["id"] == own.as_str());
                let mut row = row.unwrap_or_else(|| json!({"id": own, "name": m.name}));
                row["mods"] = json!(m.ids);
                row["on"] = json!(m.on);
                row["maps"] = json!(m.maps);
                row["downloaded"] = m.seen.into();
                row
            })
            .collect();
        Ok(
            json!({"revision": game.revision, "items": items, "restart": rules.restart,
            "missing": missing(&rules.mods)}),
        )
    }

    pub(crate) async fn add_zomboid_mods(&self, game: &Game, text: &str) -> Reply<Game> {
        let ids = self
            .resolve_workshop(text, GAME, MOST_MODS, "Project Zomboid")
            .await?;
        let ids = self.with_required(ids).await;
        let details = self.workshop_details(&ids, GAME).await?;
        let new: Vec<Mod> = details
            .iter()
            .filter_map(|row| {
                let id = row["publishedfileid"].as_str()?.parse().ok()?;
                let (ids, maps) = named(row["description"].as_str().unwrap_or_default());
                Some(Mod {
                    id,
                    name: row["title"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(120)
                        .collect(),
                    // Several are usually variants that don't work together.
                    on: ids.iter().take(1).cloned().collect(),
                    ids,
                    maps,
                    ..Default::default()
                })
            })
            .collect();
        let running = self.running(game);
        let next = self
            .change(&game.id, |g| {
                let rules = g.doc.zomboid.get_or_insert_default();
                for item in new {
                    if rules.mods.len() < MOST_MODS && !rules.mods.iter().any(|m| m.id == item.id) {
                        rules.mods.push(item);
                        rules.restart = running;
                    }
                }
            })
            .await?;
        Ok(next)
    }

    /// The items and what they require, as their pages say. A server ignores a mod whose
    /// requirements are missing.
    async fn with_required(&self, ids: Vec<u64>) -> Vec<u64> {
        let mut all = ids;
        let mut next = 0;
        while next < all.len() && all.len() < MOST_MODS {
            let url = format!(
                "https://steamcommunity.com/sharedfiles/filedetails/?id={}",
                all[next]
            );
            // Without the page the mod itself can still be added; what is missing is shown later.
            let page = self.web.page(&url, 4 << 20).await.unwrap_or_default();
            for id in required(&page) {
                if !all.contains(&id) {
                    all.push(id);
                }
            }
            next += 1;
        }
        all
    }

    /// The new order and choice. What is left out is no longer used.
    pub(crate) async fn set_zomboid_mods(&self, game: &Game, wanted: Mods) -> Reply<Game> {
        if wanted.revision != game.revision {
            return Err(stale());
        }
        let old = game.doc.zomboid.clone().unwrap_or_default().mods;
        let mut next: Vec<Mod> = Vec::new();
        for choice in wanted.mods {
            let item = old
                .iter()
                .find(|m| m.id.to_string() == choice.id)
                .filter(|m| !next.iter().any(|n| n.id == m.id))
                .ok_or_else(|| Fault::invalid("The list of mods is invalid"))?;
            let mut item = item.clone();
            for id in &choice.on {
                if !part(id) {
                    return Err(Fault::invalid("A Mod ID is invalid"));
                }
                // Some descriptions don't name it, so it can be typed until the files are there.
                if !item.ids.contains(id) {
                    if item.seen {
                        return Err(Fault::invalid(format!("“{}” has no mod “{id}”", item.name)));
                    }
                    item.ids.push(id.clone());
                }
            }
            item.on = choice.on;
            next.push(item);
        }
        let running = self.running(game);
        self.change(&game.id, |g| {
            let rules = g.doc.zomboid.get_or_insert_default();
            rules.restart |= running && rules.mods != next;
            rules.mods = next;
        })
        .await
    }

    /// Once the server is up, its mods are downloaded, and their files say what is in them.
    async fn learn_mods(&self, game: &Game) -> Reply<()> {
        let entries = self.list(game, WORKSHOP, 7).await?;
        let paths = entries.into_iter().map(|e| (e.path, e.folder));
        let found = inside(paths, &game.doc.version);
        let mods = game.doc.zomboid.clone().unwrap_or_default().mods;
        let mut learned = Vec::new();
        for item in mods.iter().filter(|m| !m.seen) {
            let Some((infos, maps)) = found.get(&item.id) else {
                continue;
            };
            let (mut ids, mut requires) = (Vec::new(), Vec::new());
            for path in infos.iter().take(40) {
                let data = self.read(game, path).await?.unwrap_or_default();
                if let Some((id, needs)) = info(&String::from_utf8_lossy(&data))
                    && !ids.contains(&id)
                {
                    ids.push(id);
                    requires.extend(needs);
                }
            }
            learned.push((item.id, ids, maps.clone(), requires));
        }
        if learned.is_empty() {
            return Ok(());
        }
        self.change(&game.id, |g| {
            let rules = g.doc.zomboid.get_or_insert_default();
            for (id, ids, maps, requires) in learned {
                if let Some(item) = rules.mods.iter_mut().find(|m| m.id == id) {
                    rules.restart |= item.learn(ids, maps);
                    item.requires = requires;
                }
            }
        })
        .await
        .map(drop)
    }

    /// Keeps the version, and looks into mods that are new. Called while the server is up.
    pub(crate) async fn note_zomboid(&self, game: &Game, status: &Value) {
        let version = status["version"].as_str().unwrap_or(&game.doc.version);
        if version != game.doc.version {
            let version = version.chars().take(32).collect();
            if let Err(fault) = self.change(&game.id, |g| g.doc.version = version).await {
                tracing::warn!(error = %fault.message, "cannot keep Zomboid's version");
            }
        }
        let mods = game.doc.zomboid.as_ref().map(|z| z.mods.as_slice());
        // A mod added while the server runs comes with its next start.
        let fresh = mods.unwrap_or_default().iter().any(|m| !m.seen);
        if !fresh || !lock(&self.learning).insert(game.id.clone()) {
            return;
        }
        let (games, game) = (self.clone(), game.clone());
        tokio::spawn(async move {
            if let Err(fault) = games.learn_mods(&game).await {
                tracing::warn!(error = %fault.message, "cannot look into Zomboid's mods");
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            lock(&games.learning).remove(&game.id);
        });
    }

    // ---- Players ----

    /// The server keeps accounts, roles and bans in a database of its own.
    pub(crate) async fn zomboid_players(&self, game: &Game) -> Reply<Vec<Value>> {
        let mut players = BTreeMap::<String, Value>::new();
        let row = |name: &str, steam: &str| {
            json!({"uuid":name,"name":name,"steam_id":steam,"online":false,"operator":false,
                "whitelisted":false,"banned":false,"last_seen_at":null})
        };
        if !game.doc.image.is_empty()
            && let Some(data) = self.read(game, PLAYERS).await?
        {
            let scratch = Scratch::new(&self.root)?;
            let file = scratch.0.join("players.db");
            tokio::fs::write(&file, data)
                .await
                .map_err(|_| Fault::internal())?;
            match accounts(&file).await {
                Ok((known, banned)) => {
                    for (name, steam, role) in known {
                        if name == "admin" && steam.is_empty() {
                            continue;
                        }
                        let mut player = row(&name, &steam);
                        player["operator"] = (role == "admin").into();
                        player["banned"] = (role == "banned" || banned.contains(&steam)).into();
                        players.insert(name, player);
                    }
                    for steam in banned {
                        if !players.values().any(|p| p["steam_id"] == steam.as_str()) {
                            let mut player = row(&steam, &steam);
                            player["banned"] = true.into();
                            players.insert(steam, player);
                        }
                    }
                }
                // The server may have been writing it just then.
                Err(error) => tracing::warn!(%error, "cannot read Zomboid's players"),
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
                let player = players
                    .entry(name.to_owned())
                    .or_insert_with(|| row(name, id));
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

    pub(crate) async fn act_in_zomboid(&self, game: &Game, who: &str, action: &str) -> Reply<()> {
        let who = who.trim();
        if !account(who) {
            return Err(Fault::invalid("Enter the player's name or Steam ID"));
        }
        if !self.running(game) {
            return Err(Fault::conflict(
                "Start the server first. It takes changes to players only while it runs",
            ));
        }
        let players = self.zomboid_players(game).await?;
        let steam = players
            .iter()
            .find(|p| p["name"] == who)
            .and_then(|p| p["steam_id"].as_str())
            .filter(|s| valid_steam_id(s))
            .or(valid_steam_id(who).then_some(who));
        let commands = match (action, steam) {
            ("op", _) => vec![format!("setaccesslevel \"{who}\" \"admin\"")],
            ("deop", _) => vec![format!("setaccesslevel \"{who}\" \"user\"")],
            ("kick", _) => vec![format!("kick \"{who}\"")],
            // A ban of the Steam account can't be avoided with another name.
            ("ban", Some(id)) => vec![format!("banid {id}"), format!("kick \"{who}\"")],
            ("ban", None) => vec![format!("banuser \"{who}\"")],
            ("pardon", Some(id)) => vec![format!("unbanid {id}")],
            ("pardon", None) => vec![format!("unbanuser \"{who}\"")],
            _ => return Err(Fault::invalid("Unknown action")),
        };
        for command in commands {
            self.command(game, &command).await?;
        }
        Ok(())
    }

    // ---- The world ----

    pub(crate) async fn zomboid_worlds(&self, game: &Game) -> Reply<Vec<Value>> {
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        let Some(entry) = self.entry(game, SAVES).await? else {
            return Ok(Vec::new());
        };
        let size = self.zomboid_size(game).await?;
        self.measured(&game.id, size);
        Ok(vec![
            json!({"name":game.doc.world,"active":true,"size_bytes":size,"seed":null,
                "last_played_at":entry.modified}),
        ])
    }

    pub(crate) async fn take_zomboid_world(&self, game: &Game) -> Reply<crate::files::Ready> {
        let _busy = self.claim(&game.id, "backing up")?;
        if self.running(game) {
            self.quiet(game).await?;
        }
        let paths = vec![SAVES.to_owned()];
        self.zipped(game, paths, "Saves/Multiplayer/".into(), "zomboid-world")
            .await
    }

    pub(crate) async fn zomboid_size(&self, game: &Game) -> Reply<u64> {
        let path = SAVES.to_owned();
        let data = self.files(game, FileCall::Size { path }).await?;
        String::from_utf8_lossy(&data)
            .trim()
            .parse()
            .map_err(|_| Fault::internal())
    }
}

fn stale() -> Fault {
    Fault::conflict("The server changed meanwhile. Reload and try again")
}

type Accounts = (Vec<(String, String, String)>, Vec<String>);

/// Name, Steam ID and role of each account, and the banned Steam IDs.
async fn accounts(file: &std::path::Path) -> sqlx::Result<Accounts> {
    let options = SqliteConnectOptions::new().filename(file);
    let mut db = sqlx::SqliteConnection::connect_with(&options).await?;
    let known = sqlx::query_as(
        "SELECT w.username, coalesce(w.steamid,''), coalesce(r.name,'') FROM whitelist w \
         LEFT JOIN role r ON r.id=w.role WHERE w.username IS NOT NULL LIMIT 5000",
    )
    .fetch_all(&mut db)
    .await?;
    let banned = sqlx::query_scalar("SELECT steamid FROM bannedid LIMIT 5000")
        .fetch_all(&mut db)
        .await?;
    db.close().await?;
    Ok((known, banned))
}

/// What the running server writes all the time.
pub(crate) fn played(path: &str) -> bool {
    matches!(path.split('/').next(), Some("Saves" | "db"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(rules: Zomboid) -> Game {
        Game {
            id: "a".into(),
            machine: "m".into(),
            name: "Knox".into(),
            port: 16261,
            revision: 1,
            doc: Doc {
                kind: KIND.into(),
                max_players: 8,
                zomboid: Some(rules),
                ..Default::default()
            },
        }
    }

    #[test]
    fn jadros_settings_keep_the_rest_of_the_file() {
        let item = |id, on: &str, map: &str| Mod {
            id,
            on: vec![on.into()],
            maps: vec![map.into()],
            ..Default::default()
        };
        let unused = Mod {
            id: 3,
            maps: vec!["Nowhere".into()],
            ..Default::default()
        };
        let game = game(Zomboid {
            password: "1234".into(),
            mods: vec![item(1, "One", "Fort"), item(2, "Two", "Lake"), unused],
            ..Default::default()
        });
        let mut text = "# Note\nPVP=true\n\nPassword=old\nMods=\n".to_owned();
        for (key, value) in own(&game) {
            text = put(&text, key, &value);
        }
        assert!(text.starts_with("# Note\nPVP=true\n\nPassword=1234\nMods=\\One;\\Two\n"));
        assert!(text.contains("\nWorkshopItems=1;2;3\n"));
        assert!(text.contains("\nMap=Fort;Lake;Muldraugh, KY\n"));
        assert!(text.contains("\nPublicName=Knox\n"));
    }

    #[test]
    fn descriptions_name_mods_and_maps() {
        let text = "Great mod: yes\r\n[b]Workshop ID:[/b] 12\r\n[b]Mod ID:[/b] One\r\nMod ID: \\Two\r\n\
            Mod ID: One\r\nMap Folder: Fort Knox\r\nMod ID: a;b";
        assert_eq!(
            named(text),
            (vec!["One".into(), "Two".into()], vec!["Fort Knox".into()])
        );
    }

    #[test]
    fn downloaded_files_say_what_is_inside() {
        let at = |p: &str| format!("{WORKSHOP}/{p}");
        let paths = [
            (at("12/mods/A b/mod.info"), false),
            (at("12/mods/A b/42.19/mod.info"), false),
            (at("12/mods/A b/42.20.1/mod.info"), false),
            (at("12/mods/A b/43/mod.info"), false),
            (at("12/mods/B/mod.info"), false),
            (at("12/mods/B/42/media/maps/Fort"), true),
            (at("12/mods/B/42/media/maps/Fort/mod.info"), false),
            (at("x/mods/A/mod.info"), false),
        ];
        let found = inside(paths.into_iter(), "42.23.0");
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[&12].0,
            [at("12/mods/A b/42.20.1/mod.info"), at("12/mods/B/mod.info")]
        );
        assert_eq!(found[&12].1, ["Fort"]);
        let (id, requires) = info("name=A\r\nid=One\r\nrequire=\\Two,\\Three,\r\n").unwrap();
        assert_eq!((id.as_str(), requires.len()), ("One", 2));
        let mods = [
            Mod {
                on: vec!["One".into(), "Two".into()],
                requires,
                ..Default::default()
            },
            Mod {
                requires: vec!["Four".into()],
                ..Default::default()
            },
        ];
        assert_eq!(missing(&mods), ["Three"]);
        let page = r#"<a href="https://steamcommunity.com/workshop/filedetails/?id=7" target="_blank">
            <div class="requiredItem">A</div></a><a href="?filedetails/?id=8">other</a>"#;
        assert_eq!(required(page), [7]);

        let mut item = Mod {
            on: vec!["Guess".into()],
            ids: vec!["Guess".into()],
            ..Default::default()
        };
        assert!(item.learn(vec!["One".into(), "Two".into()], vec![]));
        assert_eq!(item.on, ["One"]);
        assert!(!item.learn(vec!["One".into(), "Two".into()], vec![]));
        item.on.clear();
        assert!(!item.learn(vec!["One".into()], vec![]), "it was turned off");
        assert!(item.on.is_empty());
    }

    #[test]
    fn names_cant_leave_their_quotation_marks() {
        assert!(account("Red Axe") && account("76561190000000001"));
        assert!(!account("a\" \"admin") && !account("a\nquit") && !account(""));
        assert!(check_password("").is_ok() && check_password("a\nPVP=false").is_err());
        assert!(played("Saves/x") && played("db") && !played("Server/jadro.ini"));
    }
}
