use std::{net::SocketAddr, sync::Arc};

use anyhow::{Context, Result, ensure};
use axum::http::StatusCode;
use cap_fs_ext::DirExt;
use cap_std::{ambient_authority, fs::Dir};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Semaphore, broadcast};

use crate::{
    error::{Api, ApiError, fs_error},
    paths::read_json,
};

const DEFAULT_QUOTA_BYTES: u64 = 50 * 1024 * 1024 * 1024;

#[derive(Clone)]
/// Configured workspace storage and its shared operation limits.
pub struct Drive {
    users: Arc<Dir>,
    writes: Arc<Semaphore>,
    operations: Arc<Semaphore>,
    pub(crate) transfers: broadcast::Sender<(String, Value)>,
    pub(crate) quota: u64,
}

impl Drive {
    /// Load the configured storage root and verify any production mount identity.
    ///
    /// Pass the embedding server's listener addresses so a development root can
    /// only be enabled when both listeners are loopback-only.
    pub fn configure(http: SocketAddr, grpc: SocketAddr) -> Result<Option<Self>> {
        let path = match (
            std::env::var_os("JADRO_DRIVE_MOUNT"),
            std::env::var_os("JADRO_DRIVE_DEV_ROOT"),
        ) {
            (None, None) => return Ok(None),
            (Some(root), None) => {
                ensure!(
                    cfg!(target_os = "linux"),
                    "verified Drive mounts require Linux"
                );
                let path = std::fs::canonicalize(root)?;
                let uuid = std::env::var("JADRO_DRIVE_UUID").context("missing JADRO_DRIVE_UUID")?;
                ensure!(!uuid.trim().is_empty(), "empty Drive UUID");
                let output = std::process::Command::new("findmnt")
                    .args(["--noheadings", "--output", "UUID", "--mountpoint"])
                    .arg(&path)
                    .output()?;
                ensure!(
                    output.status.success() && std::str::from_utf8(&output.stdout)?.trim() == uuid,
                    "Drive mount UUID does not match"
                );
                path
            }
            (None, Some(root)) => {
                ensure!(
                    http.ip().is_loopback() && grpc.ip().is_loopback(),
                    "development Drive requires loopback listeners"
                );
                std::fs::canonicalize(root)?
            }
            _ => anyhow::bail!("configure one Drive root"),
        };
        let quota = std::env::var("JADRO_DRIVE_QUOTA_BYTES")
            .ok()
            .map(|value| value.parse::<u64>())
            .transpose()?
            .unwrap_or(DEFAULT_QUOTA_BYTES);
        ensure!(quota > 0, "Drive quota must be positive");
        let root = Dir::open_ambient_dir(path, ambient_authority())?;
        root.create_dir_all("users")?;
        let users = root.open_dir_nofollow("users")?;
        Ok(Some(Self {
            users: Arc::new(users),
            writes: Arc::new(Semaphore::new(1)),
            operations: Arc::new(Semaphore::new(8)),
            transfers: broadcast::channel(128).0,
            quota,
        }))
    }

    pub(crate) async fn work<T: Send + 'static>(
        self,
        actor: String,
        write: bool,
        operation: impl FnOnce(Workspace) -> Api<T> + Send + 'static,
    ) -> Api<T> {
        let operation_slot = self
            .operations
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS))?;
        let write_slot = if write {
            Some(
                self.writes
                    .clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?,
            )
        } else {
            None
        };
        tokio::task::spawn_blocking(move || {
            let _slots = (operation_slot, write_slot);
            self.users.create_dir_all(&actor).map_err(fs_error)?;
            let home = self.users.open_dir_nofollow(actor).map_err(fs_error)?;
            home.create_dir_all("files").map_err(fs_error)?;
            home.create_dir_all("uploads").map_err(fs_error)?;
            home.create_dir_all("trash").map_err(fs_error)?;
            operation(Workspace { home })
        })
        .await
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR))?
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
}

pub(crate) fn data_name(id: &str) -> String {
    format!("{id}.data")
}
pub(crate) fn meta_name(id: &str) -> String {
    format!("{id}.json")
}
