//! Game servers: Minecraft Java servers in their own containers.
//!
//! Core keeps what each server should be, talks to the download sites and checks every file. The
//! machine's Agent runs the container and reaches the server's folder, and nothing else.

mod access;
mod addons;
mod ark;
mod ark_backups;
mod ark_doors;
mod ark_ini;
mod ark_roles;
mod ark_settings;
mod ark_setup;
mod ark_start;
mod ark_sync;
mod backups;
mod configs;
mod content;
mod files;
mod hosts;
mod memory;
mod packs;
mod playit;
mod routes;
mod servers;
mod software;
mod sources;
mod steam;
mod tasks;
mod terraria;
mod transfer;
mod unturned;
mod unturned_files;
mod valheim;
mod watch;
mod web;
mod zomboid;
mod zomboid_files;

use jadro_identity::Identity;
use jadro_link::{Fault, Hub, Jobs, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    ops::Deref,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::broadcast;

pub use routes::routes as minecraft_routes;

/// Every game route.
pub fn routes<S: Clone + Send + Sync + 'static>(games: Games) -> axum::Router<S> {
    minecraft_routes(games.clone())
        .merge(ark::routes(games.clone()))
        .merge(access::routes(games))
        // Configuration files may have 1 MiB, and chunks of uploads 4 MiB. Without this, Core's own
        // 8 KiB would hold.
        .layer(axum::extract::DefaultBodyLimit::max(8 << 20))
}

#[derive(Clone)]
pub struct Games(Arc<Inner>);

