//! ARK: Survival Evolved clusters.
//!
//! A cluster is maps that pass characters, creatures and items between them: they share a cluster
//! key and a cluster folder. Each map runs on one machine, from that machine's one copy of the
//! game. Players can ask for a map in the game's chat (`!maps`, `!map TheCenter`); Jadro reads
//! the chat over RCON, starts the map and, when a machine runs as many maps as the cluster allows,
//! first closes an empty map of the same cluster.

use crate::{
    Games,
    ark_roles::{
        Choice, EMPTY_FOR, Keep, Neighbour, Role, choose, keep_for, make_room, spell, try_again,
    },
    ark_start::{Outcome, Starting, Starts},
    lock,
};
use axum::{
    Json, Router,
    extract::{Path, Query, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post, put},
};
use jadro_containers::contract::{ARK_MAPS, ArkSpec, Call, valid_steam_id};
use jadro_link::{Fault, Reply, pump};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Titles and the memory a map gets by default, in MB. Measured: The Island and The Center use
/// 5 to 6 GB right after starting; the bigger maps get more.
const MAPS: [(&str, &str, u64); 12] = [
    ("TheIsland", "The Island", 6144),
    ("TheCenter", "The Center", 6144),
    ("ScorchedEarth_P", "Scorched Earth", 7168),
    ("Ragnarok", "Ragnarok", 8192),
    ("Aberration_P", "Aberration", 7168),
    ("Extinction", "Extinction", 7168),
    ("Valguero_P", "Valguero", 7168),
    ("Genesis", "Genesis: Part 1", 9216),
    ("CrystalIsles", "Crystal Isles", 9216),
    ("Gen2", "Genesis: Part 2", 14336),
    ("LostIsland", "Lost Island", 9216),
    ("Fjordur", "Fjordur", 9216),
];
const FIRST_PORT: u16 = 7777;
/// Ports per map: game, raw socket, query, RCON.
const PORTS: u16 = 4;
/// Ports per machine: 16 maps each.
const BLOCK: u16 = 64;

/// The block of ports a machine's maps use: the one its maps already use, or the first free one.
pub fn machine_block(maps: &[(String, u16)], machine: &str) -> u16 {
    let of = |port: u16| port.saturating_sub(FIRST_PORT) / BLOCK;
    if let Some((_, port)) = maps.iter().find(|(m, p)| m == machine && *p >= FIRST_PORT) {
        return of(*port);
    }
    let taken: Vec<u16> = maps
        .iter()
        .filter(|(m, _)| m != machine)
        .map(|(_, p)| of(*p))
        .collect();
    (0..).find(|b| !taken.contains(b)).unwrap_or(0)
}
const SPEAKER: &str = "Jadro";

pub fn title(map: &str) -> &str {
    MAPS.iter().find(|m| m.0 == map).map_or(map, |m| m.1)
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ClusterDoc {
    /// Shared by the maps and never shown: strangers with the same key would join the cluster.
    pub key: String,
    /// Steam IDs that may join any map of the cluster.
    pub allowed: Vec<String>,
    /// Steam IDs whose chat commands are carried out.
    pub admins: Vec<String>,
    pub commands: bool,
    /// How many of the cluster's maps a machine runs at once before a command closes one.
    pub per_machine: u32,
    /// Workshop mods of every map, in load order.
    pub mods: Vec<u64>,
    /// Game settings of every map that has no exception for them.
    pub rules: std::collections::BTreeMap<String, String>,
    /// Other lines from uploaded files and presets, with their file. Each map gets them once.
    pub extra: std::collections::BTreeMap<String, (usize, Vec<String>)>,
    /// Joining a map that is off doesn't start it.
    pub no_wake: bool,
}

#[derive(Clone)]
pub struct Cluster {
    pub id: String,
    pub name: String,
    pub revision: i64,
    pub doc: ClusterDoc,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MapDoc {
    pub map: String,
    pub memory_mb: u64,
    pub network: String,
    pub max_players: u32,
    /// Only between Jadro and the map, over loopback on its machine.
    pub rcon: String,
    pub wanted: bool,
    pub crashed: bool,
    pub detail: Option<String>,
    /// The limit it had when it last ran out of memory, until it starts again.
    pub out_of_memory_mb: Option<u64>,
    pub role: Role,
    /// The cluster's settings this map has its own value for.
    pub own: std::collections::BTreeSet<String>,
    /// The cluster's settings that are in this map's files.
    pub applied: std::collections::BTreeSet<String>,
    /// It has the cluster's extra lines.
    pub given: bool,
    pub keep: Option<Keep>,
    /// Closes once nobody has been on it for a few minutes: another map took its place.
    pub leaving: bool,
    /// Started by someone joining, so it waits longer for them before it closes again.
    pub woken: bool,
    /// How long its last starts took.
    pub starts: Starts,
    /// The game's version when it last started.
    pub version: Option<String>,
}

#[derive(Clone)]
pub struct Map {
    pub id: String,
    pub cluster: String,
    pub machine: String,
    pub name: String,
    pub port: u16,
    pub revision: i64,
    pub doc: MapDoc,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct MachineDoc {
    pub image: Option<String>,
    pub installed: bool,
    pub installed_at: Option<i64>,
    pub detail: Option<String>,
    pub mods: crate::ark_setup::Installed,
    /// Why mods couldn't be installed last time.
    pub mods_detail: Option<String>,
}

/// What the watcher last saw of each map.
#[derive(Default)]
pub struct Live {
    rows: HashMap<String, Value>,
    /// Machines that have told which maps run.
    seen: std::collections::HashSet<String>,
    players: HashMap<String, Vec<(String, String)>>,
    busy: HashMap<String, &'static str>,
    /// What SteamCMD does on a machine: "game" or "mods".
    installing: HashMap<String, &'static str>,
    /// Maps on their way up, and how the last start of each ended.
    pub(crate) starting: HashMap<String, Starting>,
    pub(crate) outcome: HashMap<String, (i64, Outcome)>,
    /// Maps whose world is being read for a backup.
    pub(crate) saving: std::collections::HashSet<String>,
    /// Why a map's last backup failed, if it did.
    pub(crate) backup_trouble: HashMap<String, Option<String>>,
    /// When someone last tried to join a map that was off.
    pub(crate) woken: HashMap<String, Instant>,
    /// Since when nobody has been on a map.
    empty: HashMap<String, Instant>,
    pressure: HashMap<String, crate::memory::Pressure>,
    /// How often a Home map was started again by itself, and when last.
    tries: HashMap<String, (u32, Instant)>,
    /// Each cluster's files as they were when last the same on every machine.
    pub(crate) synced: HashMap<String, crate::ark_sync::Agreed>,
}

impl Live {
    pub(crate) fn is_busy(&self, map: &str) -> bool {
        self.busy.contains_key(map)
    }
    pub(crate) fn is_installing(&self, machine: &str, what: &str) -> bool {
        self.installing.get(machine).is_some_and(|now| *now == what)
    }
}

/// Held while SteamCMD works on a machine's copy of the game.
pub struct Installing(Games, String);
impl Drop for Installing {
    fn drop(&mut self) {
        lock(&self.0.ark).installing.remove(&self.1);
        self.0.ark_changed(&self.1);
    }
}

fn random(bytes: usize) -> String {
    let mut text = uuid::Uuid::new_v4().simple().to_string();
    text.push_str(&uuid::Uuid::new_v4().simple().to_string());
    text[..bytes * 2].to_owned()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn plain(text: &str, most: usize) -> bool {
    !text.is_empty()
        && text.len() <= most
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " _-".contains(c))
}

/// Lines of `GetChat` as (speaker, message). Jadro's own and the server's lines are left out.
pub fn chat_lines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("Server received, But no response"))
        .filter_map(|line| {
            let (speaker, message) = line.split_once(": ")?;
            let speaker = speaker.trim();
            (speaker != "SERVER" && !speaker.starts_with(SPEAKER))
                .then(|| (speaker.to_owned(), message.trim().to_owned()))
        })
        .collect()
}

/// `!maps`, `!map <name>` and the same with `/`, as (verb, argument).
pub fn command(message: &str) -> Option<(&'static str, String)> {
    let rest = message
        .strip_prefix('!')
        .or_else(|| message.strip_prefix('/'))?;
    let (verb, argument) = rest.split_once(' ').unwrap_or((rest, ""));
    let verb = match verb.to_ascii_lowercase().as_str() {
        "maps" | "map" | "cluster" if argument.trim().is_empty() => "maps",
        "map" | "cluster" | "travel" => "map",
        "keep" => "keep",
        "release" | "unkeep" => "release",
        _ => return None,
    };
    Some((verb, argument.trim().to_owned()))
}

/// `ListPlayers` as (name, Steam ID).
pub fn players(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (_, rest) = line.trim().split_once(". ")?;
            let (name, id) = rest.rsplit_once(", ")?;
            valid_steam_id(id.trim()).then(|| (name.trim().to_owned(), id.trim().to_owned()))
        })
        .collect()
}

