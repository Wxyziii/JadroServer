//! Making, installing, starting and stopping servers.

use crate::{
    Busy, Doc, Game, Games,
    content::set_property,
    software,
    transfer::Content,
    web::{Saved, Scratch},
};
use jadro_containers::contract::{Call, FileCall, GameSpec};
use jadro_link::{Fault, Reply};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
pub struct World {
    name: String,
    seed: Option<String>,
    difficulty: String,
    gamemode: String,
    #[serde(default)]
    hardcore: bool,
}
#[derive(Deserialize)]
pub struct Draft {
    pub name: String,
    pub machine_id: String,
    #[serde(rename = "type")]
    kind: String,
    version: String,
    memory_bytes: u64,
    port: Option<u16>,
    world: World,
    max_players: u32,
    #[serde(default)]
    motd: String,
    whitelist: bool,
    online_mode: bool,
    networks: Vec<String>,
    /// Anyone on the internet can join, through playit.
    #[serde(default)]
    playit: bool,
    #[serde(default)]
    accept_eula: bool,
}
#[derive(Deserialize)]
pub struct Edit {
    pub revision: i64,
    name: Option<String>,
    memory_bytes: Option<u64>,
    port: Option<u16>,
    networks: Option<Vec<String>>,
    /// An empty text removes it.
    public_address: Option<String>,
    playit: Option<bool>,
}

/// A host name or IP address with an optional port, as players type it into Minecraft.
pub fn valid_public_address(text: &str) -> bool {
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (text, None),
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p > 0));
    host_ok && port_ok
}

pub fn port_taken(error: sqlx::Error) -> Fault {
    if error
        .as_database_error()
        .is_some_and(|e| e.is_unique_violation())
    {
        Fault::conflict("Another game server uses this port")
    } else {
        error.into()
    }
}

fn plain(text: &str, longest: usize) -> bool {
    text.chars().count() <= longest && !text.chars().any(char::is_control)
}

/// The address entry for a public tunnel, split as players see it.
fn public_address(text: &str) -> Value {
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => (host, port.parse::<u16>().unwrap_or(25565)),
        None => (text, 25565),
    };
    json!({"network":"public","host":host,"port":port})
}

/// What a machine offers for games.
pub struct Offer {
    pub memory_mb: u64,
    pub networks: BTreeMap<String, String>,
    /// Games from Steam that the machine's Agent knows.
    pub steam: Vec<String>,
}

