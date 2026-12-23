//! What the games from Steam, and Terraria, share. A machine has one copy of each game, which all its servers of
//! that game run from, so a copy only changes while they are off.

use crate::{Doc, Game, Games, servers::port_taken};
use jadro_containers::contract::{Call, SteamSpec};
use jadro_link::{Fault, Reply};
use serde_json::Value;

/// Players' games update by themselves and then don't fit an older server.
const STALE: i64 = 12 * 3600;

pub struct Title {
    pub id: &'static str,
    pub name: &'static str,
    /// The first port Jadro offers.
    port: u16,
    /// How many a server uses, from its own on.
    ports: u16,
    pub udp: bool,
    pub least_mb: u64,
}

const TITLES: [Title; 4] = [
    Title {
        id: crate::valheim::KIND,
        name: "Valheim",
        port: 2456,
        ports: 2,
        udp: true,
        least_mb: 2048,
    },
    Title {
        id: crate::zomboid::KIND,
        name: "Project Zomboid",
        port: 16261,
        ports: 2,
        udp: true,
        least_mb: 4096,
    },
    Title {
        id: crate::terraria::KIND,
        name: "Terraria",
        port: 7777,
        ports: 1,
        udp: false,
        least_mb: 2048,
    },
    Title {
        id: crate::unturned::KIND,
        name: "Unturned",
        port: 27015,
        ports: 2,
        udp: true,
        least_mb: 2048,
    },
];

/// The game from Steam that a kind of server plays; Minecraft's kinds have none.
pub fn title(kind: &str) -> Option<&'static Title> {
    TITLES.iter().find(|t| t.id == kind)
}

/// Whether `count` ports from `port` on touch those that are used.
fn taken(used: &[(u16, u16)], port: u16, count: u16) -> bool {
    used.iter().any(|&(other, n)| {
        u32::from(port) < u32::from(other) + u32::from(n)
            && u32::from(other) < u32::from(port) + u32::from(count)
    })
}

pub(crate) fn check_name(name: &str) -> Reply<&str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(Fault::invalid(
            "Give the server a name of at most 64 characters",
        ));
    }
    Ok(name)
}

/// Where a new server goes.
pub(crate) struct Place {
    pub machine: String,
    pub memory_bytes: u64,
    pub port: Option<u16>,
    pub networks: Vec<String>,
}

impl Game {
    pub fn steam(&self) -> Option<&'static Title> {
        title(&self.doc.kind)
    }
    pub fn least_memory(&self) -> u64 {
        self.steam().map_or(1024, |t| t.least_mb)
    }
}

impl Games {
    /// Records a new server; `doc` says how it is played.
    pub(crate) async fn create_steam(
        &self,
        title: &Title,
        name: &str,
        place: Place,
        doc: Doc,
    ) -> Reply<Game> {
        if place.networks.is_empty() {
            return Err(Fault::invalid("Choose at least one network"));
        }
        self.offers_steam(&place.machine, title).await?;
        let used = self.used_ports(&place.machine, "").await?;
        let free = |p: &u16| !taken(&used, *p, title.ports);
        let port = place.port.unwrap_or_else(|| {
            (title.port..title.port + 1000)
                .step_by(title.ports.into())
                .find(free)
                .unwrap_or(title.port)
        });
        let memory_mb = place.memory_bytes >> 20;
        self.check_steam_port(title, &place.machine, "", port)
            .await?;
        self.check_place(
            &place.machine,
            (memory_mb, title.least_mb),
            port,
            &place.networks,
        )
        .await?;
        let doc = Doc {
            kind: title.id.into(),
            memory_mb,
            networks: place.networks,
            online_mode: true,
            ..doc
        };
        if doc.playit {
            self.check_public(&place.machine, &doc).await?;
        }
        let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
        let document = serde_json::to_string(&doc).map_err(|_| Fault::internal())?;
        sqlx::query("INSERT INTO games(id,machine_id,name,port,document) VALUES(?,?,?,?,?)")
            .bind(&id)
            .bind(&place.machine)
            .bind(name)
            .bind(port)
            .bind(document)
            .execute(&self.jobs.db)
            .await
            .map_err(port_taken)?;
        self.playit_poke.notify_one();
        self.find(&id).await
    }

    async fn offers_steam(&self, machine: &str, title: &Title) -> Reply<()> {
        let offers = self.offers().await?;
        let offer = offers
            .get(machine)
            .ok_or_else(|| Fault::invalid("This machine doesn't host games"))?;
        if offer.steam.iter().any(|g| g == title.id) {
            Ok(())
        } else {
            Err(Fault::conflict(format!(
                "Update the Jadro Agent on this machine first. This version can't host {}",
                title.name
            )))
        }
    }

    /// The first port and how many, of every server on the machine besides one.
    async fn used_ports(&self, machine: &str, besides: &str) -> Reply<Vec<(u16, u16)>> {
        let all = self.load(None, false).await?;
        Ok(all
            .iter()
            .filter(|g| g.machine == machine && g.id != besides)
            .map(|g| (g.port, g.steam().map_or(1, |t| t.ports)))
            .collect())
    }

