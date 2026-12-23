//! What scheduled tasks can do with game servers and ARK maps.

use crate::{Game, Games};
use jadro_link::{Fault, Reply};
use jadro_tasks::{Outcome, Target, cron};
use serde_json::{Value, json};
use std::time::Duration;

fn skipped(why: &str) -> Reply<Outcome> {
    Ok(Outcome::Skipped(why.into()))
}

impl Games {
    pub async fn task_targets(&self) -> Reply<Vec<Target>> {
        let mut out: Vec<Target> = self
            .load(None, false)
            .await?
            .into_iter()
            .map(|g| Target {
                kind: "game",
                detail: g.steam().map_or("Minecraft", |t| t.name).into(),
                without: if g.is_valheim() {
                    vec!["game.command"]
                } else {
                    Vec::new()
                },
                id: g.id,
                name: g.name,
                machine_id: g.machine,
            })
            .collect();
        out.extend(self.ark_maps(None).await?.into_iter().map(|m| Target {
            kind: "ark",
            detail: "ARK".into(),
            without: Vec::new(),
            id: m.id,
            name: m.name,
            machine_id: m.machine,
        }));
        Ok(out)
    }

    pub async fn task_target_name(&self, kind: &str, id: &str) -> Reply<Option<String>> {
        let found = if kind == "game" {
            self.find(id).await.map(|g| g.name)
        } else {
            self.ark_map(id).await.map(|m| m.name)
        };
        match found {
            Ok(name) => Ok(Some(name)),
            Err(fault) if fault.status == 404 => Ok(None),
            Err(fault) => Err(fault),
        }
    }

    /// The schedules set inside game servers, in the shape of a task.
    pub async fn schedules_as_tasks(&self) -> Reply<Vec<Value>> {
        let mut out = Vec::new();
        for game in self.load(None, false).await? {
            for item in &game.doc.schedules {
                out.push(item.as_task(&game));
            }
        }
        Ok(out)
    }

    /// Tells players that something is about to happen, minute by minute.
    pub(crate) async fn count_down(&self, game: &Game, minutes: u64, what: &str) -> Reply<()> {
        for left in (1..=minutes).rev() {
            // Valheim has no way to tell players.
            if !game.is_valheim() && (left == minutes || matches!(left, 1 | 2 | 5 | 10 | 15 | 30)) {
                let words = words(what, left);
                let command = if game.is_zomboid() {
                    format!("servermsg \"{words}\"")
                } else {
                    format!("say {words}")
                };
                self.command(game, &command).await?;
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
            // Someone may have stopped it during the warning.
            if !self.running(game) {
                break;
            }
        }
        Ok(())
    }

    pub async fn run_task(&self, action: &str, id: &str, input: &Value) -> Reply<Outcome> {
        let minutes = input["warn_minutes"].as_u64().unwrap_or(0).min(60);
        match action.split_once('.') {
            Some(("game", action)) => self.run_game_task(action, id, minutes, input).await,
            Some(("ark", action)) => self.run_map_task(action, id, minutes).await,
            _ => Err(Fault::invalid("Unknown action")),
        }
    }

    async fn run_game_task(
        &self,
        action: &str,
        id: &str,
        minutes: u64,
        input: &Value,
    ) -> Reply<Outcome> {
        const OFF: &str = "The server was off";
        let game = self.find(id).await?;
        let on = self.running(&game);
        match action {
            "start" if on => return skipped("The server was already running"),
            "start" => {
                self.check_starved(id).await?;
                let _busy = self.claim(id, "starting")?;
                self.start(id).await?;
            }
            _ if !on => return skipped(OFF),
            "stop" => {
                self.count_down(&game, minutes, "stops").await?;
                if !self.running(&game) {
                    return skipped(OFF);
                }
                let _busy = self.claim(id, "stopping")?;
                self.halt(id, "stop").await?;
            }
            "restart" => {
                self.count_down(&game, minutes, "restarts").await?;
                if !self.running(&game) {
                    return skipped(OFF);
                }
                let _busy = self.claim(id, "restarting")?;
                self.halt(id, "stop").await?;
                self.check_starved(id).await?;
                self.start(id).await?;
            }
            "backup" => {
                let _busy = self.claim(id, "backing up")?;
                self.back_up(&game, "schedule").await?;
            }
            "command" => {
                let command = input["command"].as_str().unwrap_or_default();
                self.command(&game, command.trim_start_matches('/')).await?;
            }
            _ => return Err(Fault::invalid("Unknown action")),
        }
        Ok(Outcome::Done)
    }

    async fn run_map_task(&self, action: &str, id: &str, minutes: u64) -> Reply<Outcome> {
        const OFF: &str = "The map was off";
        let map = self.ark_map(id).await?;
        let on = self.map_running(&map);
        if action == "start" {
            if on {
                return skipped("The map was already running");
            }
            self.start_map_by_itself(&map).await?;
            return Ok(Outcome::Done);
        }
        if !on {
            return skipped(OFF);
        }
        if action == "backup" {
            return match self.back_up_world(&map, "schedule").await {
                Ok(_) => Ok(Outcome::Done),
                Err(fault) if fault.status == 404 => skipped("There is no world to back up yet"),
                Err(fault) => Err(fault),
            };
        }
        let what = if action == "stop" {
            "stops"
        } else {
            "restarts"
        };
        for left in (1..=minutes).rev() {
            if left == minutes || matches!(left, 1 | 2 | 5 | 10 | 15 | 30) {
                let text = format!("ServerChat Jadro: {}", words(what, left));
                let _ = self.rcon(&map, &text).await;
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
            if !self.map_running(&map) {
                return skipped(OFF);
            }
        }
        match action {
            "stop" => self.stop_map(id, false).await?,
            "restart" => self.restart_map(id).await?,
            _ => return Err(Fault::invalid("Unknown action")),
        }
        Ok(Outcome::Done)
    }
}

fn words(what: &str, minutes: u64) -> String {
    let unit = if minutes == 1 { "minute" } else { "minutes" };
    format!("The server {what} in {minutes} {unit}")
}

/// The zone a schedule names, or the one of Core's computer.
pub(crate) fn zone(name: Option<&str>) -> chrono_tz::Tz {
    name.and_then(|n| n.parse().ok()).unwrap_or_else(cron::here)
}

pub(crate) fn next_times(cron: &str, zone: chrono_tz::Tz, enabled: bool) -> (Value, Vec<i64>) {
    let times = if enabled {
        jadro_tasks::upcoming(cron, zone)
    } else {
        Vec::new()
    };
    let next = times.first().copied().or_else(|| {
        let cron = cron::Cron::parse(cron).filter(|_| enabled)?;
        cron.next(zone, chrono::Utc::now()).map(|t| t.timestamp())
    });
    (json!(next), times)
}
