//! Keeps an eye on every server: its state, history and crashes.

use crate::{Game, Games, lock};
use jadro_containers::contract::Call;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const PACE: Duration = Duration::from_secs(5);
const GIVE_UP: usize = 3;

#[derive(Clone, Default)]
pub struct Live {
    /// The Agent's last answer.
    pub row: Value,
    pub crashes: Vec<Instant>,
    restarts: i64,
    pub pressure: crate::memory::Pressure,
    /// It ran out of memory, and Docker has already started it again.
    pub starved: bool,
    ran_out_at: Option<i64>,
    pub world_bytes: Option<u64>,
    measured: Option<Instant>,
    sampled: Option<Instant>,
    /// When a server that doesn't save by itself was last told to.
    pub kept: Option<Instant>,
    state: &'static str,
    /// Whether saving was turned on again after this process started.
    saving: bool,
}

impl Live {
    /// How often it was started again since a person started it.
    pub(crate) fn crashes(&self) -> i64 {
        self.restarts
    }
}

impl Games {
    pub(crate) fn running(&self, game: &Game) -> bool {
        let live = lock(&self.live);
        let state = live.get(&game.id).and_then(|l| l.row["state"].as_str());
        matches!(state, Some("running" | "restarting" | "paused"))
    }

    pub(crate) fn state(&self, game: &Game, live: &Live) -> (&'static str, Option<String>) {
        let detail = game.doc.detail.clone();
        match self.doing(&game.id) {
            Some("restarting") => return ("starting", None),
            // Other work, such as a backup, goes on while the server runs.
            Some(doing @ ("installing" | "starting" | "stopping" | "updating")) => {
                return (doing, None);
            }
            _ => {}
        }
        if !game.doc.installed {
            let text = "It isn't installed yet. Starting it installs it.";
            return ("stopped", Some(detail.unwrap_or_else(|| text.into())));
        }
        if self.hub.capabilities(&game.machine).is_none() {
            return ("unreachable", Some("The machine isn't connected.".into()));
        }
        if game.doc.crashed {
            return ("crashed", detail);
        }
        match live.row["state"].as_str() {
            Some("running") if live.row["status"].is_object() => ("running", detail),
            Some("running") => ("starting", detail),
            Some("restarting") => {
                let text = "It stopped by itself and is starting again.";
                ("crashed", Some(text.into()))
            }
            _ => ("stopped", detail),
        }
    }

    pub(crate) fn note_newest(&self, kind: &str, versions: &[(String, bool)]) {
        if let Some((version, _)) = versions.iter().find(|v| v.1) {
            lock(&self.newest).insert(kind.to_owned(), version.clone());
        }
    }

    pub(crate) async fn keep_versions(self) {
        loop {
            let games = self.load(None, false).await.unwrap_or_default();
            let kinds: std::collections::BTreeSet<_> =
                games.into_iter().map(|g| g.doc.kind).collect();
            for kind in kinds
                .into_iter()
                .filter(|k| crate::steam::title(k).is_none())
            {
                if let Ok(versions) = self.web.games(&kind).await {
                    self.note_newest(&kind, &versions);
                }
            }
            tokio::time::sleep(Duration::from_secs(1800)).await;
        }
    }

