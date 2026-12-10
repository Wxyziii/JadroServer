//! Durable, file and directory transfers.

use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};
use uuid::Uuid;

use crate::{
    DriveAuth, DriveState, Drives, directory_transfer,
    error::{Api, ApiError},
    migration::{self, Checkpoint, Control, FileLocation, Migration, Operation},
    paths::checked_path,
};

const MAX_WORKERS: usize = 2;
const MAX_BACKGROUND_COPY: u64 = 64 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum EntryKind {
    #[default]
    File,
    Directory,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCopy {
    source: FileLocation,
    destination: FileLocation,
    #[serde(default)]
    operation: Operation,
    #[serde(default)]
    kind: EntryKind,
    workspace: Option<String>,
}

#[derive(Serialize, FromRow)]
struct Job {
    id: String,
    #[serde(skip_serializing)]
    actor: String,
    source_volume: String,
    source_path: String,
    destination_volume: String,
    destination_path: String,
    operation: String,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    source_recycle_id: Option<String>,
    state: String,
    bytes_copied: i64,
    total_bytes: Option<i64>,
    bytes_per_second: Option<i64>,
    sha256: Option<String>,
    error_status: Option<i64>,
    cancel_requested: bool,
    created_at: i64,
    updated_at: i64,
}

type Routes<A> = (DriveState<A>, SqlitePool);

/// Register operator-scoped job submission, status, listing, cancellation, and retry.
pub fn copy_job_routes<S, A>(drive: Option<Drives>, auth: A, db: SqlitePool) -> Router<S>
where
    A: DriveAuth,
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/v1/drive/copy-jobs", get(list::<A>).post(submit::<A>))
        .route("/v1/drive/transfer-jobs", post(submit::<A>))
        .route(
            "/v1/drive/copy-jobs/{id}",
            get(status::<A>).delete(cancel::<A>),
        )
        .route("/v1/drive/copy-jobs/{id}/retry", post(retry::<A>))
        .with_state((DriveState::new(drive, auth), db))
}

fn sql_error(error: sqlx::Error) -> ApiError {
    tracing::warn!(%error, "Drive copy job database operation failed");
    ApiError(StatusCode::SERVICE_UNAVAILABLE)
}

async fn find(db: &SqlitePool, actor: &str, id: &str) -> Api<Job> {
    sqlx::query_as("SELECT * FROM drive_copy_jobs WHERE id=? AND actor=?")
        .bind(id)
        .bind(actor)
        .fetch_optional(db)
        .await
        .map_err(sql_error)?
        .ok_or(ApiError(StatusCode::NOT_FOUND))
}

