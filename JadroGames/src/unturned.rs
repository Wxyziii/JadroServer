//! Unturned. Its server runs `Commands.dat` at its start, which Jadro writes, and keeps the rest of
//! its settings in `Config.txt`. It downloads its Workshop mods itself, with what they require, and
//! players get them when they join. There is a world for each map that was played.

use crate::{
    Doc, Game, Games, lock,
    steam::{self, Place},
    unturned_files::{self as files, List},
};
use jadro_containers::contract::{FileCall, valid_steam_id};
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub const KIND: &str = "unturned";
/// The game itself on Steam, which its Workshop belongs to.
const GAME: u64 = 304930;
const CONFIG: &str = "Config.txt";
const COMMANDS: &str = "Server/Commands.dat";
const DOWNLOADS: &str = "WorkshopDownloadConfig.json";
const WORKSHOP: &str = ".jadro/workshop/content/304930";
const WORLDS: &str = "Level";
const PLAYERS: &str = "Players";
const MOST_MODS: usize = 200;
/// The server saves only when it stops or is told to.
const SAVE_EVERY: Duration = Duration::from_secs(600);
const MODES: [&str; 3] = ["Easy", "Normal", "Hard"];
const VIEWS: [&str; 4] = ["First", "Third", "Both", "Vehicle"];
/// Maps that come with the game.
const MAPS: [&str; 9] = [
    "PEI",
    "Washington",
    "Yukon",
    "Russia",
    "Germany",
    "Alpha Valley",
    "Destruction",
    "Monolith",
    "Paintball_Arena_0",
];
/// Maps its makers picked, with their place in the Workshop.
const CURATED: [(&str, u64); 25] = [
    ("A6 Polaris", 2898548949),
    ("Arid", 2683620106),
    ("Athens Arena", 1454125991),
    ("Belgium", 1727125581),
    ("Buak", 3000549606),
    ("Bunker Arena", 1257784170),
    ("California", 1905768396),
    ("California2", 3707778928),
    ("Canyon Arena", 1850209768),
    ("Carpat", 1497352180),
    ("Cyprus Arena", 1647991167),
    ("Cyprus Survival", 1647986053),
    ("Dango", 1850228333),
    ("Easter Island", 1983200271),
    ("Elver", 2136497468),
    ("Escalation", 3251926587),
    ("France", 1975500516),
    ("Greece", 1702240229),
    ("Hawaii", 1753134636),
    ("Ireland", 1411633953),
    ("Kuwait", 2483365750),
    ("PEI Arena", 2396897717),
    ("Rio de Janeiro", 3416057692),
    ("Rio (Original)", 1821848824),
    ("Washington Arena", 2404652624),
];

