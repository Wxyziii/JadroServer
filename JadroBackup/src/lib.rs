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

mod control;
mod destination;
mod health;
mod history;
mod inventory;
mod restore;
mod retention;
mod runs;
mod schedule;
use tokio::io::AsyncReadExt;

pub use control::{manual_configured, request_routes, run_and_wait};
pub use destination::destination_routes;
pub use restore::restore_routes;
pub use retention::retention_routes;
pub use runs::{Runs, last_runs, offsite_routes};
pub use schedule::{configured as schedule_configured, routes as schedule_routes};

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
    /// Sending the backup to its second place, outside the home.
    Offsite,
    /// A disk that belongs in the backup wasn't mounted; everything else was saved.
    Drive,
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
        let status: Self =
            serde_json::from_slice(bytes).map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
        status.validate()
    }

    fn validate(self) -> Api<Self> {
        let ordered = self
            .started_at
            .zip(self.finished_at)
            .is_some_and(|(start, finish)| start <= finish);
        let valid = match self.state {
            RunState::NeverRun => false,
            RunState::Running => {
                self.started_at.is_some()
                    && self.finished_at.is_none()
                    && self.exit_code.is_none()
                    && self.phase.is_some()
                    && self.phase != Some(Phase::Complete)
            }
            RunState::Succeeded => {
                ordered
                    && self.exit_code == Some(0)
                    && self.phase == Some(Phase::Complete)
                    && self.destination == Destination::Verified
            }
            RunState::Failed => {
                ordered && self.exit_code.is_some_and(|code| code != 0) && self.phase.is_some()
            }
        };
        if valid {
            Ok(self)
        } else {
            Err(ApiError(StatusCode::SERVICE_UNAVAILABLE))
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
        .route("/v1/backups/run-health", get(health::health))
        .route("/v1/backups/inventory", get(inventory::inventory))
        .route("/v1/backups/history", get(history::history))
        .with_state((identity, status_file))
}

async fn status(
    State((identity, path)): State<(Identity, PathBuf)>,
    headers: HeaderMap,
) -> Api<Json<BackupStatus>> {
    identity.admin(&headers).await?;
    current_status(&path).await.map(Json)
}

async fn current_status(path: &Path) -> Api<BackupStatus> {
    match read_record(path, MAX_STATUS_BYTES).await? {
        Some(bytes) => BackupStatus::read(&bytes),
        None => Ok(BackupStatus::never_run()),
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