/// Whose Steam ID a chat speaker is. ARK writes "SteamName (CharacterName)", and `ListPlayers`
/// names one of the two.
pub fn speaker_id(speaker: &str, players: &[(String, String)]) -> Option<String> {
    let (first, second) = match speaker.split_once(" (") {
        Some((a, b)) => (a, b.trim_end_matches(')')),
        None => (speaker, ""),
    };
    players
        .iter()
        .find(|(name, _)| {
            name == speaker || name == first || (!second.is_empty() && name == second)
        })
        .map(|(_, id)| id.clone())
}

impl Games {
    pub(crate) async fn ask_ark<T: DeserializeOwned>(
        &self,
        machine: &str,
        call: Call,
        limit: u64,
    ) -> Reply<T> {
        self.hub
            .ask(machine, &call, Duration::from_secs(limit))
            .await
    }

    pub(crate) fn ark_changed(&self, id: &str) {
        let _ = self.events.send(json!({"type":"ark.changed","id":id}));
    }

    pub(crate) async fn clusters(&self) -> Reply<Vec<Cluster>> {
        let rows: Vec<(String, String, i64, String)> = sqlx::query_as(
            "SELECT id,name,revision,document FROM ark_clusters ORDER BY name COLLATE NOCASE",
        )
        .fetch_all(&self.jobs.db)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, name, revision, doc)| {
                let mut doc = serde_json::from_str(&doc).unwrap_or_default();
                crate::ark_setup::adopt(&mut doc);
                Cluster {
                    id,
                    name,
                    revision,
                    doc,
                }
            })
            .collect())
    }

    pub(crate) async fn cluster(&self, id: &str) -> Reply<Cluster> {
        self.clusters()
            .await?
            .into_iter()
            .find(|c| c.id == id)
            .ok_or_else(Fault::missing)
    }

    pub(crate) async fn ark_maps(&self, cluster: Option<&str>) -> Reply<Vec<Map>> {
        let rows: Vec<(String, String, String, String, u16, i64, String)> = sqlx::query_as(
            "SELECT id,cluster_id,machine_id,name,port,revision,document FROM ark_maps
             WHERE (? IS NULL OR cluster_id=?) ORDER BY name COLLATE NOCASE",
        )
        .bind(cluster)
        .bind(cluster)
        .fetch_all(&self.jobs.db)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, cluster, machine, name, port, revision, doc)| Map {
                id,
                cluster,
                machine,
                name,
                port,
                revision,
                doc: serde_json::from_str(&doc).unwrap_or_default(),
            })
            .collect())
    }

    pub(crate) async fn ark_map(&self, id: &str) -> Reply<Map> {
        self.ark_maps(None)
            .await?
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(Fault::missing)
    }

    pub(crate) async fn change_map(&self, id: &str, change: impl FnOnce(&mut Map)) -> Reply<Map> {
        let _writing = self.writing.lock().await;
        let mut map = self.ark_map(id).await?;
        change(&mut map);
        let doc = serde_json::to_string(&map.doc).map_err(|_| Fault::internal())?;
        sqlx::query("UPDATE ark_maps SET name=?,document=?,revision=revision+1 WHERE id=?")
            .bind(&map.name)
            .bind(doc)
            .bind(id)
            .execute(&self.jobs.db)
            .await?;
        drop(_writing);
        self.ark_changed(id);
        self.ark_map(id).await
    }

    pub(crate) async fn change_cluster(
        &self,
        id: &str,
        change: impl FnOnce(&mut Cluster),
    ) -> Reply<Cluster> {
        let _writing = self.writing.lock().await;
        let mut cluster = self.cluster(id).await?;
        change(&mut cluster);
        let doc = serde_json::to_string(&cluster.doc).map_err(|_| Fault::internal())?;
        sqlx::query("UPDATE ark_clusters SET name=?,document=?,revision=revision+1 WHERE id=?")
            .bind(&cluster.name)
            .bind(doc)
            .bind(id)
            .execute(&self.jobs.db)
            .await?;
        drop(_writing);
        self.ark_changed(id);
        self.cluster(id).await
    }

    pub(crate) async fn machine_doc(&self, machine: &str) -> Reply<MachineDoc> {
        let doc: Option<String> =
            sqlx::query_scalar("SELECT document FROM ark_machines WHERE machine_id=?")
                .bind(machine)
                .fetch_optional(&self.jobs.db)
                .await?;
        Ok(doc
            .and_then(|d| serde_json::from_str(&d).ok())
            .unwrap_or_default())
    }

    pub(crate) async fn set_machine_doc(&self, machine: &str, doc: &MachineDoc) -> Reply<()> {
        let text = serde_json::to_string(doc).map_err(|_| Fault::internal())?;
        sqlx::query("INSERT INTO ark_machines(machine_id,document) VALUES(?,?) ON CONFLICT(machine_id) DO UPDATE SET document=excluded.document")
            .bind(machine)
            .bind(text)
            .execute(&self.jobs.db)
            .await?;
        self.ark_changed(machine);
        Ok(())
    }

    /// Memory promised to ARK maps on a machine, in MB.
    pub(crate) async fn ark_memory(&self, machine: &str, besides: &str) -> Reply<u64> {
        Ok(self
            .ark_maps(None)
            .await?
            .iter()
            // Only running maps hold memory: a cluster has more maps than run at once.
            .filter(|m| m.machine == machine && m.id != besides && self.map_running(m))
            .map(|m| m.doc.memory_mb)
            .sum())
    }

    /// Memory still free for games on the map's machine, in MB, besides the map itself.
    async fn room(&self, map: &Map) -> Reply<u64> {
        let offers = self.offers().await?;
        let offer = offers
            .get(&map.machine)
            .ok_or_else(|| Fault::conflict("The map's machine doesn't host games now"))?;
        let used = self.free_memory_used(&map.machine).await?;
        let mine = if self.map_running(map) {
            map.doc.memory_mb
        } else {
            0
        };
        Ok(offer.memory_mb.saturating_sub(used.saturating_sub(mine)))
    }

    fn no_room(map: &Map, free: u64) -> String {
        format!(
            "Not enough memory to start {}: it needs {} GB and {} GB are free. Stop another map or a Minecraft server first",
            map.name,
            map.doc.memory_mb.div_ceil(1024),
            free / 1024
        )
    }

    /// Seconds since its container started.
    pub(crate) fn up_for(&self, map: &Map) -> i64 {
        let live = lock(&self.ark);
        let started = live
            .rows
            .get(&map.id)
            .and_then(|r| r["started_at"].as_i64());
        started.map_or(0, |at| now() - at)
    }

    /// Its machine has answered and the map isn't running there.
    pub(crate) fn map_known_off(&self, map: &Map) -> bool {
        let live = lock(&self.ark);
        live.seen.contains(&map.machine)
            && live
                .rows
                .get(&map.id)
                .is_none_or(|row| row["state"] != "running")
    }

    /// The Agent's last answer about a map, who plays there, and what Jadro does with it.
    pub(crate) fn map_now(&self, id: &str) -> (Value, Option<u64>, Option<&'static str>) {
        let live = lock(&self.ark);
        (
            live.rows.get(id).cloned().unwrap_or(Value::Null),
            live.players.get(id).map(|p| p.len() as u64),
            live.busy.get(id).copied(),
        )
    }

    pub(crate) fn map_running(&self, map: &Map) -> bool {
        lock(&self.ark)
            .rows
            .get(&map.id)
            .is_some_and(|row| row["state"] == "running")
    }

    pub(crate) fn claim_map(&self, id: &str, doing: &'static str) -> Reply<MapBusy> {
        let mut live = lock(&self.ark);
        if let Some(doing) = live.busy.get(id) {
            return Err(Fault::conflict(format!("The map is busy ({doing})")));
        }
        live.busy.insert(id.to_owned(), doing);
        drop(live);
        self.ark_changed(id);
        Ok(MapBusy(self.clone(), id.to_owned()))
    }

    /// Waits until nothing else installs on the machine: two maps may start together.
    pub(crate) async fn installer_turn(&self, machine: &str) -> Reply<Installing> {
        for _ in 0..3600 {
            {
                let mut live = lock(&self.ark);
                if !live.installing.contains_key(machine) {
                    live.installing.insert(machine.to_owned(), "mods");
                    drop(live);
                    self.ark_changed(machine);
                    return Ok(Installing(self.clone(), machine.to_owned()));
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(Fault::conflict(
            "Something else is still being installed on this machine",
        ))
    }

    pub(crate) async fn note_mods(&self, machine: &str, detail: Option<String>) {
        if let Ok(mut doc) = self.machine_doc(machine).await
            && doc.mods_detail != detail
        {
            doc.mods_detail = detail;
            let _ = self.set_machine_doc(machine, &doc).await;
        }
    }

    /// Installs or updates the machine's copy of the game, with every map on it stopped.
    pub(crate) async fn install_ark(&self, machine: &str) -> Reply<()> {
        {
            let mut live = lock(&self.ark);
            if live.installing.contains_key(machine) {
                return Err(Fault::conflict(
                    "ARK or a mod is already being installed on this machine",
                ));
            }
            live.installing.insert(machine.to_owned(), "game");
        }
        let work = async {
            let image: Value = self.ask_ark(machine, Call::ArkImage, 900).await?;
            let image = image["image"]
                .as_str()
                .ok_or_else(Fault::internal)?
                .to_owned();
            self.ask_ark::<Value>(
                machine,
                Call::ArkInstall {
                    image: image.clone(),
                },
                4 * 3600,
            )
            .await?;
            Ok::<_, Fault>(image)
        };
        let result = work.await;
        lock(&self.ark).installing.remove(machine);
        let mut doc = self.machine_doc(machine).await?;
        match result {
            Ok(image) => {
                doc.image = Some(image);
                doc.installed = true;
                doc.installed_at = Some(now());
                doc.detail = None;
                self.set_machine_doc(machine, &doc).await
            }
            Err(fault) => {
                doc.detail = Some(fault.message.clone());
                self.set_machine_doc(machine, &doc).await?;
                Err(fault)
            }
        }
    }

    fn spec(&self, map: &Map, cluster: &Cluster, image: String) -> ArkSpec {
        ArkSpec {
            id: map.id.clone(),
            image,
            map: map.doc.map.clone(),
            session: map.name.clone(),
            port: map.port,
            network: map.doc.network.clone(),
            memory_mb: map.doc.memory_mb,
            cluster: cluster.doc.key.clone(),
            max_players: map.doc.max_players,
            rcon_password: map.doc.rcon.clone(),
            allowed: cluster.doc.allowed.clone(),
            admins: cluster.doc.admins.clone(),
            mods: cluster.doc.mods.clone(),
        }
    }

    /// Makes the map's container from its current settings and starts it.
    pub(crate) async fn start_map(&self, id: &str) -> Reply<()> {
        let _busy = self.claim_map(id, "starting")?;
        let map = self.ark_map(id).await?;
        if lock(&self.ark).is_installing(&map.machine, "game") {
            return Err(Fault::conflict("ARK is being updated on this machine"));
        }
        self.world_free(id).await?;
        let cluster = self.cluster(&map.cluster).await?;
        let work = async {
            let machine = self.machine_doc(&map.machine).await?;
            let image = machine
                .image
                .filter(|_| machine.installed)
                .ok_or_else(|| Fault::conflict("Install ARK on this map's machine first"))?;
            if !cluster.doc.mods.is_empty() {
                lock(&self.ark)
                    .busy
                    .insert(id.to_owned(), "installing_mods");
                self.ark_changed(id);
                let mods = self.ensure_mods(&map.machine, &cluster).await;
                self.note_mods(&map.machine, mods.as_ref().err().map(|f| f.message.clone()))
                    .await;
                mods?;
                lock(&self.ark).busy.insert(id.to_owned(), "starting");
                self.ark_changed(id);
            }
            self.settle_map(&map, &cluster).await?;
            self.ask_ark::<Value>(
                &map.machine,
                Call::ArkCreate {
                    map: self.spec(&map, &cluster, image),
                },
                120,
            )
            .await?;
            self.ask_ark::<Value>(
                &map.machine,
                Call::ArkAction {
                    id: id.into(),
                    action: "start".into(),
                },
                120,
            )
            .await?;
            Ok(())
        };
        let result = work.await;
        let started = result.is_ok();
        let detail = result.as_ref().err().map(|f: &Fault| f.message.clone());
        self.change_map(id, |m| {
            // A Home map stays wanted, so it is tried again.
            m.doc.wanted = started || m.doc.role == Role::Home;
            m.doc.crashed = false;
            m.doc.leaving = false;
            m.doc.woken = false;
            m.doc.detail = detail;
            if started {
                m.doc.out_of_memory_mb = None;
            }
        })
        .await?;
        self.look_ark(&map.machine).await;
        if started {
            lock(&self.ark).outcome.remove(id);
            tokio::spawn(self.clone().follow_start(map));
        }
        result
    }

    /// Saves the world, then lets the game quit by itself.
    pub(crate) async fn stop_map(&self, id: &str, kill: bool) -> Reply<()> {
        self.stop_only(id, kill).await?;
        if !kill {
            self.back_up_stopped(self.ark_map(id).await?);
        }
        Ok(())
    }

    pub(crate) async fn restart_map(&self, id: &str) -> Reply<()> {
        self.stop_only(id, false).await?;
        // A map that ran out of memory already says why it stays off.
        if self.map_ran_out(id) {
            return Ok(());
        }
        self.start_map(id).await
    }

    /// A start nobody waits for: not without room, nor with memory that wasn't enough before.
    pub(crate) async fn start_map_by_itself(&self, map: &Map) -> Reply<()> {
        if let Some(why) = Self::map_starved(map) {
            return Err(Fault::conflict(why));
        }
        let free = self.room(map).await?;
        if free < map.doc.memory_mb {
            return Err(Fault::conflict(Self::no_room(map, free)));
        }
        self.start_map(&map.id).await
    }

    /// Without the backup, for a map that starts again at once.
    async fn stop_only(&self, id: &str, kill: bool) -> Reply<()> {
        let _busy = self.claim_map(id, "stopping")?;
        let map = self
            .change_map(id, |m| {
                m.doc.wanted = false;
                m.doc.crashed = false;
                m.doc.leaving = false;
                m.doc.detail = None;
            })
            .await?;
        if !kill {
            let _ = self.rcon(&map, "SaveWorld").await;
        }
        let action = if kill { "kill" } else { "stop" };
        let result = self
            .ask_ark::<Value>(
                &map.machine,
                Call::ArkAction {
                    id: id.into(),
                    action: action.into(),
                },
                400,
            )
            .await
            .map(drop);
        self.look_ark(&map.machine).await;
        if !kill && self.map_ran_out(id) {
            self.note_map_ran_out(&map, true).await;
        }
        result
    }

    fn map_ran_out(&self, id: &str) -> bool {
        let live = lock(&self.ark);
        live.rows.get(id).is_some_and(crate::memory::ended_so)
    }

    async fn note_map_ran_out(&self, map: &Map, stopping: bool) {
        let most = self.most_memory(&map.machine).await.min(32768);
        let limit = map.doc.memory_mb;
        tracing::warn!(map = %map.id, limit_mb = limit, stopping, "a map ran out of memory");
        let _ = self
            .change_map(&map.id, |m| {
                m.doc.crashed = true;
                m.doc.out_of_memory_mb = Some(limit);
                m.doc.detail = Some(crate::memory::ran_out(limit, most, stopping));
            })
            .await;
        self.ark_changed(&map.id);
    }

    pub(crate) async fn rcon(&self, map: &Map, command: &str) -> Reply<String> {
        let call = Call::ArkRcon {
            id: map.id.clone(),
            password: map.doc.rcon.clone(),
            command: command.into(),
        };
        let answer: Value = self.ask_ark(&map.machine, call, 30).await?;
        let text = answer["text"].as_str().unwrap_or_default();
        Ok(if text.starts_with("Server received, But no response") {
            String::new()
        } else {
            text.to_owned()
        })
    }

    async fn say(&self, map: &Map, text: &str) {
        let line: String = format!("ServerChat {SPEAKER}: {text}")
            .chars()
            .filter(|c| !c.is_control())
            .take(400)
            .collect();
        let _ = self.rcon(map, &line).await;
    }

    /// Asks a machine for its maps' containers.
    async fn look_ark(&self, machine: &str) {
        let Ok(rows) = self.ask_ark::<Vec<Value>>(machine, Call::Arks, 30).await else {
            return;
        };
        let mut changed = Vec::new();
        {
            let mut live = lock(&self.ark);
            live.seen.insert(machine.to_owned());
            for row in rows {
                if let Some(id) = row["id"].as_str().map(str::to_owned) {
                    let (used, limit) = (&row["memory_bytes"], &row["memory_limit_bytes"]);
                    let pressure = live.pressure.entry(id.clone()).or_default();
                    if pressure.note(used.as_u64(), limit.as_u64(), false) {
                        changed.push(id.clone());
                    }
                    live.rows.insert(id, row);
                }
            }
        }
        for id in changed {
            self.ark_changed(&id);
        }
    }

    pub(crate) async fn describe_map(&self, map: &Map, offers: &BTreeMapOffers) -> Value {
        let (high, row, players, doing) = {
            let live = lock(&self.ark);
            (
                live.pressure.get(&map.id).is_some_and(|p| p.high),
                live.rows.get(&map.id).cloned().unwrap_or(Value::Null),
                live.players.get(&map.id).map(Vec::len),
                live.busy.get(&map.id).copied(),
            )
        };
        let running = row["state"] == "running";
        let starting = self.starting(&map.id).filter(|_| running);
        let state = match doing {
            Some(doing) => doing,
            None if starting.is_some() => "starting",
            None if running => "running",
            None if map.doc.crashed => "crashed",
            None if row.is_null()
                && !self
                    .machine_doc(&map.machine)
                    .await
                    .map(|d| d.installed)
                    .unwrap_or(false) =>
            {
                "not_installed"
            }
            None => "stopped",
        };
        let host = offers
            .get(&map.machine)
            .and_then(|o| o.networks.get(&map.doc.network))
            .cloned();
        json!({
            "id": map.id, "game": "ark", "cluster_id": map.cluster, "machine_id": map.machine,
            "name": map.name, "map": map.doc.map, "map_title": title(&map.doc.map), "revision": map.revision,
            "state": state, "detail": map.doc.detail, "can_manage": true,
            "memory_warning": crate::memory::warning(
                map.doc.out_of_memory_mb.filter(|_| !running),
                map.doc.detail.as_deref(),
                high && running,
                row["memory_bytes"].as_u64(),
                map.doc.memory_mb,
                offers.get(&map.machine).map_or(0, |o| o.memory_mb.min(32768)),
            ),
            "memory_limit_bytes": map.doc.memory_mb << 20, "memory_bytes": row["memory_bytes"],
            "cpu_percent": row["cpu_percent"], "max_players": map.doc.max_players,
            "players_online": if running { players.map(|n| n as u64) } else { None },
            "network": map.doc.network, "port": map.port,
            "role": map.doc.role, "keep": map.kept(now()), "leaving": map.doc.leaving && running,
            "start": starting.map(|s| s.describe()),
            "addresses": host.map(|host| vec![json!({"network": map.doc.network, "host": host, "port": map.port})]).unwrap_or_default(),
        })
    }

    async fn describe_cluster(&self, cluster: &Cluster, offers: &BTreeMapOffers) -> Reply<Value> {
        let mut maps = Vec::new();
        for map in self.ark_maps(Some(&cluster.id)).await? {
            maps.push(self.describe_map(&map, offers).await);
        }
        Ok(json!({
            "id": cluster.id, "name": cluster.name, "revision": cluster.revision,
            "allowed": cluster.doc.allowed, "admins": cluster.doc.admins,
            "commands": cluster.doc.commands, "join_starts": !cluster.doc.no_wake, "per_machine": cluster.doc.per_machine, "maps": maps,
            "mods": cluster.doc.mods.iter().map(u64::to_string).collect::<Vec<_>>(),
            "rules": cluster.doc.rules.len(),
        }))
    }

    pub(crate) async fn record_command(
        &self,
        cluster: &str,
        player: &str,
        text: &str,
        outcome: &str,
    ) {
        let _ =
            sqlx::query("INSERT INTO ark_commands(cluster_id,player,text,outcome) VALUES(?,?,?,?)")
                .bind(cluster)
                .bind(player)
                .bind(text)
                .bind(outcome)
                .execute(&self.jobs.db)
                .await;
        self.ark_changed(cluster);
    }

    /// Every few seconds: the maps' state, who is on them, and the chat of every running map
    /// whose cluster takes commands.
    pub(crate) async fn watch_ark(self) {
        let mut tick: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            tick += 1;
            let (Ok(clusters), Ok(maps)) = (self.clusters().await, self.ark_maps(None).await)
            else {
                continue;
            };
            let mut machines: Vec<&str> = maps.iter().map(|m| m.machine.as_str()).collect();
            machines.sort_unstable();
            machines.dedup();
            for machine in machines {
                self.look_ark(machine).await;
            }
            for map in &maps {
                let busy = lock(&self.ark).busy.contains_key(&map.id);
                let running = self.map_running(map);
                if map.doc.wanted && !running && !busy && !map.doc.crashed {
                    let seen = lock(&self.ark).rows.contains_key(&map.id);
                    // Starting it again with the same memory would lose more play the same way.
                    if self.map_ran_out(&map.id) && map.doc.out_of_memory_mb.is_none() {
                        self.note_map_ran_out(map, false).await;
                        continue;
                    }
                    if seen
                        && map.doc.role == Role::Home
                        && Self::map_starved(map).is_none()
                        && self.start_again(map)
                    {
                        continue;
                    }
                    if seen {
                        let _ = self
                            .change_map(&map.id, |m| {
                                m.doc.crashed = true;
                                m.doc.detail = Some("The map stopped by itself".into());
                            })
                            .await;
                    }
                }
                if !running || busy {
                    lock(&self.ark).empty.remove(&map.id);
                    continue;
                }
                if tick % 6 == 1
                    && let Ok(text) = self.rcon(map, "ListPlayers").await
                {
                    let on = players(&text);
                    let mut live = lock(&self.ark);
                    let empty_for = if on.is_empty() {
                        let since = live
                            .empty
                            .entry(map.id.clone())
                            .or_insert_with(Instant::now);
                        since.elapsed().as_secs()
                    } else {
                        live.empty.remove(&map.id);
                        0
                    };
                    live.players.insert(map.id.clone(), on);
                    drop(live);
                    if map.doc.leaving
                        && map.stays(now()).is_none()
                        && empty_for >= self.patience(map)
                    {
                        let (me, id) = (self.clone(), map.id.clone());
                        tokio::spawn(async move {
                            let _ = me.stop_map(&id, false).await;
                        });
                        continue;
                    }
                }
                let Some(cluster) = clusters.iter().find(|c| c.id == map.cluster) else {
                    continue;
                };
                if !cluster.doc.commands {
                    continue;
                }
                let Ok(text) = self.rcon(map, "GetChat").await else {
                    continue;
                };
                for (speaker, message) in chat_lines(&text) {
                    if let Some((verb, argument)) = command(&message) {
                        let me = self.clone();
                        let (cluster, map) = (cluster.clone(), map.clone());
                        tokio::spawn(async move {
                            me.carry_out(&cluster, &map, &speaker, verb, &argument, &message)
                                .await
                        });
                    }
                }
            }
        }
    }

    async fn carry_out(
        &self,
        cluster: &Cluster,
        from: &Map,
        speaker: &str,
        verb: &str,
        argument: &str,
        message: &str,
    ) {
        // Who said it: ListPlayers names the players on this map with their Steam IDs.
        let on_map = match self.rcon(from, "ListPlayers").await {
            Ok(text) => players(&text),
            Err(_) => Vec::new(),
        };
        let id = speaker_id(speaker, &on_map);
        let allowed = match &id {
            Some(id) if cluster.doc.admins.is_empty() => cluster.doc.allowed.contains(id),
            Some(id) => cluster.doc.admins.contains(id),
            None => false,
        };
        if !allowed {
            self.say(from, &format!("{speaker}, you can't use map commands here"))
                .await;
            self.record_command(&cluster.id, speaker, message, "Refused: not allowed")
                .await;
            return;
        }
        let maps = self.ark_maps(Some(&cluster.id)).await.unwrap_or_default();
        if verb == "maps" {
            let list: Vec<String> = maps
                .iter()
                .map(|m| {
                    let state = if self.map_running(m) { "on" } else { "off" };
                    let extra = match m.stays(now()) {
                        Some(_) if m.doc.role == Role::Home => ", home",
                        Some(_) => ", kept",
                        None => "",
                    };
                    format!("{} ({state}{extra})", title(&m.doc.map))
                })
                .collect();
            self.say(
                from,
                &format!(
                    "{}. Say !map and any ARK map to start it, or !keep 3h to keep this one open",
                    list.join(", ")
                ),
            )
            .await;
            self.record_command(&cluster.id, speaker, message, "Listed the maps")
                .await;
            return;
        }
        if verb == "keep" || verb == "release" {
            let text = self.keep_here(from, verb == "keep", argument).await;
            self.say(from, &text).await;
            self.record_command(&cluster.id, speaker, message, &text)
                .await;
            return;
        }
        let outcome = match self.switch(cluster, from, &maps, argument).await {
            Ok(outcome) | Err(outcome) => outcome,
        };
        self.record_command(&cluster.id, speaker, message, &outcome)
            .await;
    }

    /// How long a map must be empty before it closes by itself, in seconds.
    fn patience(&self, map: &Map) -> u64 {
        let times = if map.doc.woken { 5 } else { 1 };
        times
            * std::env::var("JADRO_ARK_EMPTY_SECONDS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(EMPTY_FOR)
    }

    /// Starts a Home map again that stopped without being asked; false once that didn't help.
    fn start_again(&self, map: &Map) -> bool {
        let mut live = lock(&self.ark);
        let (tries, last) = live
            .tries
            .get(&map.id)
            .copied()
            .filter(|(_, last)| last.elapsed() < Duration::from_secs(3 * 3600))
            .unwrap_or((0, Instant::now()));
        if tries >= 3 {
            return false;
        }
        if try_again(tries, last.elapsed().as_secs()) {
            live.tries
                .insert(map.id.clone(), (tries + 1, Instant::now()));
            drop(live);
            tracing::warn!(map = %map.id, tries = tries + 1, "starting a home map again");
            let (me, id) = (self.clone(), map.id.clone());
            tokio::spawn(async move {
                let _ = me.start_map(&id).await;
            });
        }
        true
    }

    async fn keep_here(&self, map: &Map, on: bool, argument: &str) -> String {
        if !on {
            return match self.set_keep(&map.id, None).await {
                Ok(m) if m.doc.role == Role::Home => {
                    format!("{} is a home map, so it stays open", m.name)
                }
                Ok(m) => format!("{} may close when another map is started", m.name),
                Err(fault) => fault.message,
            };
        }
        let (seconds, reason) = keep_for(argument);
        let keep = Keep {
            until: seconds.map(|s| now() + s),
            reason,
        };
        match self.set_keep(&map.id, Some(keep)).await {
            Ok(m) => match seconds {
                Some(s) => format!("{} stays open for {}", m.name, spell(s)),
                None => format!("{} stays open until someone says !release", m.name),
            },
            Err(fault) => fault.message,
        }
    }

    /// The maps running on a machine, with why each can't close now. Only maps of the cluster
    /// close, only empty ones, and never the one the player asks from.
    async fn neighbours(&self, cluster: &str, machine: &str, from: &str) -> Vec<(Map, Neighbour)> {
        let all = self.ark_maps(None).await.unwrap_or_default();
        let running = all
            .into_iter()
            .filter(|m| m.machine == machine && self.map_running(m));
        let looks = running.map(|map| async move {
            let stays = if map.cluster != cluster {
                Some("belongs to another cluster".to_owned())
            } else if map.id == from {
                Some("is where you are".to_owned())
            } else if let Some(why) = map.stays(now()) {
                Some(why)
            } else {
                match self.rcon(&map, "ListPlayers").await {
                    Ok(text) if players(&text).is_empty() => None,
                    Ok(_) => Some("has players".to_owned()),
                    Err(_) => Some("is still loading".to_owned()),
                }
            };
            let seen = Neighbour {
                name: map.name.clone(),
                memory_mb: map.doc.memory_mb,
                stays,
            };
            (map, seen)
        });
        futures_util::future::join_all(looks).await
    }

    /// Adds one of the game's maps to the cluster, on the machine with the most room for it, with
    /// the rules of the map the player is on.
    async fn add_for(&self, cluster: &Cluster, from: &Map, kind: &str) -> Reply<Map> {
        let offers = self.offers().await?;
        let suggested = MAPS.iter().find(|m| m.0 == kind).map_or(7168, |m| m.2);
        let limit = cluster.doc.per_machine.max(1) as usize;
        let mut best: Option<(bool, u64, String)> = None;
        let mut why = "No machine with ARK has enough memory for it".to_owned();
        for (machine, offer) in &offers {
            if !self.machine_doc(machine).await?.installed || offer.memory_mb < suggested {
                continue;
            }
            let free = offer
                .memory_mb
                .saturating_sub(self.free_memory_used(machine).await?);
            let near = self.neighbours(&cluster.id, machine, &from.id).await;
            let seen: Vec<Neighbour> = near.into_iter().map(|(_, n)| n).collect();
            match make_room(title(kind), suggested, free, limit, &seen) {
                Ok(closing) => {
                    let this = (!closing, free, machine.clone());
                    if best.as_ref().is_none_or(|b| (b.0, b.1) < (this.0, this.1)) {
                        best = Some(this);
                    }
                }
                Err(text) => why = text,
            }
        }
        let (_, _, machine) = best.ok_or_else(|| Fault::conflict(why))?;
        let networks = &offers[&machine].networks;
        let network = if networks.contains_key(&from.doc.network) {
            from.doc.network.clone()
        } else {
            networks
                .keys()
                .next()
                .cloned()
                .ok_or_else(|| Fault::conflict("The machine offers no network for maps"))?
        };
        let name: String = format!("{} {}", cluster.name, title(kind))
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || " _-".contains(*c))
            .take(63)
            .collect();
        let draft = MapDraft {
            map: kind.into(),
            name: name.trim().into(),
            machine_id: machine,
            memory_bytes: None,
            network,
            max_players: from.doc.max_players,
            port: None,
        };
        let map = self.add_map(&cluster.id, draft).await?;
        // Without them the map still works, on the game's own rates.
        if let Err(fault) = self.copy_rules(from, &map).await {
            tracing::warn!(map = %map.id, error = %fault.message, "couldn't copy the rules to a new map");
        }
        Ok(map)
    }

    /// Tells the player how long the map still takes; true once it is ready.
    async fn tell_until_ready(&self, from: Option<&Map>, target: &Map) -> bool {
        // Seconds left at which it is said again.
        let mut say_at = vec![30, 60, 180];
        let mut first = true;
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if let Some((_, outcome)) = lock(&self.ark).outcome.get(&target.id) {
                return *outcome == Outcome::Ready;
            }
            let Some(now_starting) = self.starting(&target.id) else {
                continue;
            };
            let (Some(at), Some(left)) = (now_starting.ready_at(), now_starting.left(now())) else {
                continue;
            };
            let seconds = at - now();
            let due = first || say_at.last().is_some_and(|s| seconds <= *s);
            if !due {
                continue;
            }
            say_at.retain(|s| *s < seconds - 10);
            let about = if first { "ready in about" } else { "about" };
            let after = if first { "" } else { " left" };
            self.tell(from, &format!("{}: {about} {left}{after}", target.name))
                .await;
            first = false;
        }
    }

    /// Starts the map a player asked for, adding it when the cluster doesn't have it. The
    /// machine's other maps close: empty ones now, those with players once they have left.
    async fn switch(
        &self,
        cluster: &Cluster,
        from: &Map,
        maps: &[Map],
        wanted: &str,
    ) -> Result<String, String> {
        let result = self.switch_quietly(cluster, from, maps, wanted).await;
        let (Ok(text) | Err(text)) = &result;
        self.say(from, text).await;
        result
    }

    async fn switch_quietly(
        &self,
        cluster: &Cluster,
        from: &Map,
        maps: &[Map],
        wanted: &str,
    ) -> Result<String, String> {
        let plainly = |fault: Fault| fault.message;
        let target = match choose(maps, wanted)? {
            Choice::Has(map) => map.clone(),
            Choice::New(kind) => {
                self.say(from, &format!("Adding {} to the cluster", title(kind)))
                    .await;
                self.add_for(cluster, from, kind).await.map_err(plainly)?
            }
        };
        if self.map_running(&target) {
            if target.doc.leaving {
                self.change_map(&target.id, |m| m.doc.leaving = false)
                    .await
                    .map_err(plainly)?;
            }
            return Ok(if target.id == from.id {
                "You are on that map".into()
            } else {
                format!("{} already runs. Travel through an obelisk", target.name)
            });
        }
        self.bring_up(cluster, &target, Some(from)).await
    }

    async fn tell(&self, from: Option<&Map>, text: &str) {
        if let Some(from) = from {
            self.say(from, text).await;
        }
    }

    /// Starts a map in place of its machine's empty ones, and tells the map it is asked from.
    pub(crate) async fn bring_up(
        &self,
        cluster: &Cluster,
        target: &Map,
        from: Option<&Map>,
    ) -> Result<String, String> {
        if let Some(why) = Self::map_starved(target) {
            return Err(why);
        }
        let plainly = |fault: Fault| fault.message;
        let here = from.map_or("", |m| m.id.as_str());
        let near = self.neighbours(&cluster.id, &target.machine, here).await;
        let (others, seen): (Vec<Map>, Vec<Neighbour>) = near.into_iter().unzip();
        let free = self.room(target).await.map_err(plainly)?;
        let limit = cluster.doc.per_machine.max(1) as usize;
        let first = make_room(&target.name, target.doc.memory_mb, free, limit, &seen)?;
        let empty: Vec<&Map> = others
            .iter()
            .zip(&seen)
            .filter(|(_, n)| n.stays.is_none())
            .map(|(m, _)| m)
            .collect();
        let close = async |maps: &[&Map]| {
            let work = maps.iter().map(|m| self.stop_map(&m.id, false));
            let results = futures_util::future::join_all(work).await;
            results.into_iter().collect::<Reply<Vec<()>>>()
        };
        if first {
            let names: Vec<&str> = empty.iter().map(|m| m.name.as_str()).collect();
            self.tell(
                from,
                &format!(
                    "Closing {} first, then starting {}",
                    names.join(" and "),
                    target.name
                ),
            )
            .await;
            close(&empty)
                .await
                .map_err(|f| format!("Couldn't close a map: {}", f.message))?;
        } else {
            self.tell(from, &format!("Starting {}", target.name)).await;
        }
        self.start_map(&target.id)
            .await
            .map_err(|f| format!("Couldn't start {}: {}", target.name, f.message))?;
        if !self.tell_until_ready(from, target).await {
            return Err(format!(
                "{} was started but isn't ready; the other maps stay open",
                target.name
            ));
        }
        // Only now, so nobody is left without a map when a start fails.
        if !first {
            let _ = close(&empty).await;
        }
        let mut leaving: Vec<Map> = others
            .into_iter()
            .filter(|m| m.cluster == cluster.id)
            .collect();
        if let Some(from) = from.filter(|from| !leaving.iter().any(|m| m.id == from.id)) {
            leaving.push(from.clone());
        }
        for map in leaving {
            // Read again: it may have been kept open meanwhile.
            if let Ok(map) = self.ark_map(&map.id).await
                && map.stays(now()).is_none()
                && self.map_running(&map)
            {
                let _ = self.change_map(&map.id, |m| m.doc.leaving = true).await;
            }
        }
        let after = match self.ark_map(here).await {
            Ok(map) if map.doc.leaving => {
                " This map closes once everyone has left; !keep stops that"
            }
            _ => "",
        };
        Ok(format!(
            "{} is ready. Travel through an obelisk.{after}",
            target.name
        ))
    }
}

