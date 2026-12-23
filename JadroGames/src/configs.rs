//! Settings, configuration files, players and worlds.

use crate::{
    Game, Games,
    content::{check_property, hidden, live_command, mask, properties, typed, unmask},
    transfer::Entry,
};
use chrono::{DateTime, Months};
use jadro_containers::contract::valid_path;
use jadro_link::{Fault, Reply};
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

pub(crate) const LARGEST: u64 = 1 << 20;
const PLAYER_FILES: [&str; 4] = [
    "usercache.json",
    "ops.json",
    "whitelist.json",
    "banned-players.json",
];

/// Files that are text by their name, wherever they are.
pub(crate) fn editable(path: &str) -> bool {
    let kind = path
        .rsplit_once('.')
        .map(|(_, kind)| kind.to_ascii_lowercase());
    configures(path)
        || matches!(
            kind.as_deref(),
            Some(
                "log"
                    | "md"
                    | "xml"
                    | "csv"
                    | "sh"
                    | "js"
                    | "zs"
                    | "mcfunction"
                    | "mcmeta"
                    | "lang"
                    | "html"
                    | "css"
                    | "sk"
                    | "kts"
                    | "lua"
            )
        )
}

fn configures(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let kind = name
        .rsplit_once('.')
        .map(|(_, kind)| kind.to_ascii_lowercase());
    matches!(
        kind.as_deref(),
        Some(
            "toml"
                | "yml"
                | "yaml"
                | "json"
                | "json5"
                | "properties"
                | "cfg"
                | "conf"
                | "ini"
                | "txt"
                | "snbt"
        )
    )
}

fn revision(data: &[u8]) -> String {
    crate::transfer::sha512(data)[..16].to_owned()
}

