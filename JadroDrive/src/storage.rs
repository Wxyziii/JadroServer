use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use crate::volumes::Root;

use anyhow::{Result, ensure};
use axum::http::StatusCode;
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Semaphore, broadcast};

use crate::{
    error::{Api, ApiError, fs_error},
    paths::read_json,
};

const DEFAULT_QUOTA_BYTES: u64 = 50 * 1024 * 1024 * 1024;
const DEFAULT_UPLOAD_EXPIRY_SECONDS: u64 = 7 * 86_400;

#[derive(Default)]
pub(crate) struct WorkspaceWrites {
    by_operator: Mutex<HashMap<String, Weak<Semaphore>>>,
}

impl WorkspaceWrites {
    fn slot(&self, actor: &str) -> Api<Arc<Semaphore>> {
        let mut by_operator = self
            .by_operator
            .lock()
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?;
        by_operator.retain(|_, slot| slot.strong_count() > 0);
        if let Some(slot) = by_operator.get(actor).and_then(Weak::upgrade) {
            return Ok(slot);
        }
        let slot = Arc::new(Semaphore::new(1));
        by_operator.insert(actor.to_owned(), Arc::downgrade(&slot));
        Ok(slot)
    }
}

#[derive(Clone)]
/// Configured workspace storage and its shared operation limits.
pub struct Drive {
    pub(crate) root: Root,
    writes: Arc<WorkspaceWrites>,
    reads: Arc<Semaphore>,
    changes: Arc<Semaphore>,
    pub(crate) transfers: broadcast::Sender<(String, Value)>,
    pub(crate) quota: u64,
    pub(crate) upload_max_age: Option<Duration>,
}

impl Drive {
    pub(crate) fn new(
        root: Root,
        writes: Arc<WorkspaceWrites>,
        volume_quota: Option<u64>,
    ) -> Result<Self> {
        let quota = std::env::var("JADRO_DRIVE_QUOTA_BYTES")
            .ok()
            .map(|value| value.parse::<u64>())
            .transpose()?
            .unwrap_or(DEFAULT_QUOTA_BYTES);
        let quota = volume_quota.unwrap_or(quota);
        ensure!(quota > 0, "Drive quota must be positive");
        // Unfinished uploads expire after a week unless the host sets another age, or 0 to keep them.
        let upload_max_age = match std::env::var("JADRO_DRIVE_UPLOAD_EXPIRY_SECONDS") {
            Ok(value) => value.parse::<u64>()?,
            Err(_) => DEFAULT_UPLOAD_EXPIRY_SECONDS,
        };
        ensure!(
            upload_max_age == 0 || (86_400..=31_536_000).contains(&upload_max_age),
            "Drive upload expiry must be 0 or between one day and one year"
        );
        let upload_max_age = (upload_max_age > 0).then_some(upload_max_age);
        Ok(Self {
            root,
            writes,
            reads: Arc::new(Semaphore::new(8)),
            changes: Arc::new(Semaphore::new(4)),
            transfers: broadcast::channel(128).0,
            quota,
            upload_max_age: upload_max_age.map(Duration::from_secs),
        })
    }

    pub(crate) async fn work<T: Send + 'static>(
        self,
        actor: String,
        write: bool,
        operation: impl FnOnce(Workspace) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        self.work_with(actor, write, true, operation).await
    }

    pub(crate) async fn work_existing<T: Send + 'static>(
        self,
        actor: String,
        operation: impl FnOnce(Workspace) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        self.work_with(actor, true, false, operation).await
    }

    pub(crate) async fn read_existing<T: Send + 'static>(
        self,
        actor: String,
        operation: impl FnOnce(Workspace) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        self.work_with(actor, false, false, operation).await
    }

    async fn work_with<T: Send + 'static>(
        self,
        actor: String,
        write: bool,
        create: bool,
        operation: impl FnOnce(Workspace) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        // Wait for this account's turn first and hold nothing meanwhile, so one account's queue
        // of changes can't take the volume's slots from everybody else.
        let write_slot = if write {
            Some(
                tokio::time::timeout(
                    Duration::from_secs(30),
                    self.writes.slot(&actor)?.acquire_owned(),
                )
                .await
                .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?
                .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?,
            )
        } else {
            None
        };
        let pool = if write { &self.changes } else { &self.reads };
        let operation_slot = pool
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?;
        tokio::task::spawn_blocking(move || {
            let _slots = (operation_slot, write_slot);
            let workspace = if create {
                self.workspace(&actor)?
            } else {
                let users = self.open_users()?;
                Workspace {
                    home: users.open_dir_nofollow(&actor).map_err(fs_error)?,
                }
            };
            operation(workspace)
        })
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?
    }

    fn open_users(&self) -> Api<Dir> {
        self.root.users().map_err(|error| {
            tracing::warn!(%error, "Drive storage unavailable");
            ApiError(StatusCode::SERVICE_UNAVAILABLE)
        })
    }

    pub(crate) fn workspace(&self, actor: &str) -> Api<Workspace> {
        let users = self.open_users()?;
        users.create_dir_all(actor).map_err(fs_error)?;
        let home = users.open_dir_nofollow(actor).map_err(fs_error)?;
        home.create_dir_all("files").map_err(fs_error)?;
        home.create_dir_all("uploads").map_err(fs_error)?;
        home.create_dir_all("trash").map_err(fs_error)?;
        Ok(Workspace { home })
    }
}

pub(crate) struct Workspace {
    home: Dir,
}

impl Workspace {
    pub(crate) fn files(&self) -> Api<Dir> {
        self.home.open_dir_nofollow("files").map_err(fs_error)
    }
    pub(crate) fn uploads(&self) -> Api<Dir> {
        self.home.open_dir_nofollow("uploads").map_err(fs_error)
    }
    pub(crate) fn trash(&self) -> Api<Dir> {
        self.home.open_dir_nofollow("trash").map_err(fs_error)
    }

    pub(crate) fn upload(&self, id: &str) -> Api<Upload> {
        read_json(&self.uploads()?, &format!("{id}.json"))
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Upload {
    pub(crate) path: String,
    pub(crate) size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) uploader: Option<String>,
}

pub(crate) fn data_name(id: &str) -> String {
    format!("{id}.data")
}
pub(crate) fn meta_name(id: &str) -> String {
    format!("{id}.json")
}