async fn submit<A: DriveAuth>(
    State((state, db)): State<Routes<A>>,
    headers: HeaderMap,
    Json(data): Json<NewCopy>,
) -> Api<(StatusCode, Json<Job>)> {
    let drive = state
        .drive
        .as_ref()
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    let actor = state.operator(&headers).await?;
    let workspace = data
        .workspace
        .as_deref()
        .map(crate::paths::identifier)
        .transpose()?;
    if let Some(workspace) = &workspace {
        if data.source.volume != data.destination.volume
            || matches!(data.operation, Operation::Move)
        {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        crate::shared::job_workspace(drive, &actor, workspace, &data.source.volume).await?;
    } else {
        drive.select(&actor, Some(&data.source.volume))?;
        drive.select(&actor, Some(&data.destination.volume))?;
    }
    let source = checked_path(&data.source.path, false)?;
    let destination = checked_path(&data.destination.path, false)?;
    let kind = match data.kind {
        EntryKind::File => "file",
        EntryKind::Directory if !cfg!(target_os = "linux") => {
            return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
        }
        EntryKind::Directory => "directory",
    };
    if data.source.volume == data.destination.volume
        && (source == destination || kind == "directory" && destination.starts_with(&source))
    {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let operation = match data.operation {
        Operation::Copy => "copy",
        Operation::Move if !cfg!(target_os = "linux") => {
            return Err(ApiError(StatusCode::NOT_IMPLEMENTED));
        }
        Operation::Move if data.source.volume == data.destination.volume => {
            return Err(ApiError(StatusCode::BAD_REQUEST));
        }
        Operation::Move => "move",
    };
    let id = Uuid::new_v4().to_string();
    let job = sqlx::query_as(
        "INSERT INTO drive_copy_jobs(id,actor,source_volume,source_path,destination_volume,destination_path,operation,kind,workspace)
         SELECT ?,?,?,?,?,?,?,?,?
         WHERE (SELECT count(*) FROM drive_copy_jobs WHERE state IN ('queued','running','publishing'))<32
         AND (SELECT count(*) FROM drive_copy_jobs WHERE actor=? AND state IN ('queued','running','publishing'))<4
         RETURNING *",
    )
        .bind(&id).bind(&actor).bind(data.source.volume).bind(data.source.path)
        .bind(data.destination.volume).bind(data.destination.path).bind(operation).bind(kind).bind(workspace).bind(&actor)
        .fetch_optional(&db).await.map_err(sql_error)?
        .ok_or(ApiError(StatusCode::TOO_MANY_REQUESTS))?;
    Ok((StatusCode::ACCEPTED, Json(job)))
}

async fn visible(drives: Option<&Drives>, actor: &str, job: &Job) -> Api<()> {
    if let Some(workspace) = &job.workspace {
        let drives = drives.ok_or(ApiError(StatusCode::NOT_FOUND))?;
        crate::shared::job_workspace(drives, actor, workspace, &job.source_volume)
            .await
            .map_err(|_| ApiError(StatusCode::NOT_FOUND))?;
    }
    Ok(())
}

async fn list<A: DriveAuth>(
    State((state, db)): State<Routes<A>>,
    headers: HeaderMap,
) -> Api<Json<Vec<Job>>> {
    let actor = state.operator(&headers).await?;
    let jobs: Vec<Job> = sqlx::query_as(
        "SELECT * FROM drive_copy_jobs WHERE actor=? ORDER BY created_at DESC,rowid DESC LIMIT 50",
    )
    .bind(&actor)
    .fetch_all(&db)
    .await
    .map_err(sql_error)?;
    let mut items = Vec::new();
    for job in jobs {
        if visible(state.drive.as_ref(), &actor, &job).await.is_ok() {
            items.push(job);
        }
    }
    Ok(Json(items))
}

async fn status<A: DriveAuth>(
    State((state, db)): State<Routes<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<Json<Job>> {
    let actor = state.operator(&headers).await?;
    let job = find(&db, &actor, &id).await?;
    visible(state.drive.as_ref(), &actor, &job).await?;
    Ok(Json(job))
}

async fn cancel<A: DriveAuth>(
    State((state, db)): State<Routes<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<Json<Job>> {
    let actor = state.operator(&headers).await?;
    let job = find(&db, &actor, &id).await?;
    visible(state.drive.as_ref(), &actor, &job).await?;
    let updated = sqlx::query_as(
        "UPDATE drive_copy_jobs SET cancel_requested=1,updated_at=unixepoch()
         WHERE id=? AND actor=? AND state IN ('queued','running') RETURNING *",
    )
    .bind(&id)
    .bind(&actor)
    .fetch_optional(&db)
    .await
    .map_err(sql_error)?;
    if let Some(job) = updated {
        return Ok(Json(job));
    }
    find(&db, &actor, &id).await?;
    Err(ApiError(StatusCode::CONFLICT))
}

async fn retry<A: DriveAuth>(
    State((state, db)): State<Routes<A>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Api<(StatusCode, Json<Job>)> {
    let actor = state.operator(&headers).await?;
    let job = find(&db, &actor, &id).await?;
    visible(state.drive.as_ref(), &actor, &job).await?;
    if job.state != "failed" {
        return Err(ApiError(StatusCode::CONFLICT));
    }
    let changed = sqlx::query_as(
        "UPDATE drive_copy_jobs SET state='queued',cancel_requested=0,error_status=NULL,
         total_bytes=NULL,bytes_copied=0,bytes_per_second=NULL,updated_at=unixepoch()
         WHERE id=? AND actor=? AND state='failed'
         AND (SELECT count(*) FROM drive_copy_jobs WHERE state IN ('queued','running','publishing'))<32
         AND (SELECT count(*) FROM drive_copy_jobs WHERE actor=? AND state IN ('queued','running','publishing'))<4
         RETURNING *",
    ).bind(&id).bind(&actor).bind(&actor).fetch_optional(&db).await.map_err(sql_error)?
        .ok_or(ApiError(StatusCode::CONFLICT))?;
    Ok((StatusCode::ACCEPTED, Json(changed)))
}

/// Run the bounded transfer queue in the Core process that owns the workspace mounts.
pub async fn run_copy_jobs(drive: Drives, db: SqlitePool) {
    while let Err(error) = recover(&db, None).await {
        let _ = sql_error(error);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    let mut workers = tokio::task::JoinSet::new();
    loop {
        let delay = match claim_when_capacity(&db, workers.len()).await {
            Ok(Some(job)) => {
                workers.spawn(run_worker(drive.clone(), db.clone(), job));
                continue;
            }
            Ok(None) => Duration::from_secs(1),
            Err(error) => {
                let _ = sql_error(error);
                Duration::from_secs(2)
            }
        };
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            result = workers.join_next(), if !workers.is_empty() => {
                if let Some(Err(error)) = result {
                    tracing::error!(%error, "Drive transfer worker did not finish");
                }
            }
        }
    }
}

async fn claim_when_capacity(db: &SqlitePool, workers: usize) -> Result<Option<Job>, sqlx::Error> {
    if workers >= MAX_WORKERS {
        return Ok(None);
    }
    claim(db).await
}

async fn run_worker(drive: Drives, db: SqlitePool, job: Job) {
    let id = job.id.clone();
    if let Err(error) = run(&drive, &db, job).await {
        let _ = sql_error(error);
        while let Err(error) = recover(&db, Some(&id)).await {
            let _ = sql_error(error);
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
}

async fn recover(db: &SqlitePool, id: Option<&str>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE drive_copy_jobs SET
         state=CASE WHEN state='publishing' THEN 'interrupted' ELSE 'queued' END,
         bytes_per_second=NULL,updated_at=unixepoch()
         WHERE state IN ('running','publishing') AND (? IS NULL OR id=?)",
    )
    .bind(id)
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

async fn claim(db: &SqlitePool) -> Result<Option<Job>, sqlx::Error> {
    sqlx::query_as(
        "UPDATE drive_copy_jobs SET state='running',bytes_copied=0,updated_at=unixepoch()
         WHERE id=(SELECT queued.id FROM drive_copy_jobs AS queued WHERE queued.state='queued'
            AND NOT EXISTS (SELECT 1 FROM drive_copy_jobs AS active WHERE active.actor=queued.actor
                AND active.state IN ('running','publishing'))
            ORDER BY queued.created_at,queued.rowid LIMIT 1)
         RETURNING *",
    )
    .fetch_optional(db)
    .await
}

async fn run(drive: &Drives, db: &SqlitePool, job: Job) -> Result<(), sqlx::Error> {
    let changed = job.workspace.as_ref().and_then(|workspace| {
        drive
            .select(&job.actor, Some(&job.source_volume))
            .ok()
            .map(|volume| {
                crate::events::SharedChange::new(
                    &volume,
                    &format!("{}{workspace}", crate::shared::PREFIX),
                )
            })
    });
    let request = Migration {
        source: FileLocation {
            volume: job.source_volume,
            path: job.source_path,
        },
        destination: FileLocation {
            volume: job.destination_volume,
            path: job.destination_path,
        },
        operation: if job.operation == "move" {
            Operation::Move
        } else {
            Operation::Copy
        },
    };
    let worker_db = db.clone();
    let id = job.id.clone();
    let handle = tokio::runtime::Handle::current();
    let mut last_check = None::<Instant>;
    let mut started = None::<Instant>;
    let workspace = job.workspace.clone();
    let policy = drive.clone();
    let requester = job.actor.clone();
    let volume = request.source.volume.clone();
    let control = Control {
        limit: MAX_BACKGROUND_COPY,
        job: Some(job.id.clone()),
        workspace: job.workspace,
        check: Box::new(move |checkpoint| {
            let publishing = matches!(checkpoint, Checkpoint::Publishing { .. });
            if !publishing
                && last_check.is_some_and(|last| last.elapsed() < Duration::from_millis(500))
            {
                return Ok(());
            }
            if let Some(workspace) = &workspace {
                handle.block_on(crate::shared::job_workspace(
                    &policy, &requester, workspace, &volume,
                ))?;
            }
            last_check = Some(Instant::now());
            let started = started.get_or_insert_with(Instant::now);
            let rate = match &checkpoint {
                Checkpoint::Copying { bytes, .. } => {
                    Some((*bytes as f64 / started.elapsed().as_secs_f64().max(0.001)) as i64)
                }
                _ => None,
            };
            handle.block_on(checkpoint_job(&worker_db, &id, checkpoint, rate))
        }),
    };

    let result = if job.kind == "directory" {
        directory_transfer::execute(drive, job.actor, request, control).await
    } else {
        migration::execute(drive, job.actor, request, control).await
    };
    match result {
        Ok(result) => {
            if let Some(changed) = changed {
                changed.publish();
            }
            sqlx::query(
                "UPDATE drive_copy_jobs SET state='succeeded',bytes_copied=?,sha256=?,bytes_per_second=NULL,updated_at=unixepoch()
                 WHERE id=? AND state='publishing'",
            ).bind(result.bytes as i64).bind(result.sha256).bind(&job.id).execute(db).await?;
        }
        Err(error) => {
            sqlx::query(
                "UPDATE drive_copy_jobs SET state=CASE
                     WHEN state='publishing' THEN 'interrupted'
                     WHEN cancel_requested OR EXISTS(SELECT 1 FROM operators WHERE id=actor AND (disabled_at IS NOT NULL OR drive_enabled=0))
                        THEN 'cancelled'
                     ELSE 'failed' END,
                 error_status=?,bytes_per_second=NULL,updated_at=unixepoch() WHERE id=? AND state IN ('running','publishing')",
            ).bind(i64::from(error.0.as_u16())).bind(&job.id).execute(db).await?;
        }
    }
    Ok(())
}

async fn checkpoint_job(
    db: &SqlitePool,
    id: &str,
    checkpoint: Checkpoint,
    rate: Option<i64>,
) -> Api<()> {
    let (bytes, total, checksum, source_recycle_id, phase) = match checkpoint {
        Checkpoint::Copying { bytes, total } => (
            Some(bytes as i64),
            Some(total as i64),
            None,
            None,
            "running",
        ),
        Checkpoint::Verifying => (None, None, None, None, "running"),
        Checkpoint::Publishing {
            bytes,
            sha256,
            source_recycle_id,
        } => (
            Some(bytes as i64),
            Some(bytes as i64),
            Some(sha256),
            source_recycle_id,
            "publishing",
        ),
    };
    let result = sqlx::query(
        "UPDATE drive_copy_jobs SET state=?,bytes_copied=coalesce(?,bytes_copied),
         total_bytes=coalesce(?,total_bytes),sha256=coalesce(?,sha256),
         source_recycle_id=coalesce(?,source_recycle_id),bytes_per_second=?,updated_at=unixepoch()
         WHERE id=? AND state='running' AND NOT cancel_requested
         AND EXISTS(SELECT 1 FROM operators WHERE id=actor AND disabled_at IS NULL AND drive_enabled=1)",
    )
    .bind(phase)
    .bind(bytes)
    .bind(total)
    .bind(checksum)
    .bind(source_recycle_id)
    .bind(rate)
    .bind(id)
    .execute(db)
    .await
    .map_err(sql_error)?;
    if result.rows_affected() == 1 {
        Ok(())
    } else {
        Err(ApiError(StatusCode::CONFLICT))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_prepublication_jobs_requeue_and_cancel_prevents_publication() {
        let db = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE operators (id TEXT PRIMARY KEY, disabled_at INTEGER, drive_enabled INTEGER NOT NULL DEFAULT 1);
             INSERT INTO operators(id,disabled_at) VALUES ('operator',NULL);",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/0006_drive_copy_jobs.sql"))
            .execute(&db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/0007_drive_move_jobs.sql"))
            .execute(&db)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!(
            "../../migrations/0008_drive_directory_jobs.sql"
        ))
        .execute(&db)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!("../../migrations/0009_drive_shared_jobs.sql"))
            .execute(&db)
            .await
            .unwrap();
        for (id, state, cancel) in [
            ("before", "running", false),
            ("during", "publishing", false),
            ("cancel", "running", true),
        ] {
            sqlx::query(
                "INSERT INTO drive_copy_jobs
                 (id,actor,source_volume,source_path,destination_volume,destination_path,state,cancel_requested)
                 VALUES (?,'operator','primary','source','usb','target',?,?)",
            ).bind(id).bind(state).bind(cancel).execute(&db).await.unwrap();
        }
        let denied = checkpoint_job(
            &db,
            "cancel",
            Checkpoint::Publishing {
                bytes: 1,
                sha256: "digest".into(),
                source_recycle_id: Some("cancel".into()),
            },
            None,
        )
        .await;
        assert!(denied.is_err());
        sqlx::query("UPDATE operators SET drive_enabled=0 WHERE id='operator'")
            .execute(&db)
            .await
            .unwrap();
        let revoked = checkpoint_job(
            &db,
            "before",
            Checkpoint::Publishing {
                bytes: 1,
                sha256: "digest".into(),
                source_recycle_id: None,
            },
            None,
        )
        .await;
        assert!(revoked.is_err());
        sqlx::query("UPDATE operators SET drive_enabled=1 WHERE id='operator'")
            .execute(&db)
            .await
            .unwrap();
        recover(&db, None).await.unwrap();
        assert_eq!(
            find(&db, "operator", "before").await.unwrap().state,
            "queued"
        );
        assert_eq!(
            find(&db, "operator", "during").await.unwrap().state,
            "interrupted"
        );
        assert!(
            find(&db, "operator", "cancel")
                .await
                .unwrap()
                .cancel_requested
        );
        sqlx::query("INSERT INTO operators(id,disabled_at) VALUES ('other',NULL)")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO drive_copy_jobs(id,actor,source_volume,source_path,destination_volume,destination_path)
             VALUES ('other-job','other','primary','source','usb','target')",
        ).execute(&db).await.unwrap();
        let first = claim_when_capacity(&db, 0).await.unwrap().unwrap();
        assert_eq!(first.actor, "operator");
        let second = claim_when_capacity(&db, 1).await.unwrap().unwrap();
        assert_eq!(second.actor, "other");
        assert!(claim_when_capacity(&db, 2).await.unwrap().is_none());
        assert!(claim(&db).await.unwrap().is_none());
    }
}
