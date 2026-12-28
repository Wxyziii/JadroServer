//! What scheduled tasks can do, and where.

use crate::{Core, background::notify};
use jadro_link::{Fault, Reply};
use jadro_tasks::{
    Host, Outcome, Target, Tasks,
    rules::{Fact, News, Past},
};
use serde_json::Value;

/// Containers and projects are named within their machine.
fn within(target: &str) -> Reply<(&str, &str)> {
    target
        .split_once('/')
        .ok_or_else(|| Fault::invalid("Choose what the task is for"))
}

impl Core {
    pub(super) fn tasks(&self) -> Tasks<Core> {
        Tasks {
            db: self.db.clone(),
            identity: self.identity.clone(),
            host: self.clone(),
            watch: self.watch.clone(),
        }
    }
    async fn machines_with(&self, what: &str) -> Reply<Vec<(String, String)>> {
        Ok(sqlx::query_as(
            "SELECT id,name FROM machines WHERE revoked_at IS NULL AND json_extract(live,?)=1 ORDER BY rowid",
        )
        .bind(format!("$.{what}"))
        .fetch_all(&self.db)
        .await?)
    }
}

impl jadro_system::Names for Core {
    async fn owner(&self, container: &str) -> Option<(&'static str, String, String)> {
        let games = self.games.as_ref()?;
        let (kind, id) = match container.strip_prefix("jadro-game-") {
            Some(id) => ("game", id),
            None => ("ark", container.strip_prefix("jadro-ark-")?),
        };
        let name = games.task_target_name(kind, id).await.ok()??;
        Some((kind, id.to_owned(), name))
    }
}

impl Host for Core {
    async fn targets(&self) -> Reply<Vec<Target>> {
        let mut out = match &self.games {
            Some(games) => games.task_targets().await?,
            None => Vec::new(),
        };
        for (machine, title) in self.machines_with("containers").await? {
            // A machine that is off has nothing to offer now.
            let Ok((containers, projects)) =
                jadro_containers::names(&self.db, &self.hub, &machine).await
            else {
                continue;
            };
            for (kind, names) in [("project", projects), ("container", containers)] {
                out.extend(names.into_iter().map(|name| Target {
                    kind,
                    id: format!("{machine}/{name}"),
                    name,
                    machine_id: machine.clone(),
                    detail: title.clone(),
                    without: Vec::new(),
                }));
            }
        }
        for (machine, title) in self.machines_with("system.services").await? {
            let patience = std::time::Duration::from_secs(5);
            let Ok(all) = jadro_system::services(&self.hub, &machine, patience).await else {
                continue;
            };
            let names = all.iter().filter(|s| s["can_control"] == true);
            out.extend(names.filter_map(|s| s["name"].as_str()).map(|unit| Target {
                kind: "service",
                id: format!("{machine}/{unit}"),
                name: unit.trim_end_matches(".service").into(),
                machine_id: machine.clone(),
                detail: title.clone(),
                without: Vec::new(),
            }));
        }
        if jadro_backup::manual_configured() {
            let machine = crate::alerts::own_machine(&self.db).await?;
            out.push(Target {
                kind: "backup",
                id: "nightly".into(),
                name: "Nightly Backup".into(),
                machine_id: machine.unwrap_or_default(),
                detail: String::new(),
                without: Vec::new(),
            });
        }
        if jadro_media::libraries_configured() {
            let machine = crate::alerts::own_machine(&self.db).await?;
            out.push(Target {
                kind: "media",
                id: "libraries".into(),
                name: "Media Libraries".into(),
                machine_id: machine.unwrap_or_default(),
                detail: String::new(),
                without: Vec::new(),
            });
        }
        Ok(out)
    }

    async fn name(&self, kind: &str, id: &str) -> Reply<Option<String>> {
        match (kind, &self.games) {
            ("game" | "ark", Some(games)) => games.task_target_name(kind, id).await,
            // Its machine would have to be asked, which a list shouldn't wait for.
            _ => Err(Fault::internal()),
        }
    }

    async fn run(&self, action: &'static str, target: &str, input: &Value) -> Reply<Outcome> {
        let (kind, verb) = action.split_once('.').unwrap_or_default();
        match kind {
            "game" | "ark" => {
                let games = self
                    .games
                    .as_ref()
                    .ok_or_else(|| Fault::conflict("Game servers aren't set up on this server"))?;
                return games.run_task(action, target, input).await;
            }
            "container" => {
                let (machine, name) = within(target)?;
                jadro_containers::act_by_name(&self.hub, machine, name, verb).await?;
            }
            "project" => {
                let (machine, name) = within(target)?;
                let act = |verb| {
                    jadro_containers::act_on_project(&self.db, &self.hub, machine, name, verb)
                };
                if verb == "update" {
                    act("pull").await?;
                    act("up").await?;
                } else {
                    act(verb).await?;
                }
            }
            "service" => {
                let (machine, unit) = within(target)?;
                jadro_system::act_on_service(&self.hub, machine, unit, verb).await?;
            }
            "backup" => jadro_backup::run_and_wait()
                .await
                .map_err(Fault::conflict)?,
            "media" => jadro_media::scan_and_wait().await?,
            _ => return Err(Fault::invalid("Unknown action")),
        }
        Ok(Outcome::Done)
    }

    async fn others(&self) -> Reply<Vec<Value>> {
        match &self.games {
            Some(games) => games.schedules_as_tasks().await,
            None => Ok(Vec::new()),
        }
    }