/// How it is played, as far as it isn't in the game's own settings file.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Rules {
    pub map: String,
    /// Empty lets everyone in who reaches the server or has its code.
    pub password: String,
    pub mode: String,
    pub perspective: String,
    pub pvp: bool,
    /// Admins can use commands such as `give`.
    pub cheats: bool,
    pub welcome: String,
    /// Only players on the allowed list can join.
    pub allowed_only: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            map: MAPS[0].into(),
            password: String::new(),
            mode: "Normal".into(),
            perspective: "Both".into(),
            pvp: true,
            cheats: false,
            welcome: String::new(),
            allowed_only: false,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Unturned {
    pub rules: Rules,
    /// Steam's login token for the server. With it players can join by address from outside the
    /// home network, and the code stays the same. It is never shown.
    pub token: String,
    pub mods: Vec<Mod>,
    /// The mods changed while the server ran, so only its next start uses them.
    pub restart: bool,
    /// Who has played, by Steam ID.
    pub names: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub struct Mod {
    pub id: u64,
    pub name: String,
    /// The maps in it, once it was downloaded.
    pub maps: Vec<String>,
    pub seen: bool,
}

#[derive(Deserialize)]
pub struct Draft {
    name: String,
    machine_id: String,
    memory_bytes: u64,
    port: Option<u16>,
    networks: Vec<String>,
    rules: Rules,
    max_players: u32,
}

#[derive(Deserialize)]
pub struct Change {
    revision: i64,
    rules: Rules,
    max_players: u32,
    /// A new login token, or an empty one to remove it. Without it the old one stays.
    token: Option<String>,
    #[serde(default)]
    config: BTreeMap<String, String>,
}

#[derive(Deserialize)]
pub struct Mods {
    revision: i64,
    /// The mods that stay, in order.
    mods: Vec<String>,
}

fn stale() -> Fault {
    Fault::conflict("The server changed meanwhile. Reload and try again")
}

/// A line of `Commands.dat`, where a slash starts the next part.
fn check_line(text: &str, most: usize, what: &str) -> Reply<()> {
    if text.chars().count() > most
        || text.trim() != text
        || text.chars().any(|c| c.is_control() || c == '/')
    {
        return Err(Fault::invalid(format!(
            "{what} can have up to {most} characters, without slashes"
        )));
    }
    Ok(())
}

fn check(rules: &Rules, players: u32) -> Reply<()> {
    check_line(&rules.password, 64, "The password")?;
    check_line(&rules.welcome, 200, "The welcome message")?;
    if !(1..=200).contains(&players) {
        return Err(Fault::invalid("A server takes 1 to 200 players"));
    }
    if !MODES.contains(&rules.mode.as_str()) || !VIEWS.contains(&rules.perspective.as_str()) {
        return Err(Fault::invalid("Choose the mode and view from their lists"));
    }
    Ok(())
}

/// The game takes names of 5 to 50 characters.
fn shown_name(name: &str) -> String {
    let name: String = name.chars().take(50).collect();
    let name = name.trim().to_owned();
    if name.encode_utf16().count() < 5 {
        format!("{name} Server")
    } else {
        name
    }
}

/// Typed into the console, these would do harm.
pub(crate) fn check_command(text: &str) -> Reply<()> {
    let word = text.trim().trim_start_matches('/');
    let word = word.split([' ', '/']).next().unwrap_or_default();
    if word.eq_ignore_ascii_case("ban") {
        return Err(Fault::invalid(
            "The game's own ban also blocks the address, which players can share here. Ban the player under Players instead",
        ));
    }
    if word.eq_ignore_ascii_case("shutdown") {
        return Err(Fault::invalid(
            "Use Stop instead. After this command the server would start again",
        ));
    }
    Ok(())
}

/// What Jadro decides in `Commands.dat`.
fn commands(game: &Game) -> Vec<(&'static str, Option<String>)> {
    let own = game.doc.unturned.clone().unwrap_or_default();
    let rules = own.rules;
    let text = |t: String| (!t.is_empty()).then_some(t);
    let flag = |on: bool| on.then(String::new);
    vec![
        ("Name", Some(shown_name(&game.name))),
        ("Map", Some(rules.map)),
        ("Port", Some(game.port.to_string())),
        ("MaxPlayers", Some(game.doc.max_players.to_string())),
        ("Mode", Some(rules.mode)),
        ("Perspective", Some(rules.perspective)),
        ("Password", text(rules.password)),
        ("Welcome", text(rules.welcome)),
        ("PvE", flag(!rules.pvp)),
        ("Cheats", flag(rules.cheats)),
        ("Whitelisted", flag(rules.allowed_only)),
        ("GSLT", text(own.token)),
    ]
}

/// Which mods the server downloads. It mustn't stop by itself for their updates; they come with the
/// next start.
fn downloads(old: &[u8], mods: &[Mod]) -> Value {
    let mut file = match serde_json::from_slice(old) {
        Ok(Value::Object(map)) => Value::Object(map),
        _ => json!({"Ignore_Children_File_IDs": [], "Query_Cache_Max_Age_Seconds": 600,
            "Max_Query_Retries": 2, "Use_Cached_Downloads": true}),
    };
    file["File_IDs"] = mods.iter().map(|m| m.id).collect();
    file["Should_Monitor_Updates"] = false.into();
    file
}

/// The maps in the downloaded items: folders beside a `Map.meta`.
fn maps_in(paths: &[(String, bool)]) -> BTreeMap<u64, Vec<String>> {
    let parts = |path: &str| {
        let (id, name) = path
            .strip_prefix(WORKSHOP)?
            .strip_prefix('/')?
            .split_once('/')?;
        Some((id.parse::<u64>().ok()?, name.to_owned()))
    };
    let mut found = BTreeMap::<u64, Vec<String>>::new();
    let inside: Vec<_> = paths
        .iter()
        .filter_map(|(path, folder)| Some((parts(path)?, *folder)))
        .collect();
    for ((id, _), _) in &inside {
        found.entry(*id).or_default();
    }
    for ((id, name), _) in inside.iter().filter(|(_, folder)| *folder) {
        let map = |((i, n), _): &((u64, String), bool)| i == id && n == "Map.meta";
        if inside.iter().any(map) {
            found.entry(*id).or_default().push(name.clone());
        }
    }
    found
}

/// Workshop items that hold a map as far as is known, before or after the download.
fn item_of(map: &str, mods: &[Mod]) -> Option<u64> {
    mods.iter()
        .find(|m| m.maps.iter().any(|n| n == map))
        .map(|m| m.id)
        .or_else(|| CURATED.iter().find(|c| c.0 == map).map(|c| c.1))
}

/// Adds the item a map comes in, if the server lacks it.
fn bring(own: &mut Unturned, map: &str) -> Reply<bool> {
    if MAPS.contains(&map) {
        return Ok(false);
    }
    let id = item_of(map, &own.mods).ok_or_else(|| {
        Fault::invalid(
            "Choose a map from the list. A map from the Workshop is added as a mod first",
        )
    })?;
    if own.mods.iter().any(|m| m.id == id) {
        return Ok(false);
    }
    own.mods.push(Mod {
        id,
        name: map.into(),
        maps: vec![map.into()],
        seen: false,
    });
    Ok(true)
}

/// Every map that can be chosen.
fn choices(own: &Unturned) -> Vec<Value> {
    let built_in = MAPS.iter().map(|m| json!({"name": m, "source": "game"}));
    let added = own.mods.iter().flat_map(|m| {
        m.maps
            .iter()
            .map(|name| json!({"name": name, "source": "mod"}))
    });
    let curated = CURATED
        .iter()
        .filter(|(_, id)| !own.mods.iter().any(|m| m.id == *id && !m.maps.is_empty()))
        .map(|(name, _)| json!({"name": name, "source": "workshop"}));
    built_in.chain(added).chain(curated).collect()
}

impl Mod {
    fn learn(&mut self, maps: Vec<String>) {
        self.maps = maps;
        self.seen = true;
    }
}

impl Game {
    pub fn is_unturned(&self) -> bool {
        self.doc.kind == KIND
    }
}

impl Games {
    pub(crate) fn unturned_options() -> Value {
        json!({"modes": MODES, "perspectives": VIEWS, "maps": choices(&Unturned::default())})
    }

    pub(crate) async fn create_unturned(&self, draft: Draft) -> Reply<Game> {
        let name = steam::check_name(&draft.name)?;
        check(&draft.rules, draft.max_players)?;
        let mut own = Unturned::default();
        bring(&mut own, &draft.rules.map)?;
        own.rules = draft.rules;
        let place = Place {
            machine: draft.machine_id,
            memory_bytes: draft.memory_bytes,
            port: draft.port,
            networks: draft.networks,
        };
        let doc = Doc {
            world: own.rules.map.clone(),
            max_players: draft.max_players,
            unturned: Some(own),
            ..Default::default()
        };
        let title = steam::title(KIND).ok_or_else(Fault::internal)?;
        self.create_steam(title, name, place, doc).await
    }

    pub(crate) async fn ready_unturned(&self, game: &Game) -> Reply<()> {
        let own = game.doc.unturned.clone().unwrap_or_default();
        let old = self.read(game, COMMANDS).await?.unwrap_or_default();
        let next = files::commands(&String::from_utf8_lossy(&old), &commands(game));
        if next.as_bytes() != old {
            self.write(game, COMMANDS, next.as_bytes()).await?;
        }
        let old = self.read(game, DOWNLOADS).await?.unwrap_or_default();
        let next = serde_json::to_vec_pretty(&downloads(&old, &own.mods))
            .map_err(|_| Fault::internal())?;
        self.write(game, DOWNLOADS, &next).await?;
        if own.restart {
            self.change(&game.id, |g| {
                g.doc.unturned.get_or_insert_default().restart = false
            })
            .await?;
        }
        Ok(())
    }

    async fn unturned_config(&self, game: &Game) -> Reply<Option<String>> {
        if game.doc.image.is_empty() {
            return Ok(None);
        }
        let data = self.read(game, CONFIG).await?;
        Ok(data.map(|d| String::from_utf8_lossy(&d).into_owned()))
    }

    pub(crate) async fn unturned_settings(&self, game: &Game) -> Reply<Value> {
        let own = game.doc.unturned.clone().unwrap_or_default();
        let config = self.unturned_config(game).await?;
        let settings = config.map(|t| files::config(&t, &own.rules.mode));
        Ok(json!({
            "revision": game.revision, "rules": own.rules, "max_players": game.doc.max_players,
            "token": !own.token.is_empty(), "ready": settings.is_some(),
            "config": settings.unwrap_or_default(), "maps": choices(&own),
            "options": Self::unturned_options(),
        }))
    }

    /// They count from the next start; the server reads its files only then.
    pub(crate) async fn set_unturned(&self, game: &Game, change: Change) -> Reply<Game> {
        if change.revision != game.revision {
            return Err(stale());
        }
        check(&change.rules, change.max_players)?;
        let token = change.token.map(|t| t.trim().to_owned());
        if let Some(token) = &token
            && !token.is_empty()
            && (token.len() != 32 || !token.bytes().all(|b| b.is_ascii_alphanumeric()))
        {
            return Err(Fault::invalid(
                "A login token has 32 letters and digits. Make one for the app 304930",
            ));
        }
        crate::playit::check_change(game, |doc| {
            let own = doc.unturned.get_or_insert_default();
            own.rules.password.clone_from(&change.rules.password);
            own.rules.allowed_only = change.rules.allowed_only;
            if let Some(token) = &token {
                own.token.clone_from(token);
            }
        })?;
        let mut own = game.doc.unturned.clone().unwrap_or_default();
        let added = bring(&mut own, &change.rules.map)?;
        let _busy = self.claim(&game.id, "saving")?;
        if !change.config.is_empty() {
            let text = self.unturned_config(game).await?.ok_or_else(|| {
                Fault::conflict("These settings exist after the server's first start")
            })?;
            let known = files::config(&text, &change.rules.mode);
            let next = files::change(&text, &known, &change.config).map_err(Fault::invalid)?;
            self.write(game, CONFIG, next.as_bytes()).await?;
        }
        let running = self.running(game);
        self.change(&game.id, |g| {
            g.doc.max_players = change.max_players;
            g.doc.world = change.rules.map.clone();
            let kept = g.doc.unturned.get_or_insert_default();
            kept.mods = own.mods;
            kept.rules = change.rules;
            kept.restart |= added && running;
            if let Some(token) = token {
                kept.token = token;
            }
        })
        .await
    }

    // ---- Mods ----

    pub(crate) async fn unturned_search(&self, words: &str) -> Reply<Vec<Value>> {
        self.search_workshop(GAME, words).await
    }

    pub(crate) async fn unturned_mods(&self, game: &Game) -> Reply<Value> {
        let own = game.doc.unturned.clone().unwrap_or_default();
        let ids: Vec<u64> = own.mods.iter().map(|m| m.id).collect();
        // Without Steam the names Jadro kept will do.
        let details = self.workshop_details(&ids, GAME).await.unwrap_or_default();
        let details: Vec<Value> = details.iter().map(|r| self.describe_mod(r)).collect();
        let items: Vec<Value> = own
            .mods
            .iter()
            .map(|m| {
                let id = m.id.to_string();
                let row = details.iter().find(|r| r["id"] == id.as_str()).cloned();
                let mut row = row.unwrap_or_else(|| json!({"id": id, "name": m.name}));
                row["maps"] = json!(m.maps);
                row["downloaded"] = m.seen.into();
                row
            })
            .collect();
        Ok(json!({"revision": game.revision, "items": items, "restart": own.restart}))
    }

    pub(crate) async fn add_unturned_mods(&self, game: &Game, text: &str) -> Reply<Game> {
        let ids = self
            .resolve_workshop(text, GAME, MOST_MODS, "Unturned")
            .await?;
        let details = self.workshop_details(&ids, GAME).await?;
        let running = self.running(game);
        self.change(&game.id, |g| {
            let own = g.doc.unturned.get_or_insert_default();
            for row in &details {
                let id = row["publishedfileid"].as_str().and_then(|i| i.parse().ok());
                let Some(id) = id.filter(|id| !own.mods.iter().any(|m| m.id == *id)) else {
                    continue;
                };
                if own.mods.len() == MOST_MODS {
                    break;
                }
                let name = row["title"].as_str().unwrap_or_default();
                let curated = CURATED.iter().filter(|c| c.1 == id);
                own.mods.push(Mod {
                    id,
                    name: name.chars().take(120).collect(),
                    maps: curated.map(|c| c.0.to_owned()).collect(),
                    seen: false,
                });
                own.restart |= running;
            }
        })
        .await
    }

    /// The new order. What is left out is no longer used.
    pub(crate) async fn set_unturned_mods(&self, game: &Game, wanted: Mods) -> Reply<Game> {
        if wanted.revision != game.revision {
            return Err(stale());
        }
        let own = game.doc.unturned.clone().unwrap_or_default();
        let mut next: Vec<Mod> = Vec::new();
        for id in wanted.mods {
            let item = own
                .mods
                .iter()
                .find(|m| m.id.to_string() == id)
                .filter(|m| !next.iter().any(|n| n.id == m.id))
                .ok_or_else(|| Fault::invalid("The list of mods is invalid"))?;
            next.push(item.clone());
        }
        let map = &own.rules.map;
        let needed = item_of(map, &own.mods).filter(|_| !MAPS.contains(&map.as_str()));
        if needed.is_some_and(|id| !next.iter().any(|m| m.id == id)) {
            return Err(Fault::conflict(format!(
                "The server plays {map}, which is in this mod. Choose another map first"
            )));
        }
        let running = self.running(game);
        self.change(&game.id, |g| {
            let own = g.doc.unturned.get_or_insert_default();
            own.restart |= running && own.mods != next;
            own.mods = next;
        })
        .await
    }

    /// Once the server is up its mods are downloaded, and their folders say which maps they hold.
    async fn learn_unturned(&self, game: &Game) -> Reply<()> {
        let entries = self.list(game, WORKSHOP, 2).await?;
        let paths: Vec<_> = entries.into_iter().map(|e| (e.path, e.folder)).collect();
        let found = maps_in(&paths);
        self.change(&game.id, |g| {
            let own = g.doc.unturned.get_or_insert_default();
            for item in own.mods.iter_mut().filter(|m| !m.seen) {
                let Some(maps) = found.get(&item.id) else {
                    continue;
                };
                // The folder may be called differently than the map is.
                let named = item.maps.contains(&own.rules.map);
                if named && !maps.contains(&own.rules.map) && !maps.is_empty() {
                    own.rules.map = maps[0].clone();
                    g.doc.world = maps[0].clone();
                    own.restart = true;
                }
                item.learn(maps.clone());
            }
        })
        .await
        .map(drop)
    }

    /// Keeps who played, looks into new mods, and makes the server save. Called while it is up.
    pub(crate) async fn note_unturned(&self, game: &Game, status: &Value) {
        let own = game.doc.unturned.as_ref();
        let version = status["version"].as_str().unwrap_or(&game.doc.version);
        let sample = status["sample"].as_array().into_iter().flatten();
        let new: Vec<(String, String)> = sample
            .filter_map(|p| Some((p["id"].as_str()?.to_owned(), p["name"].as_str()?.to_owned())))
            .filter(|(id, name)| own.and_then(|o| o.names.get(id)) != Some(name))
            .take(50)
            .collect();
        if version != game.doc.version || !new.is_empty() {
            let stored = self.change(&game.id, |g| {
                g.doc.version = version.chars().take(32).collect();
                let names = &mut g.doc.unturned.get_or_insert_default().names;
                if names.len() < 1000 {
                    names.extend(new);
                }
            });
            if let Err(fault) = stored.await {
                tracing::warn!(error = %fault.message, "cannot keep who played Unturned");
            }
        }
        let due = lock(&self.live).get_mut(&game.id).is_some_and(|live| {
            let last = *live.kept.get_or_insert_with(Instant::now);
            let due = last.elapsed() >= SAVE_EVERY;
            if due {
                live.kept = Some(Instant::now());
            }
            due
        });
        if due && let Err(fault) = self.command(game, "Save").await {
            tracing::warn!(error = %fault.message, "cannot make Unturned save");
        }
        let fresh = own.is_some_and(|o| o.mods.iter().any(|m| !m.seen));
        if !fresh || !lock(&self.learning).insert(game.id.clone()) {
            return;
        }
        let (games, game) = (self.clone(), game.clone());
        tokio::spawn(async move {
            if let Err(fault) = games.learn_unturned(&game).await {
                tracing::warn!(error = %fault.message, "cannot look into Unturned's mods");
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
            lock(&games.learning).remove(&game.id);
        });
    }

    // ---- Players ----

    pub(crate) async fn unturned_players(&self, game: &Game) -> Reply<Vec<Value>> {
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        let own = game.doc.unturned.clone().unwrap_or_default();
        let row = |id: &str| {
            let name = own.names.get(id).map_or(id, String::as_str);
            json!({"uuid":id,"name":name,"online":false,"operator":false,"whitelisted":false,
                "banned":false,"last_seen_at":null})
        };
        let mut players: BTreeMap<String, Value> =
            own.names.keys().map(|id| (id.clone(), row(id))).collect();
        let now = chrono::Utc::now().timestamp();
        for (file, list, flag) in [
            ("Adminlist", List::Admins, "operator"),
            ("Blacklist", List::Bans, "banned"),
            ("Whitelist", List::Allowed, "whitelisted"),
        ] {
            let path = format!("Server/{file}.dat");
            let data = self.read(game, &path).await?.unwrap_or_default();
            for id in files::accounts(&data, list, now) {
                let player = players.entry(id.clone()).or_insert_with(|| row(&id));
                player[flag] = true.into();
            }
        }
        if self.running(game) {
            let status = lock(&self.live)
                .get(&game.id)
                .map(|l| l.row["status"].clone())
                .unwrap_or_default();
            for p in status["sample"].as_array().into_iter().flatten() {
                if let (Some(id), Some(name)) = (p["id"].as_str(), p["name"].as_str()) {
                    let player = players.entry(id.to_owned()).or_insert_with(|| row(id));
                    player["name"] = name.into();
                    player["online"] = true.into();
                }
            }
        }
        let mut players: Vec<_> = players.into_values().collect();
        players.sort_by_key(|p| {
            let name = p["name"].as_str().unwrap_or_default().to_lowercase();
            (p["online"] != true, name)
        });
        Ok(players)
    }

    pub(crate) async fn act_in_unturned(&self, game: &Game, id: &str, action: &str) -> Reply<()> {
        let id = id.trim();
        if !valid_steam_id(id) {
            return Err(Fault::invalid("Enter the player's Steam ID, 17 digits"));
        }
        if !self.running(game) {
            return Err(Fault::conflict(
                "Start the server first. It takes changes to players only while it runs",
            ));
        }
        let own = game.doc.unturned.clone().unwrap_or_default();
        let name = own.names.get(id).map_or("player", String::as_str);
        let tag: String = name
            .chars()
            .filter(|c| !c.is_control() && *c != '/')
            .take(30)
            .collect();
        let commands = match action {
            "op" => vec![format!("Admin {id}")],
            "deop" => vec![format!("Unadmin {id}")],
            "kick" => vec![format!("Kick {id}")],
            // A ban of someone who is online also bans the address, which others may share here.
            "ban" => vec![format!("Kick {id}/Banned"), format!("Ban {id}")],
            "pardon" => vec![format!("Unban {id}")],
            "whitelist" => vec![format!("Permit {id}/{tag}")],
            "unwhitelist" => vec![format!("Unpermit {id}")],
            _ => return Err(Fault::invalid("Unknown action")),
        };
        for command in commands {
            self.send_command(game, &command).await?;
        }
        if action != "kick" {
            // It writes its lists only with the world.
            self.quiet(game).await?;
        }
        Ok(())
    }

    // ---- Worlds ----

    /// A map's world and what each player has there.
    async fn unturned_paths(&self, game: &Game, map: &str) -> Reply<Vec<String>> {
        let mut paths = Vec::new();
        if self
            .list(game, WORLDS, 1)
            .await?
            .iter()
            .any(|e| e.folder && e.path == format!("{WORLDS}/{map}"))
        {
            paths.push(format!("{WORLDS}/{map}"));
        }
        let own = |path: &str| path.split('/').nth(2) == Some(map);
        let players = self.list(game, PLAYERS, 2).await?;
        paths.extend(
            players
                .into_iter()
                .filter(|e| e.folder && own(&e.path))
                .map(|e| e.path),
        );
        Ok(paths)
    }

    async fn an_unturned_world(&self, game: &Game, map: &str) -> Reply<Vec<String>> {
        let paths = self.unturned_paths(game, map).await?;
        if map.is_empty() || map.contains('/') || paths.is_empty() {
            return Err(Fault::missing());
        }
        Ok(paths)
    }

    pub(crate) async fn unturned_worlds(&self, game: &Game) -> Reply<Vec<Value>> {
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        let mut worlds = Vec::new();
        for entry in self.list(game, WORLDS, 1).await? {
            let Some(name) = entry.path.strip_prefix("Level/").filter(|_| entry.folder) else {
                continue;
            };
            let size = self.unturned_size_of(game, name).await?;
            let active = name == game.doc.world;
            if active {
                self.measured(&game.id, size);
            }
            worlds.push(
                json!({"name":name,"active":active,"size_bytes":size,"seed":null,
                "last_played_at":entry.modified}),
            );
        }
        Ok(worlds)
    }

    async fn unturned_size_of(&self, game: &Game, map: &str) -> Reply<u64> {
        let path = format!("{WORLDS}/{map}");
        let data = self.files(game, FileCall::Size { path }).await?;
        String::from_utf8_lossy(&data)
            .trim()
            .parse()
            .map_err(|_| Fault::internal())
    }

    pub(crate) async fn unturned_size(&self, game: &Game) -> Reply<u64> {
        self.unturned_size_of(game, &game.doc.world).await
    }

    pub(crate) async fn activate_unturned(&self, game: &Game, map: &str) -> Reply<()> {
        if self.running(game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        let mut own = game.doc.unturned.clone().unwrap_or_default();
        bring(&mut own, map)?;
        self.change(&game.id, |g| {
            g.doc.world = map.into();
            let kept = g.doc.unturned.get_or_insert_default();
            kept.rules.map = map.into();
            kept.mods = own.mods;
        })
        .await
        .map(drop)
    }

    /// Throws a map's world away, after a backup, and plays the map from the beginning.
    pub(crate) async fn restart_unturned(&self, id: &str, map: &str) -> Reply<()> {
        let game = self.find(id).await?;
        if self.running(&game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        // Before anything is thrown away.
        bring(&mut game.doc.unturned.clone().unwrap_or_default(), map)?;
        let paths = self.unturned_paths(&game, map).await?;
        if !paths.is_empty() {
            self.back_up(&game, "new_world").await?;
            self.remove(&game, paths).await?;
        }
        self.activate_unturned(&self.find(id).await?, map).await
    }

    pub(crate) async fn take_unturned_world(
        &self,
        game: &Game,
        map: &str,
    ) -> Reply<crate::files::Ready> {
        self.an_unturned_world(game, map).await?;
        let _busy = self.claim(&game.id, "backing up")?;
        if self.running(game) && map == game.doc.world {
            self.quiet(game).await?;
        }
        let paths = self.an_unturned_world(game, map).await?;
        self.zipped(game, paths, String::new(), map).await
    }

    pub(crate) async fn delete_unturned_world(&self, game: &Game, map: &str) -> Reply<()> {
        if map == game.doc.world {
            return Err(Fault::conflict(
                "The server plays this world. Switch to another map first",
            ));
        }
        let paths = self.an_unturned_world(game, map).await?;
        let _busy = self.claim(&game.id, "saving")?;
        self.remove(game, paths).await
    }
}

/// What the running server writes, or would overwrite when it saves.
pub(crate) fn played(map: &str, path: &str) -> bool {
    let mut parts = path.split('/');
    match parts.next() {
        Some(WORLDS) => parts.next().is_none_or(|m| m == map),
        Some(PLAYERS) => true,
        Some("Server") => parts.next().is_none_or(|f| f.contains("list.dat")),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(own: Unturned) -> Game {
        Game {
            id: "a".into(),
            machine: "m".into(),
            name: "Red".into(),
            port: 27015,
            revision: 1,
            doc: Doc {
                kind: KIND.into(),
                max_players: 8,
                unturned: Some(own),
                ..Default::default()
            },
        }
    }

    #[test]
    fn its_commands_are_what_was_chosen() {
        let own = Unturned {
            rules: Rules {
                password: "let me in".into(),
                pvp: false,
                ..Default::default()
            },
            ..Default::default()
        };
        let text = files::commands("Owner 1\nCheats\nGSLT old\n", &commands(&game(own)));
        assert_eq!(
            text,
            "Name Red Server\nMap PEI\nPort 27015\nMaxPlayers 8\nMode Normal\nPerspective Both\n\
             Password let me in\nPvE\nOwner 1\n"
        );
    }

    #[test]
    fn a_line_cant_hold_more_than_one_command() {
        let with = |password: &str, welcome: &str| {
            let rules = Rules {
                password: password.into(),
                welcome: welcome.into(),
                ..Default::default()
            };
            check(&rules, 8)
        };
        assert!(with("a b", "Hi, all!").is_ok());
        assert!(with("a\nCheats", "").is_err());
        assert!(with("", "a/255/0/0").is_err());
        assert!(check(&Rules::default(), 0).is_err());
        assert!(check_command("Say hi").is_ok());
        assert!(check_command("/shutdown 5").is_err());
        assert!(check_command("ban 1").is_err());
    }

    #[test]
    fn a_map_brings_its_mod() {
        let mut own = Unturned::default();
        assert!(!bring(&mut own, "Washington").unwrap());
        assert!(bring(&mut own, "Hawaii").unwrap());
        assert!(!bring(&mut own, "Hawaii").unwrap());
        assert_eq!(own.mods.len(), 1);
        assert_eq!(own.mods[0].id, 1753134636);
        assert!(bring(&mut own, "Nowhere").is_err());
        own.mods.push(Mod {
            id: 5,
            maps: vec!["Nowhere".into()],
            ..Default::default()
        });
        assert!(!bring(&mut own, "Nowhere").unwrap());
        let all = choices(&own);
        let count = |name: &str| all.iter().filter(|m| m["name"] == name).count();
        assert_eq!((count("Hawaii"), count("Nowhere"), count("PEI")), (1, 1, 1));
    }

    #[test]
    fn finds_the_maps_in_mods() {
        let at = |tail: &str, folder| (format!("{WORKSHOP}/{tail}"), folder);
        let found = maps_in(&[
            at("7", true),
            at("7/Map.meta", false),
            at("7/Hawaii", true),
            at("8", true),
            at("8/Items", true),
            at("8/Object.meta", false),
        ]);
        assert_eq!(found[&7], ["Hawaii"]);
        assert!(found[&8].is_empty());
    }

    #[test]
    fn mods_come_with_a_start() {
        let mods = [Mod {
            id: 7,
            ..Default::default()
        }];
        let file = downloads(br#"{"File_IDs":[1],"Mine":2}"#, &mods);
        assert_eq!(
            file,
            json!({"File_IDs":[7],"Mine":2,"Should_Monitor_Updates":false})
        );
        assert_eq!(downloads(b"", &mods)["Use_Cached_Downloads"], true);
    }

    #[test]
    fn a_running_world_is_left_alone() {
        for path in [
            "Level",
            "Level/PEI/Structures.dat",
            "Players/1_0/PEI",
            "Server/Adminlist.dat",
        ] {
            assert!(played("PEI", path), "{path}");
        }
        for path in ["Level/Russia", "Config.txt", "Server/Commands.dat"] {
            assert!(!played("PEI", path), "{path}");
        }
    }
}
