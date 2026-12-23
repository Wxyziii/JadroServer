//! Queue the one fixed backup action through a systemd-watched marker.

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use jadro_common::http::{Api, ApiError};
use jadro_identity::Identity;
use sqlx::SqlitePool;

const MARKER: &str = "/var/lib/jadro-backup-requests/start";

/// Install the manual backup endpoint when the local administrator has enabled systemd handoff.
pub fn request_routes<S: Clone + Send + Sync + 'static>(
    identity: Identity,
    db: SqlitePool,
    enabled: bool,
) -> Router<S> {
    if enabled {
        Router::new()
            .route("/v1/backups/runs", post(start))
            .with_state((identity, db))
    } else {
        Router::new()
    }
}

async fn start(
    State((identity, db)): State<(Identity, SqlitePool)>,
    headers: HeaderMap,
) -> Api<StatusCode> {
    let actor = identity.admin(&headers).await?;
    let mut connection = db.acquire().await?;
    jadro_database::audit(&mut connection, &actor, "backup.requested", "local").await?;
    drop(connection);

    request().await?;
    Ok(StatusCode::ACCEPTED)
}

/// Whether the local administrator lets Core ask for a backup.
pub fn manual_configured() -> bool {
    cfg!(target_os = "linux") && std::env::var("JADRO_BACKUP_MANUAL").as_deref() == Ok("1")
}

async fn request() -> Api<()> {
    let created = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(MARKER)
        .await;
    match created {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(_) => Err(ApiError(StatusCode::SERVICE_UNAVAILABLE)),
    }
}

/// Asks for a backup and waits for its end. `Err` says why there is none.
pub async fn run_and_wait() -> Result<(), String> {
    let end = async || {
        let [last, _] = crate::last_runs().await;
        last.filter(|r| !r.running && !r.never)
            .map(|r| (r.finished_at, r.failed))
    };
    let before = end().await;
    request()
        .await
        .map_err(|_| "The backup couldn't be asked for".to_owned())?;
    for _ in 0..(6 * 3600 / 5) {
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        let now = end().await;
        match now {
            Some((at, failed)) if before.as_ref().is_none_or(|b| b.0 != at) => {
                return failed.map_or(Ok(()), |phase| Err(format!("The backup failed ({phase})")));
            }
            _ => {}
        }
    }
    Err("The backup didn't finish within six hours".into())
}