    async fn tell(&self, machine: &str, kind: &'static str, text: &str) {
        let made = async {
            let mut db = self.db.acquire().await?;
            // Something about a machine that is gone still has to be told.
            let known: Option<String> = sqlx::query_scalar("SELECT id FROM machines WHERE id=?")
                .bind(machine)
                .fetch_optional(&mut *db)
                .await?;
            let machine = match known {
                Some(id) => Some(id),
                None => crate::alerts::own_machine(&self.db).await?,
            };
            let Some(machine) = machine else {
                return Ok(None);
            };
            let text: String = text.chars().take(300).collect();
            let event = notify(&mut db, &machine, kind, &text).await?;
            Ok::<_, sqlx::Error>(Some((machine, event)))
        };
        match made.await {
            Ok(Some((machine, event))) => self.emit(&machine, "notification.created", event),
            Ok(None) => {}
            Err(error) => tracing::error!(%error, "cannot store a notification"),
        }
    }

    async fn facts(&self) -> Reply<Vec<Fact>> {
        let mut out = match &self.games {
            Some(games) => games.facts().await?,
            None => Vec::new(),
        };
        let machines: Vec<(String, String, i64, bool, Option<String>)> = sqlx::query_as(
            "SELECT m.id,m.name,m.memory_bytes,m.offline_at IS NULL,
                (SELECT payload FROM samples WHERE machine_id=m.id AND recorded_at>unixepoch()-300 ORDER BY id DESC LIMIT 1)
             FROM machines m WHERE m.revoked_at IS NULL AND m.last_seen IS NOT NULL",
        )
        .fetch_all(&self.db)
        .await?;
        for (id, name, memory, online, sample) in machines {
            let sample: Value = sample
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            let used = sample["memory_used_bytes"].as_f64();
            out.push(Fact {
                kind: "machine",
                machine_id: id.clone(),
                id,
                name,
                state: if online { "online" } else { "offline" }.into(),
                cpu: sample["cpu_percent"].as_f64(),
                memory: used
                    .filter(|_| memory > 0)
                    .map(|u| (u / memory as f64 * 100.0).min(100.0)),
                disks: disks(&sample),
                ..Default::default()
            });
        }
        Ok(out)
    }

    async fn news(&self, after: Option<i64>) -> Reply<(i64, Vec<News>)> {
        let last: Option<i64> = sqlx::query_scalar("SELECT max(id) FROM notifications")
            .fetch_one(&self.db)
            .await?;
        let last = last.unwrap_or(0);
        let Some(after) = after else {
            return Ok((last, Vec::new()));
        };
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT kind,target,machine_id FROM notifications WHERE id>? AND id<=? AND kind NOT LIKE 'rule.%' ORDER BY id",
        )
        .bind(after)
        .bind(last)
        .fetch_all(&self.db)
        .await?;
        let news = rows.into_iter().map(|(kind, target, machine_id)| News {
            kind,
            target,
            machine_id,
        });
        Ok((last.max(after), news.collect()))
    }

    async fn past(&self, trigger: &str, fact: &Fact) -> Reply<Option<Vec<Past>>> {
        match (trigger, &self.games) {
            // Nobody writes down who was on an ARK map.
            ("server.empty" | "server.memory", Some(games)) if fact.target == "game" => {
                return games
                    .past(&fact.id, trigger == "server.empty")
                    .await
                    .map(Some);
            }
            ("machine.cpu" | "machine.memory" | "machine.disk", _) => {}
            _ => return Ok(None),
        }
        let memory: i64 = sqlx::query_scalar("SELECT memory_bytes FROM machines WHERE id=?")
            .bind(&fact.id)
            .fetch_one(&self.db)
            .await?;
        // A reading a minute is plenty for a day.
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT recorded_at,payload FROM samples WHERE id IN (SELECT max(id) FROM samples
             WHERE machine_id=? AND recorded_at>unixepoch()-86400 GROUP BY recorded_at/60) ORDER BY id",
        )
        .bind(&fact.id)
        .fetch_all(&self.db)
        .await?;
        let mut out = Vec::new();
        for (at, sample) in rows {
            let sample: Value = serde_json::from_str(&sample).unwrap_or_default();
            let one = |value: Option<f64>| {
                value.map(|value| Past {
                    at,
                    part: String::new(),
                    value,
                })
            };
            match trigger {
                "machine.cpu" => out.extend(one(sample["cpu_percent"].as_f64())),
                "machine.memory" => out.extend(one(sample["memory_used_bytes"]
                    .as_f64()
                    .map(|u| u / memory.max(1) as f64 * 100.0))),
                _ => out.extend(disks(&sample).into_iter().map(|(part, value)| Past {
                    at,
                    part,
                    value,
                })),
            }
        }
        Ok(Some(out))
    }

    async fn reported(&self, kind: &str) -> Reply<Option<Vec<(i64, String)>>> {
        if kind.starts_with("server.") {
            return Ok(None);
        }
        Ok(Some(
            sqlx::query_as(
                "SELECT n.recorded_at,m.name FROM notifications n JOIN machines m ON m.id=n.machine_id
                 WHERE n.kind=? AND n.recorded_at>unixepoch()-7*86400 ORDER BY n.id",
            )
            .bind(kind)
            .fetch_all(&self.db)
            .await?,
        ))
    }
}

/// Each disk's place and how full it is. Boot partitions and packaged apps are full by design.
fn disks(sample: &Value) -> Vec<(String, f64)> {
    let all = sample["disks"].as_array().into_iter().flatten();
    all.filter_map(|disk| {
        let place = disk["mount"].as_str()?;
        let (total, free) = (
            disk["total_bytes"].as_f64()?,
            disk["available_bytes"].as_f64()?,
        );
        let small = total < 8e9 || ["/boot", "/snap"].iter().any(|p| place.starts_with(p));
        (!small).then(|| (place.to_owned(), (1.0 - free / total) * 100.0))
    })
    .collect()
}