impl Games {
    pub(crate) async fn offers(&self) -> Reply<BTreeMap<String, Offer>> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id,json_extract(live,'$.games') FROM machines
             WHERE revoked_at IS NULL AND json_extract(live,'$.games') IS NOT NULL",
        )
        .fetch_all(&self.jobs.db)
        .await?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, offer)| {
                let offer: Value = serde_json::from_str(&offer).ok()?;
                let networks = serde_json::from_value(offer["networks"].clone()).ok()?;
                let memory_mb = offer["memory_mb"].as_u64()?;
                Some((
                    id,
                    Offer {
                        memory_mb,
                        networks,
                        steam: serde_json::from_value(offer["steam"].clone()).unwrap_or_default(),
                    },
                ))
            })
            .collect())
    }

    /// Memory that no running server holds, in MB. Stopped servers hold none; a start checks.
    pub(crate) async fn free_memory(
        &self,
        machine: &str,
        offer: &Offer,
        besides: &str,
    ) -> Reply<u64> {
        let all = self.load(None, false).await?;
        let used: u64 = all
            .iter()
            .filter(|g| g.machine == machine && g.id != besides && self.running(g))
            .map(|g| g.doc.memory_mb)
            .sum();
        let ark = self.ark_memory(machine, "").await?;
        Ok(offer.memory_mb.saturating_sub(used + ark))
    }

    /// Memory promised to servers and ARK maps on a machine, in MB.
    pub(crate) async fn free_memory_used(&self, machine: &str) -> Reply<u64> {
        let minecraft: u64 = self
            .load(None, false)
            .await?
            .iter()
            .filter(|g| g.machine == machine && self.running(g))
            .map(|g| g.doc.memory_mb)
            .sum();
        Ok(minecraft + self.ark_memory(machine, "").await?)
    }

    /// A server strangers can reach needs real accounts, or anyone could take any player's name.
    /// The other games have rules of their own.
    pub(crate) async fn check_public(&self, machine: &str, doc: &Doc) -> Reply<()> {
        if let Some(problem) = crate::playit::problem(doc) {
            return Err(Fault::conflict(problem));
        }
        if !doc.online_mode {
            return Err(Fault::conflict(
                "Turn on online-mode first. Without real Minecraft accounts, anyone on the internet could join under any player's name",
            ));
        }
        if !self.playit_connected(machine).await? {
            return Err(Fault::conflict("Connect playit on this machine first"));
        }
        Ok(())
    }

    pub(crate) async fn check_place(
        &self,
        machine: &str,
        (memory_mb, least): (u64, u64),
        port: u16,
        networks: &[String],
    ) -> Reply<()> {
        let offers = self.offers().await?;
        let offer = offers
            .get(machine)
            .ok_or_else(|| Fault::invalid("This machine doesn't host games"))?;
        if memory_mb < least {
            return Err(Fault::invalid(format!(
                "The game needs at least {} GB of memory",
                least / 1024
            )));
        }
        // What runs right now doesn't matter yet: only a start needs the memory to be free.
        if memory_mb > offer.memory_mb {
            return Err(Fault::invalid(format!(
                "This machine gives games {} GB of memory in all",
                offer.memory_mb / 1024
            )));
        }
        if port < 1024 {
            return Err(Fault::invalid("The port must be between 1024 and 65535"));
        }
        // Rootless Docker can publish a port on one address only.
        if networks.len() > 1 {
            return Err(Fault::invalid(
                "A game server listens on one network. Choose your home network or Tailscale",
            ));
        }
        if let Some(missing) = networks.iter().find(|n| !offer.networks.contains_key(*n)) {
            return Err(Fault::invalid(format!(
                "This machine isn't set up for the “{missing}” network. Its administrator adds it with JADRO_GAMES_NETWORKS"
            )));
        }
        Ok(())
    }

    pub(crate) async fn create(&self, draft: Draft) -> Reply<Game> {
        let name = draft.name.trim();
        if name.is_empty() || !plain(name, 64) {
            return Err(Fault::invalid(
                "Give the server a name of at most 64 characters",
            ));
        }
        if !draft.accept_eula {
            return Err(Fault::invalid("Accept the Minecraft EULA to continue"));
        }
        let world = &draft.world;
        if world.name.is_empty()
            || world.name.starts_with('.')
            || world.name.len() > 64
            || !world
                .name
                .chars()
                .all(|c| c.is_alphanumeric() || " _-.".contains(c))
        {
            return Err(Fault::invalid("Give the world a plain name"));
        }
        let seed = world.seed.clone().unwrap_or_default();
        if !matches!(
            world.difficulty.as_str(),
            "peaceful" | "easy" | "normal" | "hard"
        ) || !matches!(
            world.gamemode.as_str(),
            "survival" | "creative" | "adventure" | "spectator"
        ) || !plain(&seed, 100)
            || !plain(&draft.motd, 200)
            || !(1..=1000).contains(&draft.max_players)
        {
            return Err(Fault::invalid("The world's settings are invalid"));
        }
        if draft.networks.is_empty() {
            return Err(Fault::invalid("Choose at least one network"));
        }
        let versions = self.web.games(&draft.kind).await?;
        if !versions.iter().any(|v| v.0 == draft.version) {
            return Err(Fault::invalid("Choose a version from the list"));
        }
        self.note_newest(&draft.kind, &versions);
        let used: Vec<u16> =
            sqlx::query_scalar("SELECT port FROM games WHERE machine_id=? AND removed_at IS NULL")
                .bind(&draft.machine_id)
                .fetch_all(&self.jobs.db)
                .await?;
        let port = draft
            .port
            .unwrap_or_else(|| (25565..26565).find(|p| !used.contains(p)).unwrap_or(25565));
        let memory_mb = draft.memory_bytes >> 20;
        self.check_place(&draft.machine_id, (memory_mb, 1024), port, &draft.networks)
            .await?;
        let whitelist = draft.whitelist || draft.playit;
        let text = |value: &dyn ToString| value.to_string();
        let pending = [
            ("level-name", world.name.clone()),
            ("level-seed", seed),
            ("difficulty", world.difficulty.clone()),
            ("gamemode", world.gamemode.clone()),
            ("hardcore", text(&world.hardcore)),
            ("max-players", text(&draft.max_players)),
            ("motd", draft.motd.clone()),
            ("white-list", text(&whitelist)),
            ("enforce-whitelist", text(&whitelist)),
            ("online-mode", text(&draft.online_mode)),
        ];
        let doc = Doc {
            kind: draft.kind,
            version: draft.version,
            memory_mb,
            networks: draft.networks,
            world: draft.world.name,
            max_players: draft.max_players,
            motd: draft.motd,
            whitelist,
            playit: draft.playit,
            online_mode: draft.online_mode,
            pending: pending
                .into_iter()
                .map(|(k, v)| (k.to_owned(), v))
                .collect(),
            ..Default::default()
        };
        if doc.playit {
            self.check_public(&draft.machine_id, &doc).await?;
        }
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        let document = serde_json::to_string(&doc).map_err(|_| Fault::internal())?;
        sqlx::query("INSERT INTO games(id,machine_id,name,port,document) VALUES(?,?,?,?,?)")
            .bind(&id)
            .bind(&draft.machine_id)
            .bind(name)
            .bind(port)
            .bind(document)
            .execute(&self.jobs.db)
            .await
            .map_err(port_taken)?;
        self.playit_poke.notify_one();
        self.find(&id).await
    }

    /// Records why something failed, where the person will look for it.
    pub(crate) async fn explain<T>(&self, id: &str, result: Reply<T>) -> Reply<T> {
        if let Err(fault) = &result {
            let message = fault.message.clone();
            let _ = self.change(id, |g| g.doc.detail = Some(message)).await;
        }
        result
    }

    /// Downloads the server software and makes the container. The server must be stopped.
    pub(crate) async fn install(&self, id: &str) -> Reply<Game> {
        let game = self.find(id).await?;
        if game.steam().is_some() {
            return self.install_steam(id).await;
        }
        let build = self
            .web
            .build(
                &game.doc.kind,
                &game.doc.version,
                game.doc.loader.as_deref(),
            )
            .await?;
        let image: Value = self
            .ask(&game, Call::GameImage { java: build.java })
            .await?;
        let image = image["image"]
            .as_str()
            .ok_or_else(Fault::internal)?
            .to_owned();
        let mut game = self.change(id, |g| g.doc.image = image).await?;
        self.ask::<Value>(
            &game,
            Call::GamePrepare {
                id: id.into(),
                image: game.doc.image.clone(),
            },
        )
        .await?;
        let scratch = Scratch::new(&self.root)?;
        let saved = self
            .web
            .download(&build.file, &scratch.0.join("server"))
            .await?;
        let jar = if build.installer {
            ".jadro/installer.jar"
        } else {
            "server.jar"
        };
        let files = vec![
            (jar.to_owned(), Content::File(saved.path)),
            // Only reached after the person accepted it when making the server.
            (
                "eula.txt".to_owned(),
                Content::Text(b"eula=true\n".to_vec()),
            ),
        ];
        self.unpack(&game, &scratch.0, files).await?;
        let start = if build.installer {
            self.run_installer(&game, jar, build.loader.as_deref().unwrap_or_default())
                .await?
        } else {
            vec!["-jar".into(), "server.jar".into()]
        };
        let mut arguments = build.options;
        // Without it, Java looks for a home folder that the container's user doesn't have.
        arguments.push("-Duser.home=/data".into());
        arguments.extend(start);
        arguments.push("nogui".into());
        game = self
            .change(id, |g| {
                g.doc.loader = build.loader;
                g.doc.arguments = arguments;
            })
            .await?;
        self.make_container(&game).await?;
        self.change(id, |g| {
            g.doc.installed = true;
            g.doc.detail = None;
        })
        .await
    }

    async fn run_installer(&self, game: &Game, jar: &str, loader: &str) -> Reply<Vec<String>> {
        // Clear older loaders, or their start files could be picked up.
        let old = self.list(game, "", 1).await?.into_iter();
        let old = old.map(|e| e.path).filter(|p| {
            p.ends_with(".jar") && (p.starts_with("forge-") || p.starts_with("neoforge-"))
        });
        self.remove(game, old.collect()).await?;
        let call = Call::GameInstall {
            id: game.id.clone(),
            image: game.doc.image.clone(),
            jar: jar.into(),
        };
        self.ask::<Value>(game, call).await?;
        self.remove(game, vec![jar.into(), "installer.log".into()])
            .await?;
        let folder = match game.doc.kind.as_str() {
            "forge" => format!(
                "libraries/net/minecraftforge/forge/{}-{loader}",
                game.doc.version
            ),
            _ => format!("libraries/net/neoforged/neoforge/{loader}"),
        };
        let options = format!("{folder}/unix_args.txt");
        if self
            .list(game, &folder, 1)
            .await?
            .iter()
            .any(|e| e.path == options)
        {
            return Ok(vec![format!("@{options}")]);
        }
        // Before Minecraft 1.17 the installer leaves a jar to start instead.
        let top = self.list(game, "", 1).await?;
        let jar = top
            .into_iter()
            .map(|e| e.path)
            .find(|p| p.starts_with("forge-") && p.ends_with(".jar") && p.contains(loader));
        let jar = jar.ok_or_else(|| Fault::new(502, "The installer didn't make a server"))?;
        Ok(vec!["-jar".into(), jar])
    }

    pub(crate) async fn make_container(&self, game: &Game) -> Reply<()> {
        if game.steam().is_some() {
            return self.make_steam(game).await;
        }
        let spec = GameSpec {
            id: game.id.clone(),
            image: game.doc.image.clone(),
            memory_mb: game.doc.memory_mb,
            port: game.port,
            networks: game.doc.networks.clone(),
            arguments: game.doc.arguments.clone(),
        };
        self.ask::<Value>(game, Call::GameCreate { game: spec })
            .await
            .map(drop)
    }

    /// Writes waiting settings, and those that must always be as Jadro set up the container.
    async fn apply_settings(&self, game: &Game) -> Reply<()> {
        let before = self
            .read(game, "server.properties")
            .await?
            .unwrap_or_default();
        let mut text = String::from_utf8_lossy(&before).into_owned();
        for (key, value) in &game.doc.pending {
            text = set_property(&text, key, value);
        }
        for (key, value) in [
            ("server-port", "25565"),
            ("server-ip", ""),
            ("enable-rcon", "false"),
        ] {
            text = set_property(&text, key, value);
        }
        if game.doc.playit {
            // Also when the file was edited by hand.
            text = set_property(&text, "online-mode", "true");
        }
        if text.as_bytes() != before {
            self.write(game, "server.properties", text.as_bytes())
                .await?;
        }
        if !game.doc.pending.is_empty() {
            let done = game.doc.pending.clone();
            self.change(&game.id, |g| {
                g.doc.pending.retain(|k, v| done.get(k) != Some(v))
            })
            .await?;
        }
        Ok(())
    }

    async fn container(&self, game: &Game, action: &str) -> Reply<()> {
        let call = Call::GameAction {
            id: game.id.clone(),
            action: action.into(),
        };
        self.ask::<Value>(game, call).await?;
        self.look(&game.machine).await;
        Ok(())
    }

    pub(crate) async fn start(&self, id: &str) -> Reply<()> {
        let work = async {
            let mut game = self.find(id).await?;
            if !game.doc.installed {
                game = self.install(id).await?;
            }
            if let Some(offer) = self.offers().await?.get(&game.machine) {
                let free = offer
                    .memory_mb
                    .saturating_sub(self.free_memory_used(&game.machine).await?);
                if free < game.doc.memory_mb {
                    return Err(Fault::conflict(format!(
                        "Not enough memory to start {}: it needs {} GB and {} GB are free. Stop another server or ARK map first",
                        game.name,
                        game.doc.memory_mb.div_ceil(1024),
                        free / 1024
                    )));
                }
            }
            // The game from Steam mustn't change while a server starts from it.
            let _turn = if game.steam().is_some() {
                let turn = self.steam.lock().await;
                game = self.take_public_port(game).await?;
                self.ready_steam(&game).await?;
                Some(turn)
            } else {
                self.apply_settings(&game).await?;
                None
            };
            self.change(id, |g| {
                g.doc.wanted = true;
                g.doc.crashed = false;
                g.doc.detail = None;
                g.doc.out_of_memory_mb = None;
            })
            .await?;
            lock_crashes(self, id);
            let started = self.container(&game, "start").await;
            if started.is_err() {
                self.change(id, |g| g.doc.wanted = false).await?;
            }
            started
        };
        let result = work.await;
        self.explain(id, result).await
    }

    /// Saves the world first; the game's own `stop` does that.
    pub(crate) async fn halt(&self, id: &str, action: &str) -> Reply<()> {
        // First, so the end isn't taken for a crash.
        let game = self
            .change(id, |g| {
                g.doc.wanted = false;
                g.doc.crashed = false;
                g.doc.detail = None;
            })
            .await?;
        if !game.doc.installed {
            return Ok(());
        }
        self.container(&game, action).await?;
        let ran_out = action == "stop"
            && crate::lock(&self.live)
                .get(id)
                .is_some_and(|l| crate::memory::ended_so(&l.row));
        if ran_out {
            self.note_ran_out(&game, true).await;
        }
        Ok(())
    }

    /// Moves to another version, or makes sure the same one is installed again.
    pub(crate) async fn update(&self, id: &str, version: &str) -> Reply<()> {
        let game = self.find(id).await?;
        if game.doc.pack.is_some() {
            return Err(Fault::conflict(
                "The modpack decides the version. Update the modpack instead",
            ));
        }
        let versions = self.web.games(&game.doc.kind).await?;
        if !versions.iter().any(|v| v.0 == version) {
            return Err(Fault::invalid("Choose a version from the list"));
        }
        if software::compare(version, &game.doc.version).is_lt() {
            return Err(Fault::conflict(
                "Minecraft can't open a world with an older version. Restore a backup instead",
            ));
        }
        let running = self.running(&game);
        if game.doc.installed {
            self.back_up(&game, "update").await?;
        }
        self.halt(id, "stop").await?;
        let (old, loader) = (game.doc.version, game.doc.loader);
        self.change(id, |g| {
            g.doc.version = version.into();
            g.doc.loader = None;
        })
        .await?;
        if let Err(fault) = self.install(id).await {
            // Its files are unchanged apart from the server itself; make the old one startable.
            self.change(id, |g| {
                g.doc.version = old;
                g.doc.loader = loader;
                g.doc.installed = false;
            })
            .await?;
            return Err(fault);
        }
        if running {
            self.start(id).await
        } else {
            Ok(())
        }
    }

    pub(crate) async fn edit(&self, game: &Game, edit: Edit) -> Reply<Game> {
        if edit.revision != game.revision {
            return Err(Fault::conflict(
                "The server changed meanwhile. Reload and try again",
            ));
        }
        let name = edit.name.as_deref().map(str::trim);
        if name.is_some_and(|n| n.is_empty() || !plain(n, 64)) {
            return Err(Fault::invalid(
                "Give the server a name of at most 64 characters",
            ));
        }
        let public = match edit.public_address.as_deref().map(str::trim) {
            None => None,
            Some("") => Some(None),
            Some(text) if valid_public_address(text) => Some(Some(text.to_ascii_lowercase())),
            Some(_) => {
                return Err(Fault::invalid(
                    "Enter the address as players type it, such as example.joinmc.link or host:port",
                ));
            }
        };
        if let (Some(name), Some(rules)) = (name, &game.doc.valheim) {
            crate::valheim::check_password(&rules.password, name)?;
        }
        if game.steam().is_some() && public.is_some() {
            return Err(Fault::conflict(
                "Only Minecraft servers can use this for now",
            ));
        }
        let playit = edit.playit.filter(|on| *on != game.doc.playit);
        if playit == Some(true) {
            // Minecraft reads the whitelist it needs when it starts, and Zomboid its public port.
            let at_start = game.steam().is_none() || game.is_zomboid();
            if at_start && self.running(game) {
                return Err(Fault::conflict("Stop the server first"));
            }
            self.check_public(&game.machine, &game.doc).await?;
        }
        if public.is_some() && edit.playit.unwrap_or(game.doc.playit) {
            return Err(Fault::invalid(
                "playit decides this server's public address",
            ));
        }
        let container =
            edit.memory_bytes.is_some() || edit.port.is_some() || edit.networks.is_some();
        let _busy = self.claim(&game.id, "updating")?;
        let memory_mb = edit.memory_bytes.map_or(game.doc.memory_mb, |b| b >> 20);
        let port = edit.port.unwrap_or(game.port);
        let networks = edit.networks.unwrap_or_else(|| game.doc.networks.clone());
        if container {
            if self.running(game) {
                return Err(Fault::conflict("Stop the server first"));
            }
            if networks.is_empty() {
                return Err(Fault::invalid("Choose at least one network"));
            }
            if let Some(title) = game.steam() {
                self.check_steam_port(title, &game.machine, &game.id, port)
                    .await?;
            }
            self.check_place(
                &game.machine,
                (memory_mb, game.least_memory()),
                port,
                &networks,
            )
            .await?;
        }
        let next = self
            .change(&game.id, |g| {
                if let Some(name) = name {
                    g.name = name.into();
                }
                g.doc.memory_mb = memory_mb;
                if g.doc.out_of_memory_mb.is_some_and(|had| had < memory_mb) {
                    g.doc.out_of_memory_mb = None;
                    g.doc.crashed = false;
                    g.doc.detail = None;
                }
                g.port = port;
                g.doc.networks = networks;
                if let Some(public) = public {
                    g.doc.public_address = public;
                }
                if let Some(on) = playit {
                    g.doc.playit = on;
                    g.doc.tunnel = None;
                    g.doc.public_address = None;
                    if on && g.steam().is_none() {
                        g.doc.whitelist = true;
                        for key in ["white-list", "enforce-whitelist"] {
                            g.doc.pending.insert(key.into(), "true".into());
                        }
                    }
                }
            })
            .await?;
        if container && next.doc.installed {
            self.make_container(&next).await?;
        }
        // A tunnel follows its server to another port.
        if playit.is_some() || (container && next.doc.playit) {
            self.playit_poke.notify_one();
        }
        Ok(next)
    }

    /// Removes the container. The world and its backups stay unless `data` says otherwise.
    pub(crate) async fn delete(&self, game: &Game, data: bool, _busy: Busy) -> Reply<()> {
        let call = Call::GameDelete {
            id: game.id.clone(),
            data,
        };
        self.ask::<Value>(game, call).await?;
        if data {
            sqlx::query("DELETE FROM games WHERE id=?")
                .bind(&game.id)
                .execute(&self.jobs.db)
                .await?;
            let _ = tokio::fs::remove_file(self.pack_file(&game.id)).await;
        } else {
            self.change(&game.id, |g| {
                g.doc.installed = false;
                g.doc.wanted = false;
            })
            .await?;
            sqlx::query("UPDATE games SET removed_at=unixepoch() WHERE id=?")
                .bind(&game.id)
                .execute(&self.jobs.db)
                .await?;
        }
        crate::lock(&self.live).remove(&game.id);
        // Its tunnel goes with it.
        self.playit_poke.notify_one();
        Ok(())
    }

    /// Takes a removed server whose world was kept back into the list.
    pub(crate) async fn bring_back(&self, id: &str) -> Reply<Game> {
        let removed = self.load(Some(id), true).await?;
        let game = removed.into_iter().next().ok_or_else(Fault::missing)?;
        self.check_place(
            &game.machine,
            (game.doc.memory_mb, game.least_memory()),
            game.port,
            &game.doc.networks,
        )
        .await?;
        sqlx::query("UPDATE games SET removed_at=NULL WHERE id=?")
            .bind(id)
            .execute(&self.jobs.db)
            .await
            .map_err(port_taken)?;
        self.find(id).await
    }

    pub(crate) async fn command(&self, game: &Game, text: &str) -> Reply<()> {
        if game.is_valheim() {
            return Err(Fault::conflict(
                "Valheim's server takes no commands. Admins can use them in the game with F5",
            ));
        }
        if game.is_terraria() {
            crate::terraria::check_command(text)?;
        }
        if game.is_unturned() {
            crate::unturned::check_command(text)?;
        }
        self.send_command(game, text).await
    }

    /// Without checking whether the command does harm.
    pub(crate) async fn send_command(&self, game: &Game, text: &str) -> Reply<()> {
        let call = Call::GameCommand {
            id: game.id.clone(),
            text: text.into(),
        };
        self.ask::<Value>(game, call).await.map(drop)
    }

    /// The last lines the server wrote.
    pub(crate) async fn recent(&self, game: &Game, tail: u32) -> Reply<Vec<Value>> {
        let call = Call::GameLogs {
            id: game.id.clone(),
            tail,
            follow: false,
        };
        let mut session = self.hub.open(&game.machine, &call).await?;
        session.finish().await?;
        let mut lines = Vec::new();
        while let Some(data) = session.next().await? {
            lines.extend(serde_json::from_slice::<Value>(&data).ok());
        }
        Ok(lines)
    }

    /// JSON of a server, as clients see it.
    pub(crate) async fn describe(&self, game: &Game, offers: &BTreeMap<String, Offer>) -> Value {
        let live = crate::lock(&self.live)
            .get(&game.id)
            .cloned()
            .unwrap_or_default();
        let row = &live.row;
        let (state, detail) = self.state(game, &live);
        let on = matches!(state, "running" | "starting");
        let number = |key: &str| if on { row[key].clone() } else { Value::Null };
        let addresses: Vec<_> = offers
            .get(&game.machine)
            .into_iter()
            .flat_map(|offer| {
                game.doc.networks.iter().filter_map(|network| {
                    let host = offer.networks.get(network)?;
                    Some(json!({"network":network,"host":host,"port":game.port}))
                })
            })
            .chain(game.doc.public_address.as_deref().map(public_address))
            .collect();
        let last: Option<i64> =
            sqlx::query_scalar("SELECT max(created_at) FROM game_backups WHERE game_id=?")
                .bind(&game.id)
                .fetch_one(&self.jobs.db)
                .await
                .unwrap_or_default();
        // A modded server's version is the mods' decision, so only plain ones are told.
        let update = crate::lock(&self.newest)
            .get(&game.doc.kind)
            .filter(|_| !software::takes_mods(&game.doc.kind) && game.doc.pack.is_none())
            .filter(|v| software::compare(v, &game.doc.version).is_gt())
            .cloned();
        let pack = game.doc.pack.as_ref();
        let valheim = game.doc.valheim.as_ref().map(|v| {
            let code = if on {
                row["status"]["code"].clone()
            } else {
                Value::Null
            };
            json!({"world":game.doc.world,"crossplay":v.crossplay,"join_code":code,
                "password":v.password})
        });
        let zomboid = game
            .doc
            .zomboid
            .as_ref()
            .map(|z| json!({"password":z.password,"mods":z.mods.len(),"restart":z.restart}));
        let terraria = game
            .doc
            .terraria
            .as_ref()
            .map(|t| json!({"world":game.doc.world,"password":t.rules.password}));
        let unturned = game.doc.unturned.as_ref().map(|u| {
            let code = if on {
                row["status"]["code"].clone()
            } else {
                Value::Null
            };
            json!({"map":u.rules.map,"join_code":code,"password":u.rules.password,
                "token":!u.token.is_empty(),"mods":u.mods.len(),"restart":u.restart})
        });
        json!({
            "id":game.id,"revision":game.revision,"name":game.name,"machine_id":game.machine,
            "game":game.steam().map_or("minecraft", |t| t.id),"valheim":valheim,"zomboid":zomboid,"terraria":terraria,"unturned":unturned,"type":game.doc.kind,"version":game.doc.version,"update_available":update,
            "state":state,"detail":detail,"container_id":row["container_id"],"addresses":addresses,
            "players_online":if state == "running" { row["status"]["online"].clone() } else { Value::Null },
            "max_players":game.doc.max_players,"motd":game.doc.motd,"cpu_percent":number("cpu_percent"),
            "memory_bytes":number("memory_bytes"),"memory_limit_bytes":game.doc.memory_mb << 20,
            "memory_warning":crate::memory::warning(
                game.doc.out_of_memory_mb.filter(|_| !on),
                game.doc.detail.as_deref(),
                on && live.pressure.high,
                row["memory_bytes"].as_u64(),
                game.doc.memory_mb,
                offers.get(&game.machine).map_or(0, |o| o.memory_mb),
            ),
            "playit":self.playit_state(game),"tps":null,"started_at":number("started_at"),"world_bytes":live.world_bytes,
            "last_backup_at":last,"online_mode":game.doc.online_mode,"whitelist":game.doc.whitelist,
            "can_manage":true,"icon":self.web.icon(pack.and_then(|p| p.icon.as_deref())),
        })
    }

    /// Downloads and checks several files at a time.
    pub(crate) async fn download_all(
        &self,
        scratch: &Scratch,
        files: Vec<crate::web::Remote>,
    ) -> Reply<Vec<Saved>> {
        let mut work = tokio::task::JoinSet::new();
        let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
        for (index, remote) in files.into_iter().enumerate() {
            let (games, limit) = (self.clone(), limit.clone());
            let path = scratch.0.join(format!("file-{}", uuid::Uuid::new_v4()));
            work.spawn(async move {
                let _turn = limit.acquire_owned().await;
                (index, games.web.download(&remote, &path).await)
            });
        }
        let mut done = BTreeMap::new();
        while let Some(result) = work.join_next().await {
            let (index, saved) = result.map_err(|_| Fault::internal())?;
            done.insert(index, saved?);
        }
        Ok(done.into_values().collect())
    }

    pub(crate) async fn world_size(&self, game: &Game) -> Reply<u64> {
        if game.is_valheim() {
            return self.valheim_size(game, &game.doc.world).await;
        }
        if game.is_zomboid() {
            return self.zomboid_size(game).await;
        }
        if game.is_terraria() {
            return self.terraria_size(game).await;
        }
        if game.is_unturned() {
            return self.unturned_size(game).await;
        }
        let path = game.doc.world.clone();
        let data = self.files(game, FileCall::Size { path }).await?;
        String::from_utf8_lossy(&data)
            .trim()
            .parse()
            .map_err(|_| Fault::internal())
    }
}

fn lock_crashes(games: &Games, id: &str) {
    if let Some(live) = crate::lock(&games.live).get_mut(id) {
        live.crashes.clear();
        live.starved = false;
    }
}

#[cfg(test)]
mod public_tests {
    use super::*;

    #[test]
    fn public_addresses_are_plain_host_names() {
        for good in [
            "abc.joinmc.link",
            "sub-1.gl.at.ply.gg:26101",
            "203.0.113.4:25565",
        ] {
            assert!(valid_public_address(good), "{good}");
        }
        for bad in [
            "",
            "a..b",
            "-a.b",
            "a b.c",
            "host:0",
            "host:70000",
            "https://x.y",
            "a/b",
        ] {
            assert!(!valid_public_address(bad), "{bad}");
        }
        assert_eq!(public_address("x.ply.gg:26101")["port"], 26101);
        assert_eq!(public_address("x.joinmc.link")["port"], 25565);
    }
}
