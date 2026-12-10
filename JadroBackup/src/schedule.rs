use std::{collections::BTreeSet, path::Path};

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
const REQUEST: &str = "/var/lib/jadro-backup-requests/schedule.json";
const APPLIED: &str = "/var/lib/jadro-backup-status/schedule.json";

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Schedule {
    hour_utc: u8,
    minute_utc: u8,
    weekdays: Vec<u8>,
}

impl Schedule {
    fn valid(&self) -> bool {
        self.hour_utc < 24
            && self.minute_utc < 60
            && !self.weekdays.is_empty()
            && self.weekdays.iter().all(|&day| day < 7)
            && self.weekdays.iter().collect::<BTreeSet<_>>().len() == self.weekdays.len()
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    policy: Option<Schedule>,
}

#[derive(Serialize)]
struct View {
    requested: Option<Schedule>,
    applied: Option<Schedule>,
    state: &'static str,
}

/// Check whether the Linux host enabled calendar management.
pub fn configured() -> bool {
    cfg!(target_os = "linux") && std::env::var("JADRO_BACKUP_MANAGE_SCHEDULE").as_deref() == Ok("1")
}

/// Mount the opt-in, administrator-only calendar control.
pub fn routes<S: Clone + Send + Sync + 'static>(
    identity: Identity,
    db: SqlitePool,
    enabled: bool,
) -> Router<S> {
    if enabled {
        Router::new()
            .route("/v1/backups/schedule", get(read).put(change))
            .with_state((identity, db))
    } else {
        Router::new()
    }
}

async fn record(path: &str) -> Api<Option<Policy>> {
    let Some(bytes) = read_record(Path::new(path), 512).await? else {
        return Ok(None);
    };
    let policy: Policy =
        serde_json::from_slice(&bytes).map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
    if policy.policy.as_ref().is_some_and(|value| !value.valid()) {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
    }
    Ok(Some(policy))
}

async fn read(
    State((identity, _)): State<(Identity, SqlitePool)>,
    headers: HeaderMap,
) -> Api<Json<View>> {
    identity.admin(&headers).await?;
    let requested = record(REQUEST).await?;
    let applied = record(APPLIED).await?;
    let state = match (&requested, &applied) {
        (None, None) => "default",
        (Some(request), Some(current)) if request == current => {
            if current.policy.is_none() {
                "default"
            } else {
                "applied"
            }
        }
        _ => "pending",
    };
    Ok(Json(View {
        requested: requested.and_then(|value| value.policy),
        applied: applied.and_then(|value| value.policy),
        state,
    }))
}

async fn change(
    State((identity, db)): State<(Identity, SqlitePool)>,
    headers: HeaderMap,
    Json(mut policy): Json<Policy>,
) -> Api<(StatusCode, Json<Policy>)> {
    let actor = identity.admin(&headers).await?;
    if policy.policy.as_ref().is_some_and(|value| !value.valid()) {
        return Err(ApiError(StatusCode::BAD_REQUEST));
    }
    if let Some(schedule) = &mut policy.policy {
        schedule.weekdays.sort_unstable();
    }
    let bytes =
        serde_json::to_vec(&policy).map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let target =
        std::str::from_utf8(&bytes).map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
    let mut conn = db.acquire().await?;
    jadro_database::audit(&mut conn, &actor, "backup.schedule.requested", target).await?;
    drop(conn);
    let pending = Path::new(DIRECTORY).join(format!(".schedule-{}", token()));
    let result = async {
        let mut options = tokio::fs::OpenOptions::new();
        options.create_new(true).write(true);
        let mut file = options.open(&pending).await?;
        file.write_all(&bytes).await?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Core has a restrictive umask. Only the completed policy is group-readable.
            file.set_permissions(std::fs::Permissions::from_mode(0o640))
                .await?;
        }
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&pending, REQUEST).await?;
        tokio::fs::File::open(DIRECTORY).await?.sync_all().await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&pending).await;
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
    }
    Ok((StatusCode::ACCEPTED, Json(policy)))
}