type BTreeMapOffers = std::collections::BTreeMap<String, crate::servers::Offer>;

pub struct MapBusy(Games, String);
impl Drop for MapBusy {
    fn drop(&mut self) {
        lock(&self.0.ark).busy.remove(&self.1);
        self.0.ark_changed(&self.1);
    }
}

// ---- Routes: `/v1/games/ark`, for administrators, with every change audited. ----

type Answer = Reply<Json<Value>>;

pub fn routes<S: Clone + Send + Sync + 'static>(games: Games) -> Router<S> {
    crate::playit::routes(crate::hosts::routes(crate::ark_backups::routes(
        crate::ark_setup::routes(Router::new()),
    )))
    .route("/v1/games/ark", get(overview))
    .route("/v1/games/ark/clusters", post(create_cluster))
    .route(
        "/v1/games/ark/clusters/{id}",
        get(show_cluster).patch(edit_cluster).delete(remove_cluster),
    )
    .route("/v1/games/ark/clusters/{id}/maps", post(create_map))
    .route("/v1/games/ark/clusters/{id}/commands", get(commands))
    .route("/v1/games/ark/machines/{machine}/install", post(install))
    .route(
        "/v1/games/ark/maps/{id}",
        get(show_map).patch(edit_map).delete(remove_map),
    )
    .route("/v1/games/ark/maps/{id}/keep", put(keep).delete(release))
    .route("/v1/games/ark/maps/{id}/actions", post(act))
    .route("/v1/games/ark/maps/{id}/log", get(map_log))
    .route("/v1/games/ark/maps/{id}/rcon", post(send_rcon))
    .route("/v1/games/ark/maps/{id}/players", get(map_players))
    .with_state(games)
}

