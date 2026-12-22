//! How the nightly backup and its off-site copy last went, for alerts and the off-site route.

use super::{BackupStatus, Identity, RunState, current_status, read_record};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::get};
use jadro_common::http::Api;
use serde_json::{Value, json};
use std::path::Path;

const STATUS: &str = "/var/lib/jadro-backup-status/latest.json";
const OFFSITE: &str = "/var/lib/jadro-backup-status/offsite.json";
const SCHEDULE: &str = "/var/lib/jadro-backup-status/schedule.json";
const DAY: u64 = 86400;

pub struct Runs {
    /// The phase the last run failed in.
    pub failed: Option<String>,
    pub finished_at: Option<u64>,
    pub never: bool,
    pub running: bool,
    /// Seconds after which the next run is overdue.
    pub allowance: u64,
}

fn runs(status: &BackupStatus, allowance: u64) -> Runs {
    let phase = serde_json::to_value(&status.phase).ok();
    Runs {
        failed: (status.state == RunState::Failed).then(|| {
            phase
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or("backup")
                .to_owned()
        }),
        // A run that never ends, such as one cut off by a power failure, is overdue as well.
        finished_at: status.finished_at.or(status.started_at),
        never: status.state == RunState::NeverRun,
        running: status.state == RunState::Running,
        allowance,
    }
}

/// The longest wait between two runs of a weekly plan, in days; daily without one.
fn gap(schedule: Option<&Value>) -> u64 {
    let mut days: Vec<u64> = schedule
        .and_then(|s| s["policy"]["weekdays"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_u64)
        .collect();
    days.sort_unstable();
    let Some(&first) = days.first() else {
        return 1;
    };
    days.push(first + 7);
    days.windows(2)
        .map(|w| w[1].saturating_sub(w[0]))
        .max()
        .unwrap_or(1)
}

/// The nightly backup and the off-site copy; `None` for one that isn't set up or can't be read.
pub async fn last_runs() -> [Option<Runs>; 2] {
    let schedule = read_record(Path::new(SCHEDULE), 4096).await.ok().flatten();
    let schedule = schedule.and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let allowance = gap(schedule.as_ref()) * DAY + DAY / 2;
    let nightly = current_status(Path::new(STATUS)).await.ok();
    let offsite = offsite().await.ok().flatten();
    [
        nightly.map(|s| runs(&s, allowance)),
        offsite.map(|s| runs(&s, allowance + DAY)),
    ]
}

/// The off-site copy writes the same record as the backup, once it is set up.
async fn offsite() -> Api<Option<BackupStatus>> {
    match read_record(Path::new(OFFSITE), 4096).await? {
        Some(bytes) if bytes.starts_with(b"{\"state\":\"never_run\"") => {
            Ok(Some(BackupStatus::never_run()))
        }
        Some(bytes) => BackupStatus::read(&bytes).map(Some),
        None => Ok(None),
    }
}

async fn show(State(identity): State<Identity>, headers: HeaderMap) -> Api<Json<Value>> {
    identity.admin(&headers).await?;
    let status = offsite().await?;
    Ok(Json(
        json!({"configured": status.is_some(), "last": status}),
    ))
}

pub fn offsite_routes<S: Clone + Send + Sync + 'static>(identity: Identity) -> Router<S> {
    Router::new()
        .route("/v1/backups/offsite", get(show))
        .with_state(identity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_weekly_plan_allows_its_longest_gap() {
        assert_eq!(gap(None), 1);
        assert_eq!(gap(Some(&json!({"policy":null}))), 1);
        assert_eq!(
            gap(Some(&json!({"policy":{"weekdays":[0,1,2,3,4,5,6]}}))),
            1
        );
        assert_eq!(gap(Some(&json!({"policy":{"weekdays":[1,4]}}))), 4);
        assert_eq!(gap(Some(&json!({"policy":{"weekdays":[3]}}))), 7);
    }

    #[test]
    fn a_finished_off_site_copy_is_read() {
        let done = br#"{"state":"succeeded","phase":"complete","destination":"verified","started_at":1,"finished_at":2,"exit_code":0}"#;
        let failed = br#"{"state":"failed","phase":"offsite","destination":"unverified","started_at":1,"finished_at":2,"exit_code":1}"#;
        assert!(runs(&BackupStatus::read(done).unwrap(), 5).failed.is_none());
        assert_eq!(
            runs(&BackupStatus::read(failed).unwrap(), 5)
                .failed
                .as_deref(),
            Some("offsite")
        );
    }

    #[test]
    fn an_interrupted_run_counts_from_its_start() {
        let status = BackupStatus::read(br#"{"state":"running","phase":"backup","destination":"verified","started_at":17,"finished_at":null,"exit_code":null}"#).unwrap();
        let r = runs(&status, 5);
        assert_eq!((r.failed, r.finished_at, r.never), (None, Some(17), false));
    }
}
