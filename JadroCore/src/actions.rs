//! What scheduled tasks can do, and where.

use crate::{Core, background::notify};
use jadro_link::{Fault, Reply};
use jadro_tasks::{Host, Outcome, Target, Tasks};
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
            "backup" => jadro_backup::run_and_wait()
                .await
                .map_err(Fault::conflict)?,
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

    async fn trouble(&self, machine: &str, task: &str) {
        let made = async {
            let mut db = self.db.acquire().await?;
            notify(&mut db, machine, "task.failed", task).await
        };
        match made.await {
            Ok(event) => self.emit(machine, "notification.created", event),
            Err(error) => tracing::error!(%error, "cannot report a failing task"),
        }
    }
}