async fn overview(State(games): State<Games>, headers: HeaderMap) -> Answer {
    games.identity.admin(&headers).await?;
    let offers = games.offers().await?;
    let mut clusters = Vec::new();
    for cluster in games.clusters().await? {
        clusters.push(games.describe_cluster(&cluster, &offers).await?);
    }
    let mut machines = Vec::new();
    for (id, offer) in &offers {
        let doc = games.machine_doc(id).await?;
        let installing = lock(&games.ark).is_installing(id, "game");
        let free = offer
            .memory_mb
            .saturating_sub(games.free_memory_used(id).await?);
        let all: Vec<(String, u16)> = sqlx::query_as("SELECT machine_id,port FROM ark_maps")
            .fetch_all(&games.jobs.db)
            .await?;
        let block = machine_block(&all, id);
        let first = FIRST_PORT + block * BLOCK;
        machines.push(json!({
            "ports": [first, first + BLOCK - 1],
            "id": id, "installed": doc.installed, "installing": installing, "installed_at": doc.installed_at,
            "detail": doc.detail, "free_memory_bytes": free << 20, "memory_bytes": offer.memory_mb << 20, "networks": offer.networks.keys().collect::<Vec<_>>(),
        }));
    }
    let maps: Vec<Value> = MAPS
        .iter()
        .map(|(id, name, memory)| json!({"id": id, "name": name, "memory_bytes": memory << 20}))
        .collect();
    Ok(Json(
        json!({"clusters": clusters, "machines": machines, "maps": maps}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterDraft {
    name: String,
    allowed: Vec<String>,
    #[serde(default)]
    admins: Vec<String>,
    #[serde(default = "yes")]
    commands: bool,
    #[serde(default = "two")]
    per_machine: u32,
}
fn yes() -> bool {
    true
}
fn two() -> u32 {
    2
}

fn check_people(allowed: &[String], admins: &[String]) -> Reply<()> {
    if allowed.is_empty() || allowed.len() > 500 || !allowed.iter().all(|id| valid_steam_id(id)) {
        return Err(Fault::invalid(
            "Allow at least one player by their 17-digit Steam ID",
        ));
    }
    if !admins.iter().all(|id| allowed.contains(id)) {
        return Err(Fault::invalid(
            "Whoever may use map commands must also be allowed to join",
        ));
    }
    Ok(())
}

async fn create_cluster(
    State(games): State<Games>,
    headers: HeaderMap,
    Json(draft): Json<ClusterDraft>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    let name = draft.name.trim();
    if !plain(name, 63) {
        return Err(Fault::invalid(
            "Give the cluster a name of letters, digits, spaces, _ and -",
        ));
    }
    check_people(&draft.allowed, &draft.admins)?;
    if !(1..=8).contains(&draft.per_machine) {
        return Err(Fault::invalid(
            "A machine runs between 1 and 8 maps at once",
        ));
    }
    let doc = ClusterDoc {
        key: random(12),
        allowed: draft.allowed,
        admins: draft.admins,
        commands: draft.commands,
        per_machine: draft.per_machine,
        mods: Vec::new(),
        rules: std::collections::BTreeMap::new(),
        extra: std::collections::BTreeMap::new(),
        no_wake: false,
    };
    let id = random(6);
    sqlx::query("INSERT INTO ark_clusters(id,name,document) VALUES(?,?,?)")
        .bind(&id)
        .bind(name)
        .bind(serde_json::to_string(&doc).map_err(|_| Fault::internal())?)
        .execute(&games.jobs.db)
        .await?;
    games.record(&actor, "ark.cluster.create", &id).await?;
    let cluster = games.cluster(&id).await?;
    Ok((
        StatusCode::CREATED,
        Json(
            games
                .describe_cluster(&cluster, &games.offers().await?)
                .await?,
        ),
    ))
}

async fn show_cluster(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Answer {
    games.identity.admin(&headers).await?;
    let cluster = games.cluster(&id).await?;
    Ok(Json(
        games
            .describe_cluster(&cluster, &games.offers().await?)
            .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClusterEdit {
    revision: i64,
    name: Option<String>,
    allowed: Option<Vec<String>>,
    admins: Option<Vec<String>>,
    commands: Option<bool>,
    join_starts: Option<bool>,
    per_machine: Option<u32>,
}

async fn edit_cluster(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(edit): Json<ClusterEdit>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    let cluster = games.cluster(&id).await?;
    if cluster.revision != edit.revision {
        return Err(Fault::conflict(
            "Someone changed the cluster meanwhile; load it again",
        ));
    }
    let allowed = edit.allowed.clone().unwrap_or(cluster.doc.allowed.clone());
    let admins = edit.admins.clone().unwrap_or(cluster.doc.admins.clone());
    check_people(&allowed, &admins)?;
    if let Some(name) = &edit.name
        && !plain(name.trim(), 63)
    {
        return Err(Fault::invalid(
            "Give the cluster a name of letters, digits, spaces, _ and -",
        ));
    }
    if edit.per_machine.is_some_and(|n| !(1..=8).contains(&n)) {
        return Err(Fault::invalid(
            "A machine runs between 1 and 8 maps at once",
        ));
    }
    let next = games
        .change_cluster(&id, |c| {
            if let Some(name) = edit.name {
                c.name = name.trim().to_owned();
            }
            c.doc.allowed = allowed;
            c.doc.admins = admins;
            if let Some(on) = edit.commands {
                c.doc.commands = on;
            }
            if let Some(on) = edit.join_starts {
                c.doc.no_wake = !on;
            }
            if let Some(n) = edit.per_machine {
                c.doc.per_machine = n;
            }
        })
        .await?;
    games.record(&actor, "ark.cluster.edit", &id).await?;
    Ok(Json(
        games
            .describe_cluster(&next, &games.offers().await?)
            .await?,
    ))
}

async fn remove_cluster(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let actor = games.identity.admin(&headers).await?;
    games.cluster(&id).await?;
    if !games.ark_maps(Some(&id)).await?.is_empty() {
        return Err(Fault::conflict("Delete the cluster's maps first"));
    }
    sqlx::query("DELETE FROM ark_clusters WHERE id=?")
        .bind(&id)
        .execute(&games.jobs.db)
        .await?;
    games.record(&actor, "ark.cluster.delete", &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn commands(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Answer {
    games.identity.admin(&headers).await?;
    let rows: Vec<(i64, String, String, String)> = sqlx::query_as(
        "SELECT time,player,text,outcome FROM ark_commands WHERE cluster_id=? ORDER BY time DESC, id DESC LIMIT 100",
    )
    .bind(&id)
    .fetch_all(&games.jobs.db)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|(time, player, text, outcome)| json!({"time":time,"player":player,"text":text,"outcome":outcome}))
        .collect();
    Ok(Json(json!({"items": items})))
}

async fn install(
    State(games): State<Games>,
    Path(machine): Path<String>,
    headers: HeaderMap,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    if !games.offers().await?.contains_key(&machine) {
        return Err(Fault::invalid("This machine doesn't host games"));
    }
    let running = games
        .ark_maps(None)
        .await?
        .iter()
        .any(|m| m.machine == machine && games.map_running(m));
    if running {
        return Err(Fault::conflict("Stop every ARK map on this machine first"));
    }
    if lock(&games.ark).installing.contains_key(&machine) {
        return Err(Fault::conflict(
            "ARK or a mod is already being installed on this machine",
        ));
    }
    games.record(&actor, "ark.install", &machine).await?;
    let me = games.clone();
    let target = machine.clone();
    tokio::spawn(async move {
        let _ = me.install_ark(&target).await;
    });
    // Answers at once: the download is about 23 GB.
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"machine_id": machine, "installing": true})),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapDraft {
    map: String,
    name: String,
    machine_id: String,
    memory_bytes: Option<u64>,
    network: String,
    #[serde(default = "ten")]
    max_players: u32,
    port: Option<u16>,
}
fn ten() -> u32 {
    10
}

impl Games {
    /// Checks a new map and puts it in the cluster.
    async fn add_map(&self, cluster: &str, draft: MapDraft) -> Reply<Map> {
        let _adding = self.adding.lock().await;
        self.cluster(cluster).await?;
        let name = draft.name.trim();
        if !plain(name, 63) {
            return Err(Fault::invalid(
                "Give the map a server name of letters, digits, spaces, _ and -",
            ));
        }
        if !ARK_MAPS.contains(&draft.map.as_str()) {
            return Err(Fault::invalid("Choose one of ARK's maps"));
        }
        if !(1..=127).contains(&draft.max_players) {
            return Err(Fault::invalid("Between 1 and 127 players can join a map"));
        }
        let offers = self.offers().await?;
        let offer = offers
            .get(&draft.machine_id)
            .ok_or_else(|| Fault::invalid("This machine doesn't host games"))?;
        if !offer.networks.contains_key(&draft.network) {
            return Err(Fault::invalid(format!(
                "This machine isn't set up for the “{}” network",
                draft.network
            )));
        }
        let suggested = MAPS.iter().find(|m| m.0 == draft.map).map_or(7168, |m| m.2);
        let memory_mb = draft.memory_bytes.map_or(suggested, |b| b >> 20);
        if !(4096..=32768).contains(&memory_mb) {
            return Err(Fault::invalid(
                "An ARK map needs between 4 and 32 GB of memory",
            ));
        }
        // Checked against what runs when the map starts; here only that it can ever fit.
        if memory_mb > offer.memory_mb {
            return Err(Fault::invalid(
                "The machine doesn't have that much memory for games",
            ));
        }
        // Every map is listed at the home's one public address, so ports are unique across
        // machines; each machine has a block of its own, which one forward can send to it.
        let all: Vec<(String, u16)> = sqlx::query_as("SELECT machine_id,port FROM ark_maps")
            .fetch_all(&self.jobs.db)
            .await?;
        let used: Vec<u16> = all.iter().map(|(_, p)| *p).collect();
        let block = machine_block(&all, &draft.machine_id);
        let overlaps = |port: u16| used.iter().any(|u| port < u + PORTS && *u < port + PORTS);
        let port = match draft.port {
            Some(port) if !(1024..=65530).contains(&port) => {
                return Err(Fault::invalid("The port must be between 1024 and 65530"));
            }
            Some(port) if overlaps(port) => {
                return Err(Fault::conflict("Another map uses ports next to that one"));
            }
            Some(port) => port,
            None => (0..BLOCK / PORTS)
                .map(|n| FIRST_PORT + block * BLOCK + n * PORTS)
                .find(|p| !overlaps(*p))
                .ok_or_else(|| Fault::conflict("No free ports for another map on this machine"))?,
        };
        let doc = MapDoc {
            map: draft.map,
            memory_mb,
            network: draft.network,
            max_players: draft.max_players,
            rcon: random(16),
            ..Default::default()
        };
        let id = random(6);
        sqlx::query(
            "INSERT INTO ark_maps(id,cluster_id,machine_id,name,port,document) VALUES(?,?,?,?,?,?)",
        )
        .bind(&id)
        .bind(cluster)
        .bind(&draft.machine_id)
        .bind(name)
        .bind(port)
        .bind(serde_json::to_string(&doc).map_err(|_| Fault::internal())?)
        .execute(&self.jobs.db)
        .await?;
        self.ark_changed(cluster);
        self.ark_map(&id).await
    }
}

async fn create_map(
    State(games): State<Games>,
    Path(cluster): Path<String>,
    headers: HeaderMap,
    Json(draft): Json<MapDraft>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    let map = games.add_map(&cluster, draft).await?;
    games.record(&actor, "ark.map.create", &map.id).await?;
    let offers = games.offers().await?;
    Ok((
        StatusCode::CREATED,
        Json(games.describe_map(&map, &offers).await),
    ))
}

async fn show_map(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Answer {
    games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    Ok(Json(games.describe_map(&map, &games.offers().await?).await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapEdit {
    revision: i64,
    name: Option<String>,
    memory_bytes: Option<u64>,
    max_players: Option<u32>,
    network: Option<String>,
    role: Option<Role>,
}

async fn edit_map(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(edit): Json<MapEdit>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    if map.revision != edit.revision {
        return Err(Fault::conflict(
            "Someone changed the map meanwhile; load it again",
        ));
    }
    if games.map_running(&map) && (edit.memory_bytes.is_some() || edit.network.is_some()) {
        return Err(Fault::conflict(
            "Stop the map to change its memory or network",
        ));
    }
    if edit.name.as_deref().is_some_and(|n| !plain(n.trim(), 63)) {
        return Err(Fault::invalid(
            "Give the map a server name of letters, digits, spaces, _ and -",
        ));
    }
    if edit.max_players.is_some_and(|n| !(1..=127).contains(&n)) {
        return Err(Fault::invalid("Between 1 and 127 players can join a map"));
    }
    let offers = games.offers().await?;
    if let Some(network) = &edit.network
        && !offers
            .get(&map.machine)
            .is_some_and(|o| o.networks.contains_key(network))
    {
        return Err(Fault::invalid(format!(
            "This machine isn't set up for the “{network}” network"
        )));
    }
    if let Some(bytes) = edit.memory_bytes {
        let mb = bytes >> 20;
        let offer = offers
            .get(&map.machine)
            .ok_or_else(|| Fault::invalid("This machine doesn't host games"))?;
        if !(4096..=32768).contains(&mb) || mb > offer.memory_mb {
            return Err(Fault::invalid(
                "The machine doesn't have that much memory left for games",
            ));
        }
    }
    let next = games
        .change_map(&id, |m| {
            if let Some(name) = edit.name {
                m.name = name.trim().to_owned();
            }
            if let Some(bytes) = edit.memory_bytes {
                m.doc.memory_mb = bytes >> 20;
                if m.doc
                    .out_of_memory_mb
                    .is_some_and(|had| had < m.doc.memory_mb)
                {
                    m.doc.out_of_memory_mb = None;
                    m.doc.crashed = false;
                    m.doc.wanted = false;
                    m.doc.detail = None;
                }
            }
            if let Some(n) = edit.max_players {
                m.doc.max_players = n;
            }
            if let Some(network) = edit.network {
                m.doc.network = network;
            }
            if let Some(role) = edit.role {
                m.doc.role = role;
                m.doc.leaving &= role != Role::Home;
            }
        })
        .await?;
    games.record(&actor, "ark.map.edit", &id).await?;
    Ok(Json(games.describe_map(&next, &offers).await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeepDraft {
    /// Until released when missing.
    hours: Option<u32>,
    #[serde(default)]
    reason: String,
}

async fn keep(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(draft): Json<KeepDraft>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    games.ark_map(&id).await?;
    if draft.hours.is_some_and(|h| !(1..=720).contains(&h)) {
        return Err(Fault::invalid("Keep it open for 1 to 720 hours"));
    }
    let reason = draft.reason.trim();
    if reason.chars().count() > 60 || reason.chars().any(char::is_control) {
        return Err(Fault::invalid("Give a reason of up to 60 characters"));
    }
    let keep = Keep {
        until: draft.hours.map(|h| now() + i64::from(h) * 3600),
        reason: reason.into(),
    };
    let map = games.set_keep(&id, Some(keep)).await?;
    games.record(&actor, "ark.map.keep", &id).await?;
    Ok(Json(games.describe_map(&map, &games.offers().await?).await))
}

async fn release(State(games): State<Games>, Path(id): Path<String>, headers: HeaderMap) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    games.ark_map(&id).await?;
    let map = games.set_keep(&id, None).await?;
    games.record(&actor, "ark.map.release", &id).await?;
    Ok(Json(games.describe_map(&map, &games.offers().await?).await))
}

async fn remove_map(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Reply<StatusCode> {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    let data = query.get("data").is_some_and(|d| d == "true");
    let _busy = games.claim_map(&id, "deleting")?;
    games
        .ask_ark::<Value>(
            &map.machine,
            Call::ArkDelete {
                id: id.clone(),
                data,
            },
            400,
        )
        .await?;
    sqlx::query("DELETE FROM ark_maps WHERE id=?")
        .bind(&id)
        .execute(&games.jobs.db)
        .await?;
    lock(&games.ark).rows.remove(&id);
    if data {
        games.drop_backups(&id).await?;
    }
    games
        .record(
            &actor,
            if data {
                "ark.map.delete_all"
            } else {
                "ark.map.delete"
            },
            &id,
        )
        .await?;
    games.ark_changed(&map.cluster);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Action {
    action: String,
}

async fn act(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Action>,
) -> Reply<(StatusCode, Json<Value>)> {
    let actor = games.identity.admin(&headers).await?;
    perform(games, actor, &id, &input.action).await
}

/// Does what `act` was asked for. Whoever calls it has checked that `actor` may.
pub(crate) async fn perform(
    games: Games,
    actor: String,
    id: &str,
    action: &str,
) -> Reply<(StatusCode, Json<Value>)> {
    let map = games.ark_map(id).await?;
    let running = games.map_running(&map);
    let id = id.to_owned();
    match action {
        "start" if running => return Err(Fault::conflict("The map already runs")),
        "start" => {
            let free = games.room(&map).await?;
            if free < map.doc.memory_mb {
                return Err(Fault::conflict(Games::no_room(&map, free)));
            }
        }
        "stop" | "kill" | "restart" => {}
        "save" => {
            games.record(&actor, "ark.save", &id).await?;
            let text = games.rcon(&map, "SaveWorld").await?;
            return Ok((StatusCode::OK, Json(json!({"text": text}))));
        }
        _ => return Err(Fault::invalid("Unknown action")),
    }
    games.record(&actor, &format!("ark.{action}"), &id).await?;
    let me = games.clone();
    let doing = action.to_owned();
    tokio::spawn(async move {
        let result = match doing.as_str() {
            "start" => me.start_map(&id).await,
            "stop" => me.stop_map(&id, false).await,
            "kill" => me.stop_map(&id, true).await,
            _ => me.restart_map(&id).await,
        };
        if let Err(fault) = result {
            let _ = me
                .change_map(&id, |m| m.doc.detail = Some(fault.message))
                .await;
        }
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"id": map.id, "action": action})),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rcon {
    command: String,
}

async fn send_rcon(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Rcon>,
) -> Answer {
    let actor = games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    let command = input.command.trim();
    let shown: String = command.chars().take(200).collect();
    games
        .record(&actor, "ark.rcon", &format!("{id}: {shown}"))
        .await?;
    let text = games.rcon(&map, command).await?;
    Ok(Json(json!({"text": text})))
}

/// The map's log, line by line, over a WebSocket. Commands go over `rcon`.
async fn map_log(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Reply<Response> {
    games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    let call = Call::ArkLogs { id, tail: 500 };
    let session = games.hub.open(&map.machine, &call).await?;
    Ok(ws.max_message_size(1024).on_upgrade(async move |socket| {
        let input = |_| async { Err(Fault::invalid("Send commands over RCON")) };
        pump(
            socket,
            session,
            games.identity.clone(),
            headers,
            false,
            input,
        )
        .await
    }))
}

async fn map_players(
    State(games): State<Games>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Answer {
    games.identity.admin(&headers).await?;
    let map = games.ark_map(&id).await?;
    if !games.map_running(&map) {
        return Ok(Json(json!({"items": []})));
    }
    let list = players(&games.rcon(&map, "ListPlayers").await?);
    lock(&games.ark)
        .players
        .insert(map.id.clone(), list.clone());
    let items: Vec<Value> = list
        .into_iter()
        .map(|(name, id)| json!({"name": name, "steam_id": id}))
        .collect();
    Ok(Json(json!({"items": items})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_chat_and_leaves_out_the_server() {
        let text =
            "SERVER: Jadro: Starting\nRex (Rex Rider): !map center\nBob: hello\n\nJadro: x\n";
        assert_eq!(
            chat_lines(text),
            vec![
                ("Rex (Rex Rider)".into(), "!map center".into()),
                ("Bob".into(), "hello".into())
            ]
        );
        assert!(chat_lines("Server received, But no response!! \n").is_empty());
    }

    #[test]
    fn understands_the_commands() {
        assert_eq!(command("!maps"), Some(("maps", String::new())));
        assert_eq!(command("/cluster"), Some(("maps", String::new())));
        assert_eq!(
            command("!map The Center"),
            Some(("map", "The Center".into()))
        );
        assert_eq!(
            command("!cluster Ragnarok"),
            Some(("map", "Ragnarok".into()))
        );
        assert_eq!(command("!kick Bob"), None);
        assert_eq!(command("map center"), None);
    }

    #[test]
    fn matches_speakers_to_steam_ids() {
        let list = players("0. Rex, 76561198000000007\n1. Bob, 76561198000000001 \n");
        assert_eq!(list.len(), 2);
        assert_eq!(
            speaker_id("Rex (Rex Rider)", &list).as_deref(),
            Some("76561198000000007")
        );
        assert_eq!(
            speaker_id("Someone (Bob)", &list).as_deref(),
            Some("76561198000000001")
        );
        assert_eq!(speaker_id("Eve", &list), None);
        assert!(players("No Players Connected").is_empty());
    }

    #[test]
    fn each_machine_has_its_own_ports() {
        let maps = vec![("server".to_owned(), 7777), ("server".to_owned(), 7781)];
        assert_eq!(machine_block(&maps, "server"), 0);
        assert_eq!(machine_block(&maps, "pc"), 1);
        let maps = vec![("server".to_owned(), 7777), ("pc".to_owned(), 7841)];
        assert_eq!(machine_block(&maps, "pc"), 1);
        assert_eq!(machine_block(&maps, "third"), 2);
    }
}
