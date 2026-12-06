use std::path::Path;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use jadro_common::{
    http::{Api, ApiError},
    token,
};
use jadro_identity::Identity;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::io::AsyncWriteExt;

use crate::read_record;

const DIRECTORY: &str = "/var/lib/jadro-backup-requests";
const POLICY: &str = "/var/lib/jadro-backup-requests/retention.json";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Retention {
    daily: u8,
    weekly: u8,
    monthly: u8,
}

impl Retention {
    fn valid(self) -> bool {
        [self.daily, self.weekly, self.monthly]
            .into_iter()
            .all(|count| (1..=99).contains(&count))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    policy: Retention,
    confirm: bool,
}

#[derive(Serialize)]
struct Policy {
    policy: Option<Retention>,
}

/// Mount the optional administrator-only retention control.
pub fn retention_routes<S: Clone + Send + Sync + 'static>(
    identity: Identity,
    database: SqlitePool,
    enabled: bool,
) -> Router<S> {
    if enabled {
        Router::new()
            .route("/v1/backups/retention", get(policy).put(change))
            .with_state((identity, database))
    } else {
        Router::new()
    }
}

async fn policy(
    State((identity, _)): State<(Identity, SqlitePool)>,
    headers: HeaderMap,
) -> Api<Json<Policy>> {
    identity.admin(&headers).await?;
    let policy = if let Some(bytes) = read_record(Path::new(POLICY), 512).await? {
        let policy: Retention = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        if !policy.valid() {
            return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
        }
        Some(policy)
    } else {
        None
    };
    Ok(Json(Policy { policy }))
}

async fn change(
    State((identity, db)): State<(Identity, SqlitePool)>,
    headers: HeaderMap,
    Json(input): Json<Change>,
) -> Api<(StatusCode, Json<Policy>)> {
    let actor = identity.admin(&headers).await?;
    if !input.confirm || !input.policy.valid() {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    let bytes = serde_json::to_vec(&input.policy)
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let mut conn = db.acquire().await?;
    jadro_database::audit(
        &mut conn,
        &actor,
        "backup.retention.requested",
        &format!(
            "{}/{}/{}",
            input.policy.daily, input.policy.weekly, input.policy.monthly
        ),
    )
    .await?;
    drop(conn);

    let pending = Path::new(DIRECTORY).join(format!(".retention-{}", token()));
    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&pending)
            .await?;
        file.write_all(&bytes).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&pending, POLICY).await?;
        tokio::fs::File::open(DIRECTORY).await?.sync_all().await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&pending).await;
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(Policy {
            policy: Some(input.policy),
        }),
    ))
}