/// Letters and digits only, to compare a mod's name with its files.
fn squash(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl Games {
    async fn config_entries(&self, game: &Game) -> Reply<Vec<Entry>> {
        let world = format!("{}/serverconfig", game.doc.world);
        let (top, config, plugins, defaults, world) = tokio::try_join!(
            self.list(game, "", 1),
            self.list(game, "config", 6),
            self.list(game, "plugins", 4),
            self.list(game, "defaultconfigs", 4),
            self.list(game, &world, 4),
        )?;
        let top = top.into_iter().filter(|e| {
            let data = PLAYER_FILES.contains(&e.path.as_str())
                || matches!(
                    e.path.as_str(),
                    "eula.txt" | "version_history.json" | "banned-ips.json"
                );
            !data
        });
        let mut all: Vec<Entry> = top
            .chain(config)
            .chain(plugins)
            .chain(defaults)
            .chain(world)
            .collect();
        all.retain(|e| {
            !e.folder && e.size <= LARGEST && configures(&e.path) && valid_path(&e.path)
        });
        all.sort_by(|a, b| (a.path.contains('/'), &a.path).cmp(&(b.path.contains('/'), &b.path)));
        all.truncate(5000);
        Ok(all)
    }

    fn read_only(&self, game: &Game, path: &str) -> Option<&'static str> {
        (path == "server.properties" && self.running(game)).then_some(
            "Minecraft rewrites this file while it runs. Use Settings, or stop the server first.",
        )
    }

    pub(crate) async fn configs(&self, game: &Game) -> Reply<Vec<Value>> {
        if !game.doc.installed {
            return Ok(Vec::new());
        }
        let entries = self.config_entries(game).await?;
        let names: Vec<(String, String)> = self
            .stored_addons(&game.id)
            .await?
            .into_iter()
            .map(|(_, path, a)| {
                let stem = path.rsplit('/').next().unwrap_or(&path);
                let stem = stem.split(['-', '_', '.', '+']).next().unwrap_or(stem);
                (squash(stem), a.name)
            })
            .collect();
        Ok(entries
            .into_iter()
            .map(|e| {
                let owner = if e.path == "server.properties" {
                    Some("Minecraft".to_owned())
                } else {
                    // The folder or file a mod makes is usually named after it.
                    let mut parts = e.path.split('/');
                    let own = parts
                        .nth(1)
                        .map(|p| squash(p.split(['.', '-']).next().unwrap_or(p)));
                    own.filter(|o| o.len() > 2).and_then(|own| {
                        let mut names = names.iter();
                        let found = names.find(|(stem, name)| *stem == own || squash(name) == own);
                        found.map(|(_, name)| name.clone())
                    })
                };
                json!({"path":e.path,"size_bytes":e.size,"modified_at":e.modified,"owner":owner,
                    "restart_required":true,"read_only":self.read_only(game, &e.path)})
            })
            .collect())
    }

    /// With `any` it may be any file of the server that isn't Jadro's.
    async fn config_raw(&self, game: &Game, path: &str, any: bool) -> Reply<Vec<u8>> {
        if any {
            if path.is_empty() || !crate::files::open_path(path) || game.doc.image.is_empty() {
                return Err(Fault::missing());
            }
            let data = self.read(game, path).await?.ok_or_else(Fault::missing)?;
            if data.len() as u64 > LARGEST {
                return Err(Fault::new(413, "The file is too large to edit here"));
            }
            return Ok(data);
        }
        // Only what the list offers, so this can't read player data or anything else.
        let listed = valid_path(path)
            && configures(path)
            && self
                .config_entries(game)
                .await?
                .iter()
                .any(|e| e.path == path);
        if !listed {
            return Err(Fault::missing());
        }
        self.read(game, path).await?.ok_or_else(Fault::missing)
    }

    pub(crate) async fn config(&self, game: &Game, path: &str, any: bool) -> Reply<Value> {
        let data = self.config_raw(game, path, any).await?;
        let text = String::from_utf8(data).map_err(|_| Fault::invalid("This isn't a text file"))?;
        Ok(json!({"text":mask(&text),"revision":revision(text.as_bytes())}))
    }

    pub(crate) async fn save_config(
        &self,
        game: &Game,
        path: &str,
        text: &str,
        expected: &str,
        any: bool,
    ) -> Reply<Value> {
        if text.len() as u64 > LARGEST || text.contains('\0') {
            return Err(Fault::new(413, "The file is too large"));
        }
        if let Some(reason) = self.read_only(game, path) {
            return Err(Fault::conflict(reason));
        }
        let _busy = self.claim(&game.id, "saving")?;
        if any && expected.is_empty() {
            // A new file. It may not take another one's place.
            if self.read(game, path).await?.is_some() {
                return Err(Fault::conflict("There is a file with this name already"));
            }
            self.write(game, path, text.as_bytes()).await?;
            return Ok(json!({"text":mask(text),"revision":revision(text.as_bytes())}));
        }
        let old = self.config_raw(game, path, any).await?;
        if revision(&old) != expected {
            return Err(Fault::conflict(
                "The file changed meanwhile. Reload it and try again",
            ));
        }
        let stored =
            String::from_utf8(old).map_err(|_| Fault::invalid("This isn't a text file"))?;
        let next = unmask(text, &stored)?;
        self.write(game, &format!(".jadro/previous/{path}"), stored.as_bytes())
            .await?;
        self.write(game, path, next.as_bytes()).await?;
        if path == "server.properties" {
            let values = properties(&next).into_iter().collect();
            self.change(&game.id, |g| remember(g, &values)).await?;
        }
        if game.doc.pack.is_some() {
            self.change(&game.id, |g| {
                if let Some(pack) = &mut g.doc.pack
                    && pack.overrides.contains(path)
                {
                    pack.edited.insert(path.to_owned());
                }
            })
            .await?;
        }
        Ok(json!({"text":mask(&next),"revision":revision(next.as_bytes())}))
    }

    async fn settings(&self, game: &Game) -> Reply<BTreeMap<String, String>> {
        let text = if game.doc.image.is_empty() {
            None
        } else {
            self.read(game, "server.properties").await?
        };
        let text = text.unwrap_or_default();
        let mut values: BTreeMap<_, _> = properties(&String::from_utf8_lossy(&text))
            .into_iter()
            .collect();
        values.extend(game.doc.pending.clone());
        Ok(values)
    }

    pub(crate) async fn properties(&self, game: &Game) -> Reply<Vec<Value>> {
        let values = self.settings(game).await?;
        Ok(values
            .iter()
            .filter(|(k, _)| !hidden(k))
            .map(|(k, v)| typed(k, v))
            .collect())
    }

    /// Stored at once if the server is stopped. Otherwise it is kept for the next start, because
    /// Minecraft writes its own copy of the file while it runs.
    pub(crate) async fn set_properties(
        &self,
        game: &Game,
        changes: BTreeMap<String, String>,
    ) -> Reply<()> {
        let values = self.settings(game).await?;
        for (key, value) in &changes {
            let old = values.get(key).filter(|_| !hidden(key));
            let old = old.ok_or_else(|| Fault::invalid(format!("“{key}” can't be set here")))?;
            check_property(key, old, value)?;
        }
        if game.doc.playit && changes.get("online-mode").is_some_and(|v| v != "true") {
            return Err(Fault::conflict(
                "This server is open to the internet through playit, so online-mode stays on",
            ));
        }
        self.change(&game.id, |g| {
            remember(g, &changes);
            g.doc.pending.extend(changes.clone());
            if let Some(whitelist) = changes.get("white-list") {
                g.doc
                    .pending
                    .insert("enforce-whitelist".into(), whitelist.clone());
            }
        })
        .await?;
        if self.running(game) {
            for (key, value) in &changes {
                if let Some(command) = live_command(key, value) {
                    self.command(game, &command).await?;
                }
            }
        }
        Ok(())
    }

    // Players

    async fn player_file(&self, game: &Game, file: &str) -> Reply<Vec<Value>> {
        let data = self.read(game, file).await?.unwrap_or_default();
        Ok(serde_json::from_slice(&data).unwrap_or_default())
    }

    pub(crate) async fn players(&self, game: &Game) -> Reply<Vec<Value>> {
        if game.is_valheim() {
            return self.valheim_players(game).await;
        }
        if game.is_zomboid() {
            return self.zomboid_players(game).await;
        }
        if game.is_terraria() {
            return Ok(self.terraria_players(game));
        }
        if game.is_unturned() {
            return self.unturned_players(game).await;
        }
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        let [cache, ops, allowed, banned] = PLAYER_FILES.map(|file| self.player_file(game, file));
        let (cache, ops, allowed, banned) = tokio::try_join!(cache, ops, allowed, banned)?;
        let mut players = BTreeMap::<String, Value>::new();
        let mut note = |list: &[Value], flag: &str| {
            for entry in list {
                let (Some(uuid), Some(name)) = (entry["uuid"].as_str(), entry["name"].as_str())
                else {
                    continue;
                };
                let player = players.entry(uuid.to_lowercase()).or_insert_with(|| {
                    json!({"uuid":uuid,"name":name,"online":false,"operator":false,"whitelisted":false,
                        "banned":false,"last_seen_at":null})
                });
                if !flag.is_empty() {
                    player[flag] = true.into();
                }
                // The cache forgets a player a month after they last joined.
                if let Some(expires) = entry["expiresOn"].as_str()
                    && let Ok(time) = DateTime::parse_from_str(expires, "%Y-%m-%d %H:%M:%S %z")
                {
                    let joined = time.checked_sub_months(Months::new(1));
                    player["last_seen_at"] = json!(joined.map(|t| t.timestamp()));
                }
            }
        };
        note(&cache, "");
        note(&ops, "operator");
        note(&allowed, "whitelisted");
        note(&banned, "banned");
        let online: Vec<Value> = self.online(game).await;
        note(&online, "online");
        let mut players: Vec<_> = players.into_values().collect();
        players.sort_by_key(|p| {
            let name = p["name"].as_str().unwrap_or_default().to_lowercase();
            (p["online"] != true, name)
        });
        Ok(players)
    }

    /// Who is playing. The server's status names at most twelve, so beyond that it is asked.
    async fn online(&self, game: &Game) -> Vec<Value> {
        if !self.running(game) {
            return Vec::new();
        }
        let status = crate::lock(&self.live)
            .get(&game.id)
            .map(|l| l.row["status"].clone());
        let status = status.unwrap_or_default();
        let sample: Vec<Value> = status["sample"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|p| json!({"uuid":p["id"],"name":p["name"]}))
            .collect();
        let count = status["online"].as_u64().unwrap_or(0) as usize;
        if count <= sample.len() || self.command(game, "list uuids").await.is_err() {
            return sample;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        let lines = self.recent(game, 30).await.unwrap_or_default();
        let line = lines.iter().rev().filter_map(|l| l["line"].as_str());
        let Some(list) = line
            .filter_map(|l| l.split_once("players online: "))
            .map(|l| l.1)
            .next()
        else {
            return sample;
        };
        list.split(", ")
            .filter_map(|p| p.trim_end_matches(')').split_once(" ("))
            .map(|(name, uuid)| json!({"uuid":uuid,"name":name}))
            .collect()
    }

    /// Finds a player's account by name.
    async fn account(&self, game: &Game, name: &str) -> Reply<Value> {
        if !game.doc.online_mode {
            // Without accounts, Minecraft makes the ID from the name.
            use md5::Digest;
            let mut id: [u8; 16] = md5::Md5::digest(format!("OfflinePlayer:{name}")).into();
            id[6] = id[6] & 0x0f | 0x30;
            id[8] = id[8] & 0x3f | 0x80;
            return Ok(json!({"uuid":uuid::Uuid::from_bytes(id).to_string(),"name":name}));
        }
        let url = format!("https://api.mojang.com/users/profiles/minecraft/{name}");
        let found = self
            .web
            .json(&url, Duration::from_secs(60))
            .await
            .map_err(|fault| {
                if fault.status == 404 {
                    Fault::invalid(format!("There is no Minecraft player named “{name}”"))
                } else {
                    fault
                }
            })?;
        let id = found["id"]
            .as_str()
            .and_then(|id| uuid::Uuid::parse_str(id).ok());
        let id = id.ok_or_else(|| Fault::new(502, "Mojang's answer is invalid"))?;
        Ok(json!({"uuid":id.to_string(),"name":found["name"]}))
    }

    pub(crate) async fn add_player(&self, game: &Game, name: &str) -> Reply<()> {
        if !player_name(name) {
            return Err(Fault::invalid(
                "Player names have 1 to 16 letters, digits or underscores",
            ));
        }
        let player = self.account(game, name).await?;
        self.player_action(game, &player, "whitelist", None).await
    }

    pub(crate) async fn act_on_player(
        &self,
        game: &Game,
        uuid: &str,
        action: &str,
        reason: Option<&str>,
    ) -> Reply<()> {
        if game.is_valheim() {
            return self.act_in_valheim(game, uuid, action).await;
        }
        if game.is_zomboid() {
            return self.act_in_zomboid(game, uuid, action).await;
        }
        if game.is_terraria() {
            return self.act_in_terraria(game, uuid, action).await;
        }
        if game.is_unturned() {
            return self.act_in_unturned(game, uuid, action).await;
        }
        let players = self.players(game).await?;
        let same = |p: &&Value| {
            p["uuid"]
                .as_str()
                .is_some_and(|u| u.eq_ignore_ascii_case(uuid))
        };
        let player = players.iter().find(same).ok_or_else(Fault::missing)?;
        self.player_action(game, player, action, reason).await
    }

    async fn player_action(
        &self,
        game: &Game,
        player: &Value,
        action: &str,
        reason: Option<&str>,
    ) -> Reply<()> {
        let name = player["name"]
            .as_str()
            .filter(|n| player_name(n))
            .ok_or_else(Fault::missing)?;
        let reason = reason.unwrap_or_default();
        if reason.len() > 200 || reason.chars().any(char::is_control) {
            return Err(Fault::invalid("The reason is too long"));
        }
        if self.running(game) {
            let command = match action {
                "op" | "deop" => format!("{action} {name}"),
                "whitelist" => format!("whitelist add {name}"),
                "unwhitelist" => format!("whitelist remove {name}"),
                "kick" | "ban" => format!("{action} {name} {reason}"),
                "pardon" => format!("pardon {name}"),
                _ => return Err(Fault::invalid("Unknown action")),
            };
            self.command(game, command.trim_end()).await?;
            // Minecraft stores it a moment later, and the list is read from its files.
            tokio::time::sleep(Duration::from_millis(600)).await;
            return Ok(());
        }
        let (file, add) = match action {
            "op" => ("ops.json", true),
            "deop" => ("ops.json", false),
            "whitelist" => ("whitelist.json", true),
            "unwhitelist" => ("whitelist.json", false),
            "ban" => ("banned-players.json", true),
            "pardon" => ("banned-players.json", false),
            "kick" => return Err(Fault::conflict("The server isn't running")),
            _ => return Err(Fault::invalid("Unknown action")),
        };
        if game.doc.image.is_empty() {
            return Err(Fault::conflict("Start the server once first"));
        }
        let _busy = self.claim(&game.id, "saving")?;
        let mut list = self.player_file(game, file).await?;
        let uuid = player["uuid"].as_str().unwrap_or_default();
        list.retain(|p| {
            !p["uuid"]
                .as_str()
                .is_some_and(|u| u.eq_ignore_ascii_case(uuid))
        });
        if add {
            let mut entry = json!({"uuid":uuid,"name":name});
            if action == "op" {
                entry["level"] = 4.into();
                entry["bypassesPlayerLimit"] = false.into();
            }
            if action == "ban" {
                entry["created"] = chrono::Utc::now()
                    .format("%Y-%m-%d %H:%M:%S +0000")
                    .to_string()
                    .into();
                entry["source"] = "Jadro".into();
                entry["expires"] = "forever".into();
                entry["reason"] = if reason.is_empty() {
                    "Banned by an operator.".into()
                } else {
                    reason.into()
                };
            }
            list.push(entry);
        }
        let data = serde_json::to_vec_pretty(&list).map_err(|_| Fault::internal())?;
        self.write(game, file, &data).await
    }

    // Worlds

    pub(crate) async fn worlds(&self, game: &Game) -> Reply<Vec<Value>> {
        if game.is_valheim() {
            return self.valheim_worlds(game).await;
        }
        if game.is_zomboid() {
            return self.zomboid_worlds(game).await;
        }
        if game.is_terraria() {
            return self.terraria_worlds(game).await;
        }
        if game.is_unturned() {
            return self.unturned_worlds(game).await;
        }
        if game.doc.image.is_empty() {
            return Ok(Vec::new());
        }
        let entries = self.list(game, "", 2).await?;
        let found: Vec<(String, i64)> = entries
            .iter()
            .filter(|e| !e.folder)
            .filter_map(|e| Some((e.path.strip_suffix("/level.dat")?.to_owned(), e.modified)))
            .collect();
        let mut worlds = Vec::new();
        for (name, modified) in &found {
            // Paper keeps the other dimensions of a world beside it.
            let base = name
                .strip_suffix("_nether")
                .or(name.strip_suffix("_the_end"));
            if base.is_some_and(|base| found.iter().any(|w| w.0 == base)) {
                continue;
            }
            let mut size = 0;
            for folder in [
                name.clone(),
                format!("{name}_nether"),
                format!("{name}_the_end"),
            ] {
                if entries.iter().any(|e| e.folder && e.path == folder) {
                    let call = jadro_containers::contract::FileCall::Size { path: folder };
                    let data = self.files(game, call).await?;
                    size += String::from_utf8_lossy(&data)
                        .trim()
                        .parse::<u64>()
                        .unwrap_or(0);
                }
            }
            let active = *name == game.doc.world;
            if active {
                self.measured(&game.id, size);
            }
            worlds.push(json!({"name":name,"active":active,"size_bytes":size,"seed":null,"last_played_at":modified}));
        }
        Ok(worlds)
    }

    pub(crate) async fn activate(&self, game: &Game, name: &str) -> Reply<()> {
        if game.is_valheim() {
            return self.activate_valheim(game, name).await;
        }
        if game.is_terraria() {
            return self.activate_terraria(game, name).await;
        }
        if game.is_unturned() {
            return self.activate_unturned(game, name).await;
        }
        if game.is_zomboid() {
            return Err(Fault::missing());
        }
        if self.running(game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        let worlds = self.worlds(game).await?;
        if !worlds.iter().any(|w| w["name"] == name) {
            return Err(Fault::missing());
        }
        self.change(&game.id, |g| {
            g.doc.world = name.into();
            g.doc.pending.insert("level-name".into(), name.into());
        })
        .await
        .map(drop)
    }
}

fn player_name(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Keeps what the list of servers shows in step with server.properties.
pub(crate) fn remember(game: &mut Game, values: &BTreeMap<String, String>) {
    let doc = &mut game.doc;
    if let Some(value) = values.get("max-players").and_then(|v| v.parse().ok()) {
        doc.max_players = value;
    }
    if let Some(value) = values.get("motd") {
        doc.motd = value.clone();
    }
    if let Some(value) = values.get("white-list") {
        doc.whitelist = value == "true";
    }
    if let Some(value) = values.get("online-mode") {
        doc.online_mode = value == "true";
    }
    if let Some(value) = values
        .get("level-name")
        .filter(|v| valid_path(v) && !v.is_empty())
    {
        doc.world = value.clone();
    }
}
