use super::{Api, BackupStatus, Identity, RunState, current_status};
use axum::{Json, extract::State, http::HeaderMap};
use serde::Serialize;
use std::{path::PathBuf, time::Duration};

#[derive(Debug, Eq, PartialEq)]
enum Unit {
    Active,
    Inactive,
    Unknown,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Health {
    NeverRun,
    Running,
    Stale,
    Unverified,
    Succeeded,
    Failed,
}

#[derive(Serialize)]
pub(super) struct RunHealth {
    state: Health,
    started_at: Option<u64>,
    finished_at: Option<u64>,
}

pub(super) async fn health(
    State((identity, path)): State<(Identity, PathBuf)>,
    headers: HeaderMap,
) -> Api<Json<RunHealth>> {
    identity.admin(&headers).await?;
    let before = current_status(&path).await?;
    let (status, unit) = if before.state == RunState::Running {
        let unit = service_state().await;
        let after = current_status(&path).await?;
        // Do not attach a probe to a different run that started while systemd was queried.
        let unit = if before.started_at == after.started_at {
            unit
        } else {
            Unit::Unknown
        };
        (after, unit)
    } else {
        (before, Unit::Unknown)
    };
    Ok(Json(RunHealth {
        state: assess(&status, unit),
        started_at: status.started_at,
        finished_at: status.finished_at,
    }))
}

fn assess(status: &BackupStatus, unit: Unit) -> Health {
    match (&status.state, unit) {
        (RunState::NeverRun, _) => Health::NeverRun,
        (RunState::Succeeded, _) => Health::Succeeded,
        (RunState::Failed, _) => Health::Failed,
        (RunState::Running, Unit::Active) => Health::Running,
        (RunState::Running, Unit::Inactive) => Health::Stale,
        (RunState::Running, Unit::Unknown) => Health::Unverified,
    }
}

async fn service_state() -> Unit {
    if !cfg!(target_os = "linux") {
        return Unit::Unknown;
    }
    let mut command = tokio::process::Command::new("/usr/bin/systemctl");
    command.kill_on_drop(true).args([
        "show",
        "--no-pager",
        "--property=LoadState,ActiveState",
        "jadro-backup.service",
    ]);
    match tokio::time::timeout(Duration::from_secs(2), command.output()).await {
        Ok(Ok(output)) if output.status.success() => parse_unit(&output.stdout),
        _ => Unit::Unknown,
    }
}

fn parse_unit(output: &[u8]) -> Unit {
    let Ok(output) = std::str::from_utf8(output) else {
        return Unit::Unknown;
    };
    if !output.lines().any(|line| line == "LoadState=loaded") {
        return Unit::Unknown;
    }
    match output
        .lines()
        .find_map(|line| line.strip_prefix("ActiveState="))
    {
        Some("active" | "activating" | "deactivating" | "reloading") => Unit::Active,
        Some("inactive" | "failed") => Unit::Inactive,
        _ => Unit::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_record_is_stale_only_for_a_known_inactive_unit() {
        let record = BackupStatus::read(br#"{"state":"running","phase":"backup","destination":"verified","started_at":17,"finished_at":null,"exit_code":null}"#).unwrap();
        assert_eq!(
            assess(
                &record,
                parse_unit(b"LoadState=loaded\nActiveState=inactive\n")
            ),
            Health::Stale
        );
        assert_eq!(
            assess(
                &record,
                parse_unit(b"ActiveState=activating\nLoadState=loaded\n")
            ),
            Health::Running
        );
        assert_eq!(
            assess(
                &record,
                parse_unit(b"LoadState=not-found\nActiveState=inactive\n")
            ),
            Health::Unverified
        );
    }
}
