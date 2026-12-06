use std::path::PathBuf;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use jadro_common::http::{Api, ApiError};
use jadro_identity::Identity;
use serde::{Deserialize, Serialize};

use crate::read_record;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inventory {
    observed_at: u64,
    capacity_bytes: u64,
    available_bytes: u64,
    low_capacity: bool,
    retention: Retention,
    snapshots: Vec<Snapshot>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Retention {
    daily: u8,
    weekly: u8,
    monthly: u8,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    id: String,
    created_at: u64,
}

impl Inventory {
    fn read(bytes: &[u8]) -> Api<Self> {
        let error = || ApiError(StatusCode::SERVICE_UNAVAILABLE);
        let record: Self = serde_json::from_slice(bytes).map_err(|_| error())?;
        let valid_retention = [
            record.retention.daily,
            record.retention.weekly,
            record.retention.monthly,
        ]
        .into_iter()
        .all(|value| (1..=99).contains(&value));
        let valid_snapshots = record.snapshots.len() <= 64
            && record.snapshots.iter().all(|entry| {
                entry.id.len() == 64
                    && entry
                        .id
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            });
        if record.observed_at == 0
            || record.capacity_bytes == 0
            || record.available_bytes > record.capacity_bytes
            || !valid_retention
            || !valid_snapshots
        {
            return Err(error());
        }
        Ok(record)
    }
}

pub(crate) async fn inventory(
    State((identity, path)): State<(Identity, PathBuf)>,
    headers: HeaderMap,
) -> Api<Json<Inventory>> {
    identity.admin(&headers).await?;
    let bytes = read_record(&path.with_file_name("inventory.json"), 8192)
        .await?
        .ok_or(ApiError(StatusCode::NOT_FOUND))?;
    Inventory::read(&bytes).map(Json)
}
