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

    let created = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(MARKER)
        .await;
    match created {
        Ok(_) => Ok(StatusCode::ACCEPTED),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(StatusCode::ACCEPTED),
        Err(_) => Err(ApiError(StatusCode::SERVICE_UNAVAILABLE)),
    }
}
