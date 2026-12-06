use std::path::PathBuf;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use jadro_common::http::{Api, ApiError};
use jadro_identity::Identity;
use serde::{Deserialize, Serialize};

use crate::{BackupStatus, RunState, read_record};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct History {
    items: Vec<BackupStatus>,
}

impl History {
    fn read(bytes: &[u8]) -> Api<Self> {
        let unavailable = || ApiError(StatusCode::SERVICE_UNAVAILABLE);
        let record: Self = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
        if record.items.len() > 64 {
            return Err(unavailable());
        }
        let items = record
            .items
            .into_iter()
            .map(|item| {
                if matches!(item.state, RunState::Succeeded | RunState::Failed) {
                    item.validate()
                } else {
                    Err(unavailable())
                }
            })
            .collect::<Api<_>>()?;
        Ok(Self { items })
    }
}

pub(crate) async fn history(
    State((identity, path)): State<(Identity, PathBuf)>,
    headers: HeaderMap,
) -> Api<Json<History>> {
    identity.admin(&headers).await?;
    match read_record(&path.with_file_name("history.json"), 32768).await? {
        Some(bytes) => History::read(&bytes).map(Json),
        None => Ok(Json(History { items: Vec::new() })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_only_accepts_completed_attempts() {
        assert!(History::read(br#"{"items":[{"state":"succeeded","phase":"complete","destination":"verified","started_at":1,"finished_at":2,"exit_code":0}]}"#).is_ok());
        assert!(History::read(br#"{"items":[{"state":"running","phase":"backup","destination":"verified","started_at":1,"finished_at":null,"exit_code":null}]}"#).is_err());
    }
}
