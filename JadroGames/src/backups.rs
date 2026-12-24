//! Backups beside the server's own folder, and what happens on a schedule.

use crate::{Doc, Game, Games, addons::Addon};
use jadro_containers::contract::FileCall;
use jadro_link::{Fault, Reply};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Backups Jadro makes by itself are removed beyond this many. Manual ones stay.
const AUTOMATIC: i64 = 14;

#[derive(Clone, Deserialize, Serialize)]
pub struct Schedule {
    #[serde(default)]
    id: String,
    action: String,
    cron: String,
    /// Such as `Europe/Oslo`. Without one, the time is that of Core's computer.
    #[serde(default)]
    time_zone: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    warn_minutes: Option<u64>,
    enabled: bool,
}

/// The server as it was, so a restored world meets the same version and mods.
#[derive(Deserialize, Serialize)]
struct Snapshot {
    doc: Doc,
    addons: Vec<(String, String, Addon)>,
}

impl Schedule {
    /// In the shape of a scheduled task, which it is shown among.
    pub(crate) fn as_task(&self, game: &Game) -> Value {
        let zone = crate::tasks::zone(self.time_zone.as_deref());
        let (next, upcoming) = crate::tasks::next_times(&self.cron, zone, self.enabled);
        json!({
            "id":format!("game:{}:{}", game.id, self.id),"revision":0,"name":game.name,
            "action":format!("game.{}", self.action),
            "target":{"kind":"game","id":game.id,"name":game.name,"machine_id":game.machine,"missing":false},
            "input":{"command":self.command,"warn_minutes":self.warn_minutes},
            "cron":self.cron,"time_zone":zone.name(),"enabled":self.enabled,"catch_up":false,
            "next_at":next,"upcoming":upcoming,"failures":0,"last_run":null,
            "managed_by":{"kind":"game","id":game.id},
        })
    }
}

