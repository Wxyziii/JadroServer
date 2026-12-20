use crate::{Fault, Reply};
use axum::{Json, http::StatusCode};
use jadro_database::audit;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use std::{future::Future, sync::Arc, time::Duration};

/// Tells connected clients about a machine: machine, kind and data.
pub type Emit = Arc<dyn Fn(&str, &'static str, Value) + Send + Sync>;

/// Work that a person started. Short work answers with its own error; long work carries on after
/// the answer and can be followed as a job.
#[derive(Clone)]
pub struct Jobs {
    pub db: SqlitePool,
    pub emit: Emit,
}

const PATIENCE: Duration = Duration::from_secs(20);

impl Jobs {
    /// A restart ends all live work, so nothing may still look as if it ran.
    pub async fn recover(&self) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE live_jobs SET state='failed',output='The server restarted',updated_at=unixepoch()
             WHERE state='running'",
        )
        .execute(&self.db)
        .await?;
        Ok(())
    }

    pub async fn start(
        &self,
        machine: &str,
        actor: &str,
        action: &str,
        target: &str,
        work: impl Future<Output = Reply<Value>> + Send + 'static,
    ) -> Reply<(StatusCode, Json<Value>)> {
        self.begin(machine, actor, action, target, PATIENCE, work)
            .await
    }

    /// As `start`, waiting `patience` for the end before answering that it still runs.
    pub async fn begin(
        &self,
        machine: &str,
        actor: &str,
        action: &str,
        target: &str,
        patience: Duration,
        work: impl Future<Output = Reply<Value>> + Send + 'static,
    ) -> Reply<(StatusCode, Json<Value>)> {
        let id = uuid::Uuid::new_v4().to_string();
        let mut tx = self.db.begin().await?;
        sqlx::query(
            "INSERT INTO live_jobs(id,machine_id,actor,action,target,state) VALUES(?,?,?,?,?,'running')",
        )
        .bind(&id)
        .bind(machine)
        .bind(actor)
        .bind(action)
        .bind(target)
        .execute(&mut *tx)
        .await?;
        audit(&mut tx, actor, action, &format!("{machine}/{target}")).await?;
        tx.commit().await?;
        (self.emit)(machine, "job.updated", json!({"id":id,"state":"running"}));
        let (jobs, job, machine) = (self.clone(), id.clone(), machine.to_owned());
        let mut task = tokio::spawn(async move {
            let result = work.await;
            jobs.end(&machine, &job, &result).await;
            result
        });
        match tokio::time::timeout(patience, &mut task).await {
            Ok(Ok(Ok(output))) => Ok((
                StatusCode::ACCEPTED,
                Json(json!({"id":id,"state":"succeeded","output":output})),
            )),
            Ok(Ok(Err(fault))) => Err(fault),
            Ok(Err(_)) => Err(Fault::internal()),
            Err(_) => Ok((
                StatusCode::ACCEPTED,
                Json(json!({"id":id,"state":"running"})),
            )),
        }
    }

    async fn end(&self, machine: &str, id: &str, result: &Reply<Value>) {
        let (state, output) = match result {
            Ok(Value::Null) => ("succeeded", String::new()),
            Ok(value) => ("succeeded", value.to_string()),
            Err(fault) => ("failed", fault.message.clone()),
        };
        let stored =
            sqlx::query("UPDATE live_jobs SET state=?,output=?,updated_at=unixepoch() WHERE id=?")
                .bind(state)
                .bind(output.chars().take(8000).collect::<String>())
                .bind(id)
                .execute(&self.db)
                .await;
        if let Err(error) = stored {
            tracing::error!(%error, "cannot store a job's result");
        }
        (self.emit)(machine, "job.updated", json!({"id":id,"state":state}));
    }

    /// In the same shape as a template job.
    pub async fn find(&self, machine: &str, id: &str) -> Reply<Value> {
        let row: Option<(String, String, String, Option<String>, i64)> = sqlx::query_as(
            "SELECT action,target,state,output,updated_at FROM live_jobs WHERE id=? AND machine_id=?",
        )
        .bind(id)
        .bind(machine)
        .fetch_optional(&self.db)
        .await?;
        let (action, target, state, output, at) = row.ok_or_else(Fault::missing)?;
        Ok(
            json!({"id":id,"action":action,"target":target,"state":state,"attempts":1,
            "output":output,"updated_at":at}),
        )
    }
}