pub struct Inner {
    identity: Identity,
    jobs: Jobs,
    hub: Hub,
    web: web::Web,
    root: PathBuf,
    live: Mutex<HashMap<String, watch::Live>>,
    ark: Mutex<ark::Live>,
    busy: Mutex<HashMap<String, &'static str>>,
    /// The newest release of each kind of server.
    newest: Mutex<HashMap<String, String>>,
    uploads: tokio::sync::Mutex<HashMap<String, transfer::Upload>>,
    /// Held while a game's record is read, changed and stored.
    writing: tokio::sync::Mutex<()>,
    /// Held while an ARK map's configuration is read, changed and stored.
    configuring: tokio::sync::Mutex<()>,
    playit: Mutex<playit::Live>,
    playit_poke: tokio::sync::Notify,
    /// Held while a machine's copy of a Steam game changes or a server starts from it.
    steam: tokio::sync::Mutex<()>,
    /// Servers whose new mods are being looked into.
    learning: Mutex<std::collections::BTreeSet<String>>,
    /// Held while an ARK map gets its ports.
    adding: tokio::sync::Mutex<()>,
    events: broadcast::Sender<Value>,
}
impl Deref for Games {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

/// A server's record.
#[derive(Clone)]
pub struct Game {
    pub id: String,
    pub machine: String,
    pub name: String,
    pub port: u16,
    pub revision: i64,
    pub doc: Doc,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Doc {
    pub kind: String,
    pub version: String,
    /// The mod loader's version.
    pub loader: Option<String>,
    pub image: String,
    pub arguments: Vec<String>,
    pub memory_mb: u64,
    pub networks: Vec<String>,
    pub world: String,
    pub max_players: u32,
    pub motd: String,
    pub whitelist: bool,
    pub online_mode: bool,
    pub installed: bool,
    /// It should run, so stopping by itself is a crash.
    pub wanted: bool,
    pub crashed: bool,
    pub detail: Option<String>,
    /// The limit it had when it last ran out of memory, until it starts again.
    pub out_of_memory_mb: Option<u64>,
    /// Settings for server.properties that apply at the next start.
    pub pending: BTreeMap<String, String>,
    pub schedules: Vec<backups::Schedule>,
    pub pack: Option<packs::Pack>,
    /// Where people on the internet join: the address playit gave it, or one its owner entered for
    /// a tunnel that was set up outside Jadro.
    pub public_address: Option<String>,
    /// Anyone on the internet can join through playit.
    pub playit: bool,
    /// Its tunnel there.
    pub tunnel: Option<String>,
    pub valheim: Option<valheim::Valheim>,
    pub zomboid: Option<zomboid::Zomboid>,
    pub terraria: Option<terraria::Terraria>,
    pub unturned: Option<unturned::Unturned>,
    /// When the machine's copy of a game from Steam was last compared with Steam.
    pub steam_checked: i64,
}

impl Game {
    pub fn fit(&self) -> sources::Fit {
        sources::Fit {
            kind: self.doc.kind.clone(),
            game: self.doc.version.clone(),
        }
    }
    /// Where its mods or plugins are.
    pub fn addon_folder(&self) -> Option<&'static str> {
        if software::takes_mods(&self.doc.kind) {
            Some("mods")
        } else if software::takes_plugins(&self.doc.kind) {
            Some("plugins")
        } else {
            None
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// Says what a server is doing, and keeps a second change out until it is dropped.
pub struct Busy(Games, String);
impl Drop for Busy {
    fn drop(&mut self) {
        lock(&self.0.busy).remove(&self.1);
        self.0.changed(&self.1);
    }
}

impl Games {
    /// Off unless `JADRO_GAMES_ROOT` names a folder for downloads and uploads.
    pub async fn configure(
        identity: Identity,
        jobs: Jobs,
        hub: Hub,
    ) -> anyhow::Result<Option<Self>> {
        let Some(root) = std::env::var_os("JADRO_GAMES_ROOT").map(PathBuf::from) else {
            return Ok(None);
        };
        anyhow::ensure!(root.is_absolute(), "JADRO_GAMES_ROOT must be absolute");
        for folder in ["tmp", "uploads", "packs"] {
            tokio::fs::create_dir_all(root.join(folder)).await?;
        }
        // Nothing half-finished survives a restart.
        for folder in ["tmp", "uploads"] {
            tokio::fs::remove_dir_all(root.join(folder)).await?;
            tokio::fs::create_dir(root.join(folder)).await?;
        }
        let games = Self(Arc::new(Inner {
            identity,
            jobs,
            hub,
            web: web::Web::new(&root)?,
            root,
            live: Mutex::default(),
            ark: Mutex::default(),
            configuring: tokio::sync::Mutex::default(),
            playit: Mutex::default(),
            playit_poke: tokio::sync::Notify::new(),
            steam: tokio::sync::Mutex::default(),
            learning: Mutex::default(),
            adding: tokio::sync::Mutex::default(),
            busy: Mutex::default(),
            newest: Mutex::default(),
            uploads: tokio::sync::Mutex::default(),
            writing: tokio::sync::Mutex::default(),
            events: broadcast::channel(256).0,
        }));
        tokio::spawn(games.clone().watch());
        tokio::spawn(games.clone().watch_ark());
        tokio::spawn(games.clone().sync_clusters());
        tokio::spawn(games.clone().watch_doors());
        tokio::spawn(games.clone().keep_worlds());
        tokio::spawn(games.clone().keep_versions());
        tokio::spawn(games.clone().keep_schedules());
        tokio::spawn(games.clone().keep_playit());
        Ok(Some(games))
    }

    fn claim(&self, id: &str, doing: &'static str) -> Reply<Busy> {
        let mut busy = lock(&self.busy);
        if let Some(doing) = busy.get(id) {
            return Err(Fault::conflict(format!("The server is busy ({doing})")));
        }
        busy.insert(id.to_owned(), doing);
        drop(busy);
        self.changed(id);
        Ok(Busy(self.clone(), id.to_owned()))
    }
    fn doing(&self, id: &str) -> Option<&'static str> {
        lock(&self.busy).get(id).copied()
    }
    fn changed(&self, id: &str) {
        let _ = self.events.send(json!({"type":"game.changed","id":id}));
    }

    async fn find(&self, id: &str) -> Reply<Game> {
        let all = self.load(Some(id), false).await?;
        all.into_iter().next().ok_or_else(Fault::missing)
    }
    async fn load(&self, id: Option<&str>, removed: bool) -> Reply<Vec<Game>> {
        type Row = (String, String, String, u16, i64, String);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT id,machine_id,name,port,revision,document FROM games
             WHERE (removed_at IS NOT NULL)=? AND (? IS NULL OR id=?) ORDER BY name COLLATE NOCASE, id",
        )
        .bind(removed)
        .bind(id)
        .bind(id)
        .fetch_all(&self.jobs.db)
        .await?;
        rows.into_iter()
            .map(|(id, machine, name, port, revision, doc)| {
                Ok(Game {
                    doc: serde_json::from_str(&doc).map_err(|_| Fault::internal())?,
                    id,
                    machine,
                    name,
                    port,
                    revision,
                })
            })
            .collect()
    }

    /// Changes a record. Its revision moves on, so an older copy can't overwrite it.
    async fn change(&self, id: &str, edit: impl FnOnce(&mut Game)) -> Reply<Game> {
        let _writing = self.writing.lock().await;
        let mut game = self.find(id).await?;
        edit(&mut game);
        game.revision += 1;
        let document = serde_json::to_string(&game.doc).map_err(|_| Fault::internal())?;
        sqlx::query("UPDATE games SET name=?,port=?,revision=?,document=? WHERE id=?")
            .bind(&game.name)
            .bind(game.port)
            .bind(game.revision)
            .bind(document)
            .bind(id)
            .execute(&self.jobs.db)
            .await
            .map_err(servers::port_taken)?;
        drop(_writing);
        self.changed(id);
        Ok(game)
    }
}