    pub(crate) async fn watch(self) {
        let mut tick = tokio::time::interval(PACE);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Ok(games) = self.load(None, false).await else {
                continue;
            };
            let mut machines: Vec<_> = games.iter().map(|g| g.machine.clone()).collect();
            machines.sort();
            machines.dedup();
            for machine in machines {
                if self.look(&machine).await {
                    for game in games.iter().filter(|g| g.machine == machine) {
                        self.judge(game).await;
                    }
                }
            }
        }
    }

    /// Asks a machine about its servers now.
    pub(crate) async fn look(&self, machine: &str) -> bool {
        if self.hub.capabilities(machine).is_none() {
            return false;
        }
        let answer = self
            .hub
            .ask::<Vec<Value>>(machine, &Call::Games, Duration::from_secs(20));
        let Ok(rows) = answer.await else { return false };
        let mut changed = Vec::new();
        let mut live = lock(&self.live);
        for row in rows {
            let Some(id) = row["id"].as_str().map(str::to_owned) else {
                continue;
            };
            let entry = live.entry(id.clone()).or_default();
            let ran_out = row["ran_out_at"].as_i64();
            let restarts = row["restart_count"].as_i64().unwrap_or(0);
            // The count starts again when a person starts the server.
            if restarts > entry.restarts && !entry.row.is_null() {
                entry.crashes.push(Instant::now());
                entry.starved |= ran_out.is_some() && ran_out != entry.ran_out_at;
            }
            entry.ran_out_at = ran_out;
            entry.restarts = restarts;
            let (used, limit) = (&row["memory_bytes"], &row["memory_limit_bytes"]);
            let java = row["steam"].is_null();
            if entry.pressure.note(used.as_u64(), limit.as_u64(), java) {
                changed.push(id);
            }
            entry.row = row;
        }
        drop(live);
        for id in changed {
            let _ = self.events.send(json!({"type":"game.changed","id":id}));
        }
        true
    }

    async fn judge(&self, game: &Game) {
        // The list is from before the answer; a change in between belongs to the next round.
        let Ok(game) = self.find(&game.id).await else {
            return;
        };
        let busy = self.doing(&game.id).is_some();
        let Some(live) = ({
            let mut all = lock(&self.live);
            all.get_mut(&game.id).map(|live| {
                live.crashes
                    .retain(|at| at.elapsed() < Duration::from_secs(600));
                live.clone()
            })
        }) else {
            return;
        };
        let state = self.state(&game, &live).0;
        if state != live.state {
            if let Some(live) = lock(&self.live).get_mut(&game.id) {
                live.state = state;
            }
            let kind = if state == "crashed" {
                "game.crashed"
            } else {
                "game.changed"
            };
            let _ = self.events.send(json!({"type":kind,"id":game.id}));
        }
        let up = live.row["status"].is_object();
        if up && game.is_valheim() {
            self.note_valheim(&game, &live.row["status"]).await;
        }
        if up && game.is_zomboid() {
            self.note_zomboid(&game, &live.row["status"]).await;
        }
        if up && game.is_terraria() {
            self.note_terraria(&game, &live.row["status"]).await;
        }
        if up && !busy && game.is_unturned() {
            self.note_unturned(&game, &live.row["status"]).await;
        }
        if up && !live.saving && !busy {
            // A backup that was cut off by a restart of Core leaves it turned off.
            if let Some(live) = lock(&self.live).get_mut(&game.id) {
                live.saving = true;
            }
            let _ = self.loud(&game).await;
        }
        if up
            && live
                .sampled
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(29))
        {
            self.sample(&game, &live.row).await;
        }
        if !busy && game.doc.wanted && !game.doc.crashed {
            let gone = matches!(live.row["state"].as_str(), Some("exited" | "dead"));
            if gone || live.starved || live.crashes.len() >= GIVE_UP {
                self.give_up(&game, &live, gone).await;
                return;
            }
        }
        let stale = live
            .measured
            .is_none_or(|at| at.elapsed() > Duration::from_secs(1800));
        if !busy && game.doc.installed && stale {
            if let Some(live) = lock(&self.live).get_mut(&game.id) {
                live.measured = Some(Instant::now());
            }
            if let Ok(size) = self.world_size(&game).await {
                self.measured(&game.id, size);
            }
        }
    }

    pub(crate) fn measured(&self, id: &str, size: u64) {
        if let Some(live) = lock(&self.live).get_mut(id) {
            live.world_bytes = Some(size);
        }
    }

    async fn give_up(&self, game: &Game, live: &Live, gone: bool) {
        let Ok(busy) = self.claim(&game.id, "stopping") else {
            return;
        };
        if !gone {
            let call = Call::GameAction {
                id: game.id.clone(),
                action: "stop".into(),
            };
            let _ = self.ask::<Value>(game, call).await;
        }
        if live.starved || crate::memory::ended_so(&live.row) {
            self.note_ran_out(game, false).await;
            drop(busy);
            self.look(&game.machine).await;
            return;
        }
        let detail = if gone {
            "It stopped by itself. The console shows why."
        } else {
            "It stopped by itself several times in a row. The console shows why."
        };
        let _ = self
            .change(&game.id, |g| {
                g.doc.wanted = false;
                g.doc.crashed = true;
                g.doc.detail = Some(detail.into());
            })
            .await;
        drop(busy);
        self.look(&game.machine).await;
    }

    pub(crate) async fn note_ran_out(&self, game: &Game, stopping: bool) {
        let most = self.most_memory(&game.machine).await;
        let limit = game.doc.memory_mb;
        tracing::warn!(game = %game.id, limit_mb = limit, stopping, "a server ran out of memory");
        let _ = self
            .change(&game.id, |g| {
                g.doc.wanted = false;
                g.doc.crashed = true;
                g.doc.out_of_memory_mb = Some(limit);
                g.doc.detail = Some(crate::memory::ran_out(limit, most, stopping));
            })
            .await;
    }

    /// Why a server mustn't be started again as part of other work.
    pub(crate) async fn check_starved(&self, id: &str) -> jadro_link::Reply<()> {
        let game = self.find(id).await?;
        if crate::memory::starved(game.doc.out_of_memory_mb, game.doc.memory_mb) {
            let detail = game.doc.detail.unwrap_or_default();
            return Err(jadro_link::Fault::conflict(detail));
        }
        Ok(())
    }

    async fn sample(&self, game: &Game, row: &Value) {
        if let Some(live) = lock(&self.live).get_mut(&game.id) {
            live.sampled = Some(Instant::now());
        }
        let (players, cpu) = (
            row["status"]["online"].as_i64(),
            row["cpu_percent"].as_f64(),
        );
        let memory = row["memory_bytes"].as_i64();
        let stored = sqlx::query(
            "INSERT OR REPLACE INTO game_samples(game_id,time,players_online,cpu_percent,memory_bytes)
             VALUES(?,unixepoch(),?,?,?)",
        )
        .bind(&game.id)
        .bind(players)
        .bind(cpu)
        .bind(memory)
        .execute(&self.jobs.db)
        .await;
        if let Err(error) = stored {
            tracing::error!(%error, "cannot store a game's reading");
        }
        let _ = self.events.send(
            json!({"type":"game.stats","id":game.id,"players_online":players,
            "tps":null,"cpu_percent":cpu,"memory_bytes":memory}),
        );
    }

    pub(crate) async fn history(&self, game: &Game, after: i64) -> Result<Vec<Value>, sqlx::Error> {
        type Row = (i64, Option<i64>, Option<f64>, Option<i64>);
        let mut rows: Vec<Row> = sqlx::query_as(
            "SELECT time,players_online,cpu_percent,memory_bytes FROM game_samples
             WHERE game_id=? AND time>? ORDER BY time DESC LIMIT 120",
        )
        .bind(&game.id)
        .bind(after)
        .fetch_all(&self.jobs.db)
        .await?;
        rows.reverse();
        Ok(rows
            .into_iter()
            .map(|(time, players, cpu, memory)| {
                json!({"time":time,"players_online":players,"tps":null,"cpu_percent":cpu,"memory_bytes":memory})
            })
            .collect())
    }
}
