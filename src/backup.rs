use super::{Api, ApiError, Core};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tokio::io::AsyncReadExt;

const STATUS_FILE: &str = "/var/lib/jadro-backup-status/latest.json";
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
pub(super) struct BackupStatus {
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

pub(super) async fn status(
    State(core): State<Core>,
    headers: HeaderMap,
) -> Api<Json<BackupStatus>> {
    core.admin(&headers).await?;
    let path = Path::new(STATUS_FILE);
    let file_type = match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) => metadata.file_type(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Json(BackupStatus::never_run()));
        }
        Err(_) => return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE)),
    };
    if !file_type.is_file() {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
    let mut bytes = Vec::new();
    file.take(MAX_STATUS_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE))?;
    if bytes.len() as u64 > MAX_STATUS_BYTES {
        return Err(ApiError(StatusCode::SERVICE_UNAVAILABLE));
    }
    BackupStatus::read(&bytes).map(Json)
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