impl Games {
    pub(crate) async fn backups(&self, game: &Game) -> Reply<Vec<Value>> {
        let rows: Vec<(String, i64, i64, String)> = sqlx::query_as(
            "SELECT id,created_at,size_bytes,reason FROM game_backups WHERE game_id=? ORDER BY created_at DESC, rowid DESC",
        )
        .bind(&game.id)
        .fetch_all(&self.jobs.db)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(id, at, size, reason)| json!({"id":id,"created_at":at,"size_bytes":size,"reason":reason}))
            .collect())
    }

    /// Waits until the running server has written its world and stopped writing.
    pub(crate) async fn quiet(&self, game: &Game) -> Reply<()> {
        if game.is_valheim() {
            // It can't be asked. It finishes each save, at most ten minutes ago, with a file of
            // its own, so a copy taken meanwhile still has the save before.
            return Ok(());
        }
        let since: i64 = chrono::Utc::now().timestamp();
        // Zomboid can't hold its writing back; it only makes sure everything is written.
        let (save, done) = if game.is_zomboid() {
            ("save", ["Saving finish", "Saving took"])
        } else if game.is_terraria() {
            // It says this after it has written the world and read it again. The next save is
            // minutes away, unless a player asks the server to do so.
            ("save", ["Backing up world file"; 2])
        } else if game.is_unturned() {
            // It writes the world at once and then nothing until the next time.
            ("Save", ["Successfully saved the game"; 2])
        } else {
            self.command(game, "save-off").await?;
            ("save-all flush", ["Saved the game", "Saved the world"])
        };
        self.command(game, save).await?;
        let start = Instant::now();
        let mut asked = start;
        let mut lines = Vec::new();
        while start.elapsed() < Duration::from_secs(120) {
            tokio::time::sleep(Duration::from_millis(500)).await;
            // Saving twice does no harm, and a server that was busy may have missed the first.
            if asked.elapsed() >= Duration::from_secs(20) {
                asked = Instant::now();
                self.command(game, save).await?;
            }
            lines = self.recent(game, 60).await?;
            let saved = |l: &Value| {
                let line = l["line"].as_str().unwrap_or_default();
                l["time"].as_i64().is_some_and(|t| t >= since)
                    && done.iter().any(|d| line.contains(d))
            };
            if lines.iter().any(saved) {
                return Ok(());
            }
        }
        let last: Vec<_> = lines.iter().rev().take(5).map(|l| &l["line"]).collect();
        tracing::warn!(game = %game.id, since, ?last, "a game server didn't confirm its save");
        Err(Fault::conflict(
            "The server didn't confirm that it saved the world",
        ))
    }

    /// Lets the running server write again.
    pub(crate) async fn loud(&self, game: &Game) -> Reply<()> {
        if game.steam().is_some() {
            return Ok(());
        }
        self.command(game, "save-on").await
    }

    /// The caller has claimed the server.
    pub(crate) async fn back_up(&self, game: &Game, reason: &str) -> Reply<String> {
        let game = self.find(&game.id).await?;
        if game.doc.image.is_empty() {
            return Err(Fault::conflict("There is nothing to back up yet"));
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let running = self.running(&game);
        let made = async {
            if running {
                self.quiet(&game).await?;
            }
            self.files(&game, FileCall::Backup { name: id.clone() })
                .await
        };
        let made = made.await;
        if running {
            // Whatever happened, the server must write again.
            self.loud(&game).await?;
        }
        let size: i64 = String::from_utf8_lossy(&made?)
            .trim()
            .parse()
            .map_err(|_| Fault::internal())?;
        let snapshot = Snapshot {
            addons: self.stored_addons(&game.id).await?,
            doc: game.doc.clone(),
        };
        let document = serde_json::to_string(&snapshot).map_err(|_| Fault::internal())?;
        sqlx::query(
            "INSERT INTO game_backups(id,game_id,size_bytes,reason,document) VALUES(?,?,?,?,?)",
        )
        .bind(&id)
        .bind(&game.id)
        .bind(size)
        .bind(reason)
        .bind(document)
        .execute(&self.jobs.db)
        .await?;
        let old: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM game_backups WHERE game_id=? AND reason!='manual'
             ORDER BY created_at DESC, rowid DESC LIMIT -1 OFFSET ?",
        )
        .bind(&game.id)
        .bind(AUTOMATIC)
        .fetch_all(&self.jobs.db)
        .await?;
        for id in old {
            self.remove_backup(&game, &id).await?;
        }
        self.changed(&game.id);
        Ok(id)
    }

    pub(crate) async fn remove_backup(&self, game: &Game, id: &str) -> Reply<()> {
        let found: Option<String> =
            sqlx::query_scalar("SELECT id FROM game_backups WHERE id=? AND game_id=?")
                .bind(id)
                .bind(&game.id)
                .fetch_optional(&self.jobs.db)
                .await?;
        let id = found.ok_or_else(Fault::missing)?;
        self.files(game, FileCall::BackupRemove { name: id.clone() })
            .await?;
        sqlx::query("DELETE FROM game_backups WHERE id=?")
            .bind(id)
            .execute(&self.jobs.db)
            .await?;
        Ok(())
    }

    /// Puts the whole server back, after backing up what is there now.
    pub(crate) async fn restore(&self, game: &Game, id: &str) -> Reply<()> {
        if self.running(game) {
            return Err(Fault::conflict("Stop the server first"));
        }
        let document: Option<String> =
            sqlx::query_scalar("SELECT document FROM game_backups WHERE id=? AND game_id=?")
                .bind(id)
                .bind(&game.id)
                .fetch_optional(&self.jobs.db)
                .await?;
        let snapshot: Snapshot = serde_json::from_str(&document.ok_or_else(Fault::missing)?)
            .map_err(|_| Fault::internal())?;
        let safety = self.back_up(game, "restore").await?;
        if let Err(fault) = self
            .files(game, FileCall::Restore { name: id.into() })
            .await
        {
            let back = self.files(game, FileCall::Restore { name: safety }).await;
            return Err(Fault::new(
                500,
                match back {
                    Ok(_) => format!(
                        "The backup couldn't be restored ({}). Nothing changed",
                        fault.message
                    ),
                    Err(_) => format!(
                        "The backup couldn't be restored ({}). The newest backup has the state from before",
                        fault.message
                    ),
                },
            ));
        }
        let mut tx = self.jobs.db.begin().await?;
        sqlx::query("DELETE FROM game_addons WHERE game_id=?")
            .bind(&game.id)
            .execute(&mut *tx)
            .await?;
        for (id, path, addon) in &snapshot.addons {
            let document = serde_json::to_string(addon).map_err(|_| Fault::internal())?;
            sqlx::query("INSERT INTO game_addons(id,game_id,path,document) VALUES(?,?,?,?)")
                .bind(id)
                .bind(&game.id)
                .bind(path)
                .bind(document)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        let next = self
            .change(&game.id, |g| {
                // Memory, networks and schedules are today's; the rest belongs to the world.
                let now = std::mem::replace(&mut g.doc, snapshot.doc);
                g.doc.memory_mb = now.memory_mb;
                g.doc.networks = now.networks;
                g.doc.schedules = now.schedules;
                g.doc.wanted = false;
                g.doc.crashed = false;
                g.doc.detail = None;
            })
            .await?;
        self.make_container(&next).await
    }

    pub(crate) async fn set_schedules(
        &self,
        game: &Game,
        mut list: Vec<Schedule>,
    ) -> Reply<Vec<Schedule>> {
        if list.len() > 50 {
            return Err(Fault::invalid("A server can have at most 50 schedules"));
        }
        for item in &mut list {
            if !matches!(item.action.as_str(), "backup" | "restart" | "command") {
                return Err(Fault::invalid(
                    "Schedules can back up, restart or send a command",
                ));
            }
            if item.action == "command" && game.is_valheim() {
                return Err(Fault::invalid("Valheim's server takes no commands"));
            }
            jadro_tasks::parse_cron(&item.cron)?;
            if let Some(zone) = &item.time_zone {
                jadro_tasks::parse_zone(zone)?;
            }
            let command = item.command.as_deref().unwrap_or_default();
            if item.action == "command"
                && (command.is_empty()
                    || command.len() > 1000
                    || command.chars().any(char::is_control))
            {
                return Err(Fault::invalid("Enter the command to send"));
            }
            if item.warn_minutes.is_some_and(|m| m > 60) {
                return Err(Fault::invalid(
                    "Players can be warned at most an hour before",
                ));
            }
            if item.id.is_empty() || item.id.len() > 64 {
                item.id = uuid::Uuid::new_v4().to_string();
            }
        }
        self.change(&game.id, |g| g.doc.schedules = list.clone())
            .await?;
        Ok(list)
    }

    pub(crate) async fn keep_schedules(self) {
        let mut last = chrono::Utc::now().timestamp() / 60;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let now = chrono::Utc::now();
            let minute = now.timestamp() / 60;
            // What was missed while the computer slept isn't made up for, and a clock that
            // was set back doesn't repeat anything.
            if minute <= last {
                continue;
            }
            last = minute;
            let now = chrono::DateTime::from_timestamp(minute * 60, 0).unwrap_or(now);
            for game in self.load(None, false).await.unwrap_or_default() {
                for item in game.doc.schedules.clone() {
                    let zone = crate::tasks::zone(item.time_zone.as_deref());
                    let cron = jadro_tasks::cron::Cron::parse(&item.cron);
                    if item.enabled && cron.is_some_and(|c| c.due(zone, now)) {
                        let (games, game) = (self.clone(), game.clone());
                        tokio::spawn(async move { games.scheduled(&game, item).await });
                    }
                }
            }
        }
    }

    async fn scheduled(&self, game: &Game, item: Schedule) {
        // A stopped server isn't restarted, sent commands or backed up again and again.
        if !self.running(game) {
            return;
        }
        let (games, id, machine) = (self.clone(), game.id.clone(), game.machine.clone());
        let action = format!("games.schedule.{}", item.action);
        let work = async move {
            let game = games.find(&id).await?;
            match item.action.as_str() {
                "backup" => {
                    let _busy = games.claim(&id, "backing up")?;
                    games.back_up(&game, "schedule").await?;
                }
                "restart" => {
                    let minutes = item.warn_minutes.unwrap_or(0);
                    games.count_down(&game, minutes, "restarts").await?;
                    if games.running(&game) {
                        let _busy = games.claim(&id, "restarting")?;
                        games.halt(&id, "stop").await?;
                        games.check_starved(&id).await?;
                        games.start(&id).await?;
                    }
                }
                _ => {
                    games
                        .command(&game, item.command.as_deref().unwrap_or_default())
                        .await?
                }
            }
            Ok(Value::Null)
        };
        let done = self
            .jobs
            .start(&machine, "schedule", &action, &game.id, work)
            .await;
        if let Err(fault) = done {
            tracing::warn!(game = %game.id, error = %fault, "a scheduled action failed");
            let message = format!(
                "A scheduled {} failed: {}",
                item_name(&action),
                fault.message
            );
            let _ = self
                .change(&game.id, |g| g.doc.detail = Some(message))
                .await;
        }
    }
}

fn item_name(action: &str) -> &str {
    action.rsplit('.').next().unwrap_or(action)
}
