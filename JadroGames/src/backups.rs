//! Backups beside the server's own folder, and what happens on a schedule.

use crate::{Doc, Game, Games, addons::Addon};
use chrono::{DateTime, Datelike, Local, Timelike};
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

/// Five fields as cron knows them: minute, hour, day, month, weekday.
fn field(text: &str, low: u32, high: u32, value: Option<u32>) -> Option<bool> {
    let mut hit = false;
    for part in text.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => (range, step.parse().ok().filter(|s| *s > 0)?),
            None => (part, 1),
        };
        let (from, to) = match range {
            "*" => (low, high),
            range => match range.split_once('-') {
                Some((a, b)) => (a.parse().ok()?, b.parse().ok()?),
                None => {
                    let from = range.parse().ok()?;
                    (from, if part.contains('/') { high } else { from })
                }
            },
        };
        if from < low || to > high || from > to {
            return None;
        }
        hit |= value.is_some_and(|v| (from..=to).contains(&v) && (v - from) % step == 0);
    }
    Some(hit)
}

fn due(cron: &str, at: Option<&DateTime<Local>>) -> Option<bool> {
    let fields: Vec<_> = cron.split_whitespace().collect();
    let [minute, hour, day, month, weekday] = fields[..] else {
        return None;
    };
    let minute = field(minute, 0, 59, at.map(Timelike::minute))?;
    let hour = field(hour, 0, 23, at.map(Timelike::hour))?;
    let days = field(day, 1, 31, at.map(Datelike::day))?;
    let month = field(month, 1, 12, at.map(Datelike::month))?;
    let number = at.map(|t| t.weekday().num_days_from_sunday());
    // Sunday is both 0 and 7.
    let mut weekdays = field(weekday, 0, 7, number)?;
    if number == Some(0) {
        weekdays |= field(weekday, 0, 7, Some(7))?;
    }
    // As in cron: with both given, either may match.
    let date = if day.starts_with('*') || weekday.starts_with('*') {
        days && weekdays
    } else {
        days || weekdays
    };
    Some(minute && hour && month && date)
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
            if due(&item.cron, None).is_none() {
                return Err(Fault::invalid(format!(
                    "“{}” isn't a time Jadro understands",
                    item.cron
                )));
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
        let mut last = Local::now().timestamp() / 60;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let now = Local::now();
            let minute = now.timestamp() / 60;
            // What was missed while the computer slept isn't made up for, and a clock that
            // was set back doesn't repeat anything.
            if minute <= last {
                continue;
            }
            last = minute;
            for game in self.load(None, false).await.unwrap_or_default() {
                for item in game.doc.schedules.clone() {
                    if item.enabled && due(&item.cron, Some(&now)) == Some(true) {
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
                    for left in (1..=minutes).rev() {
                        // Valheim has no way to tell players.
                        if !game.is_valheim()
                            && (left == minutes || matches!(left, 1 | 2 | 5 | 10 | 15 | 30))
                        {
                            let unit = if left == 1 { "minute" } else { "minutes" };
                            let words = format!("The server restarts in {left} {unit}");
                            let command = if game.is_zomboid() {
                                format!("servermsg \"{words}\"")
                            } else {
                                format!("say {words}")
                            };
                            games.command(&game, &command).await?;
                        }
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    }
                    // Someone may have stopped it during the warning.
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn cron_times_match_as_people_expect() {
        // 20 December 2026 is a Sunday.
        let at = |h, m| Local.with_ymd_and_hms(2026, 12, 20, h, m, 0).unwrap();
        let hit = |cron: &str, h, m| due(cron, Some(&at(h, m)));
        assert_eq!(hit("0 4 * * *", 4, 0), Some(true));
        assert_eq!(hit("0 4 * * *", 4, 1), Some(false));
        assert_eq!(hit("*/15 * * * *", 4, 45), Some(true));
        assert_eq!(hit("5/10 * * * *", 4, 25), Some(true));
        assert_eq!(hit("0 4 * * 0", 4, 0), Some(true));
        assert_eq!(hit("0 4 * * 7", 4, 0), Some(true));
        assert_eq!(hit("0 4 * * 1-5", 4, 0), Some(false));
        assert_eq!(hit("0 4 1 * 0", 4, 0), Some(true), "either day may match");
        for bad in [
            "",
            "* * * *",
            "60 * * * *",
            "a * * * *",
            "*/0 * * * *",
            "5-1 * * * *",
            "* * 0 * *",
        ] {
            assert_eq!(due(bad, None), None, "{bad}");
        }
    }
}
