//! Read-only administration interface for the local backup runner.

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use jadro_common::http::{Api, ApiError};
use jadro_identity::Identity;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

mod inventory;
use tokio::io::AsyncReadExt;

const MAX_STATUS_BYTES: u64 = 4096;

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RunState {
    NeverRun,
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Destination,
    Database,
    Backup,
    RepositoryCheck,
    Retention,
    Complete,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Destination {
    Unverified,
    Verified,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BackupStatus {
    state: RunState,
    phase: Option<Phase>,
    destination: Destination,
    started_at: Option<u64>,
    finished_at: Option<u64>,
    exit_code: Option<u8>,
}

impl BackupStatus {
    fn never_run() -> Self {
        Self {
            state: RunState::NeverRun,
            phase: None,
            destination: Destination::Unverified,
            started_at: None,
            finished_at: None,
            exit_code: None,
        }
    }

    fn read(bytes: &[u8]) -> Api<Self> {
        let unavailable = || ApiError(StatusCode::SERVICE_UNAVAILABLE);
        let status: Self = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
        let ordered = status
            .started_at
            .zip(status.finished_at)
            .is_some_and(|(start, finish)| start <= finish);
        let valid = match status.state {
            RunState::NeverRun => false,
            RunState::Running => {
                status.started_at.is_some()
                    && status.finished_at.is_none()
                    && status.exit_code.is_none()
                    && status.phase.is_some()
                    && status.phase != Some(Phase::Complete)
            }
            RunState::Succeeded => {
                ordered
                    && status.exit_code == Some(0)
                    && status.phase == Some(Phase::Complete)
                    && status.destination == Destination::Verified
            }
            RunState::Failed => {
                ordered && status.exit_code.is_some_and(|code| code != 0) && status.phase.is_some()
            }
        };
        if valid {
            Ok(status)
        } else {
            Err(unavailable())
        }
    }
}

/// Mounts administrator-only backup status and inventory routes.
pub fn routes<S: Clone + Send + Sync + 'static>(
    identity: Identity,
    status_file: PathBuf,
) -> Router<S> {
    Router::new()
        .route("/v1/backups/status", get(status))
        .route("/v1/backups/inventory", get(inventory::inventory))
        .with_state((identity, status_file))
}

async fn status(
    State((identity, path)): State<(Identity, PathBuf)>,
    headers: HeaderMap,
) -> Api<Json<BackupStatus>> {
    identity.admin(&headers).await?;
    match read_record(&path, MAX_STATUS_BYTES).await? {
        Some(bytes) => BackupStatus::read(&bytes).map(Json),
        None => Ok(Json(BackupStatus::never_run())),
    }
}

async fn read_record(path: &Path, limit: u64) -> Api<Option<Vec<u8>>> {
    let file_type = match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE)),
    };
    if !file_type.is_file() {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
    if bytes.len() as u64 > limit {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
    }
    Ok(Some(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_backup_status_preserves_bounded_fields() {
        let status = BackupStatus::read(br#"{"state":"succeeded","phase":"complete","destination":"verified","started_at":17,"finished_at":20,"exit_code":0}"#).unwrap();
        assert_eq!(status.state, RunState::Succeeded);
        assert_eq!(status.finished_at, Some(20));
    }

    #[test]
    fn invalid_snapshot_is_not_available() {
        for bytes in [
            br#"{"state":"succeeded","phase":"backup","destination":"verified","started_at":17,"finished_at":20,"exit_code":1}"#.as_slice(),
            br#"{"state":"failed","phase":"destination","destination":"unverified","started_at":17,"finished_at":20,"exit_code":1,"error":"private diagnostic"}"#,
        ] {
            assert_eq!(BackupStatus::read(bytes).unwrap_err().0, StatusCode::SERVICE_UNAVAILABLE);
        }
    }
}