    pub(crate) async fn check_steam_port(
        &self,
        title: &Title,
        machine: &str,
        id: &str,
        port: u16,
    ) -> Reply<()> {
        let used = self.used_ports(machine, id).await?;
        if taken(&used, port, title.ports) {
            return Err(Fault::conflict(if title.ports == 1 {
                "Another game server uses this port"
            } else {
                "Another game server uses this port or the one after it"
            }));
        }
        // ARK's maps only use UDP on the networks.
        if port > u16::MAX - title.ports || (title.udp && (7776..7905).contains(&port)) {
            return Err(Fault::invalid(
                "Choose another port. ARK maps use 7777 to 7904",
            ));
        }
        Ok(())
    }

    /// Makes the server's container, after the game itself if the machine lacks it.
    pub(crate) async fn install_steam(&self, id: &str) -> Reply<Game> {
        let game = self.find(id).await?;
        let title = game.steam().ok_or_else(Fault::internal)?;
        self.offers_steam(&game.machine, title).await?;
        let _turn = self.steam.lock().await;
        let image = self.fetch_steam(&game.machine, title, true).await?;
        let game = self
            .change(id, |g| {
                g.doc.image = image;
                g.doc.steam_checked = chrono::Utc::now().timestamp();
            })
            .await?;
        self.ask::<Value>(
            &game,
            Call::GamePrepare {
                id: id.into(),
                image: game.doc.image.clone(),
            },
        )
        .await?;
        self.make_steam(&game).await?;
        self.change(id, |g| {
            g.doc.installed = true;
            g.doc.detail = None;
        })
        .await
    }

    /// Installs or updates the machine's copy and says which image its servers run in.
    async fn fetch_steam(&self, machine: &str, title: &Title, missing: bool) -> Reply<String> {
        let image: Value = self.ask_ark(machine, Call::ArkImage, 900).await?;
        let image = image["image"].as_str().ok_or_else(Fault::internal)?;
        let call = Call::SteamInstall {
            game: title.id.into(),
            image: image.into(),
            missing,
        };
        self.ask_ark::<Value>(machine, call, 4 * 3600).await?;
        Ok(image.to_owned())
    }

    pub(crate) async fn make_steam(&self, game: &Game) -> Reply<()> {
        let server = SteamSpec {
            id: game.id.clone(),
            game: game.doc.kind.clone(),
            image: game.doc.image.clone(),
            memory_mb: game.doc.memory_mb,
            port: game.port,
            network: game.doc.networks.first().cloned().unwrap_or_default(),
        };
        self.ask::<Value>(game, Call::SteamCreate { server })
            .await
            .map(drop)
    }

    /// Before a start: a current game, and the settings as they are now.
    pub(crate) async fn ready_steam(&self, game: &Game) -> Reply<()> {
        let all = self.load(None, false).await?;
        let here = || {
            all.iter()
                .filter(|g| g.doc.kind == game.doc.kind && g.machine == game.machine)
        };
        let title = game.steam().ok_or_else(Fault::internal)?;
        let now = chrono::Utc::now().timestamp();
        let checked = here().map(|g| g.doc.steam_checked);
        if checked.max().unwrap_or(0) < now - STALE && !here().any(|g| self.running(g)) {
            // Without Steam the game that is there will do.
            match self.fetch_steam(&game.machine, title, false).await {
                Ok(_) => self.note_checked(&game.id, now).await?,
                Err(fault) => tracing::warn!(error = %fault.message, "cannot update a game"),
            }
        }
        if game.is_zomboid() {
            self.ready_zomboid(game).await
        } else if game.is_terraria() {
            self.ready_terraria(game).await
        } else if game.is_unturned() {
            self.ready_unturned(game).await
        } else {
            self.ready_valheim(game).await
        }
    }

    async fn note_checked(&self, id: &str, now: i64) -> Reply<()> {
        self.change(id, |g| g.doc.steam_checked = now)
            .await
            .map(drop)
    }

    /// Updates the machine's copy. Its other servers stop meanwhile, because they run from it.
    pub(crate) async fn update_steam(&self, id: &str) -> Reply<()> {
        let game = self.find(id).await?;
        let title = game.steam().ok_or_else(Fault::internal)?;
        self.offers_steam(&game.machine, title).await?;
        let mut stopped = Vec::new();
        let mut claims = Vec::new();
        for other in self.load(None, false).await? {
            if other.doc.kind == game.doc.kind
                && other.machine == game.machine
                && self.running(&other)
            {
                // The caller has claimed this server itself.
                if other.id != id {
                    claims.push(self.claim(&other.id, "updating")?);
                }
                stopped.push(other.id);
            }
        }
        let work = async {
            for id in &stopped {
                self.halt(id, "stop").await?;
            }
            let _turn = self.steam.lock().await;
            self.fetch_steam(&game.machine, title, false).await?;
            self.note_checked(id, chrono::Utc::now().timestamp()).await
        };
        let mut result = work.await;
        drop(claims);
        for id in &stopped {
            let started = match self.check_starved(id).await {
                Ok(()) => self.start(id).await,
                starved => starved,
            };
            result = result.and(started);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_share_no_port() {
        let used = [(2456, 2), (7777, 1)];
        for (port, count) in [(2455, 2), (2456, 1), (2457, 2), (7777, 1), (7776, 2)] {
            assert!(taken(&used, port, count), "{port}");
        }
        for (port, count) in [(2454, 2), (2458, 2), (7778, 1), (7776, 1)] {
            assert!(!taken(&used, port, count), "{port}");
        }
    }
}
